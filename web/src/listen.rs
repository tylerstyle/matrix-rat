//! The page's listeners: our own, never ratzilla's (its listeners sit on the grid, which
//! it replaces on a resize, ratzilla #192; and it has only `keydown` and the mouse).
//! Keys and paste on the document, the pointer, touch and wheel on `#term`, which stays
//! when ratzilla rebuilds the grid inside it; the window's size and focus; the colour
//! scheme (docs/developers/WEB-PHASE-2.md §2).

mod device;
mod field;
mod keys;
mod pointers;
mod viewport;
mod window;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use field::{
    desktop_composed, desktop_input, field_beforeinput, field_input, field_selection,
    field_send_down,
};
use keys::{keydown, paste};
use matrix_rat_engine::engine::{InputEvent, ShellCommand, yield_turn};
use pointers::{
    Held, KeyBarHold, Pinch, Touch, is_touch, pointer_down, pointer_move, pointer_up, pressed,
    refresh_hover_cursor, wheel,
};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    AddEventListenerOptions, BeforeUnloadEvent, ClipboardEvent, CompositionEvent, DragEvent, Event,
    EventTarget, InputEvent as DomInputEvent, KeyboardEvent, PageTransitionEvent, PointerEvent,
    TouchEvent, WheelEvent,
};

use crate::pointer::{PinchZoom, TouchGesture, WheelScroll};
use crate::shell::{Shell, Work};
use crate::{dom, files_dom, lock, notify_dom};

pub(crate) use device::{DprWatch, MotionWatch};
pub(crate) use viewport::{ViewportWatch, install_viewport};
pub(crate) use window::LifecycleWatch;

/// Adds `handler` as the listener of `kind` on `target`, for the page's whole life.
fn on(
    target: &EventTarget,
    kind: &str,
    handler: impl FnMut(Event) + 'static,
) -> Result<(), &'static str> {
    let closure = Closure::<dyn FnMut(Event)>::new(handler);
    target
        .add_event_listener_with_callback(kind, closure.as_ref().unchecked_ref())
        .map_err(|_| "a listener could not be added")?;
    closure.forget();
    Ok(())
}

/// As [`on`], for a listener that may call `preventDefault` on an event the browser
/// would otherwise take as passive (the wheel).
fn on_active(
    target: &EventTarget,
    kind: &str,
    handler: impl FnMut(Event) + 'static,
) -> Result<(), &'static str> {
    let closure = Closure::<dyn FnMut(Event)>::new(handler);
    let options = AddEventListenerOptions::new();
    options.set_passive(false);
    target
        .add_event_listener_with_callback_and_add_event_listener_options(
            kind,
            closure.as_ref().unchecked_ref(),
            &options,
        )
        .map_err(|_| "a listener could not be added")?;
    closure.forget();
    Ok(())
}

pub(crate) fn install(shell: &Rc<Shell>) -> Result<(), &'static str> {
    let window = dom::window().ok_or("no window")?;
    let document = dom::document().ok_or("no document")?;
    let term = dom::element("term").ok_or("no #term")?;

    on(&document, "keydown", {
        let shell = shell.clone();
        move |event| {
            if let Some(event) = event.dyn_ref::<KeyboardEvent>() {
                keydown(&shell, event);
            }
        }
    })?;
    on(&document, "paste", {
        let shell = shell.clone();
        move |event| {
            if let Some(event) = event.dyn_ref::<ClipboardEvent>() {
                paste(&shell, event);
            }
        }
    })?;

    let held: Rc<Held> = Rc::new(Cell::new(None));
    let bar_hold: Rc<KeyBarHold> = Rc::new(Cell::new(None));
    let bar_hold_gen: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    let touch: Rc<Touch> = Rc::new(RefCell::new(TouchGesture::default()));
    let pinch: Rc<Pinch> = Rc::new(RefCell::new(PinchZoom::default()));
    on(&term, "pointerdown", {
        let (shell, term, held, bar_hold, bar_hold_gen, touch, pinch) = (
            shell.clone(),
            term.clone(),
            held.clone(),
            bar_hold.clone(),
            bar_hold_gen.clone(),
            touch.clone(),
            pinch.clone(),
        );
        move |event| {
            if let Some(event) = event.dyn_ref::<PointerEvent>() {
                pointer_down(
                    &shell,
                    &term,
                    &held,
                    &bar_hold,
                    &bar_hold_gen,
                    &touch,
                    &pinch,
                    event,
                );
            }
        }
    })?;
    on(&term, "pointermove", {
        let (shell, term, held, bar_hold, touch, pinch) = (
            shell.clone(),
            term.clone(),
            held.clone(),
            bar_hold.clone(),
            touch.clone(),
            pinch.clone(),
        );
        move |event| {
            if let Some(event) = event.dyn_ref::<PointerEvent>() {
                pointer_move(&shell, &term, &held, &bar_hold, &touch, &pinch, event);
            }
        }
    })?;
    on(&term, "pointerup", {
        let (shell, term, held, bar_hold, touch, pinch) = (
            shell.clone(),
            term.clone(),
            held.clone(),
            bar_hold.clone(),
            touch.clone(),
            pinch.clone(),
        );
        move |event| {
            if let Some(event) = event.dyn_ref::<PointerEvent>() {
                pointer_up(&shell, &term, &held, &bar_hold, &touch, &pinch, event);
            }
        }
    })?;
    on(&term, "pointercancel", {
        let (shell, held, bar_hold, touch, pinch) = (
            shell.clone(),
            held.clone(),
            bar_hold.clone(),
            touch.clone(),
            pinch.clone(),
        );
        move |event| {
            if let Some(event) = event.dyn_ref::<PointerEvent>() {
                if is_touch(event) {
                    let id = event.pointer_id();
                    pinch.borrow_mut().up(id);
                    shell.viewer_pointer_cancel(id);
                    touch.borrow_mut().cancel(id);
                } else {
                    if bar_hold
                        .get()
                        .is_some_and(|h| h.pointer == event.pointer_id())
                    {
                        bar_hold.set(None);
                    }
                    if pressed(&held, event).is_some() {
                        held.set(None);
                        shell.set_pointer_held(false);
                        refresh_hover_cursor(&shell, event);
                    }
                }
            }
        }
    })?;
    on(&term, "pointerleave", {
        let shell = shell.clone();
        move |_| {
            if !shell.stopped() {
                shell.reset_hover_cursor();
            }
        }
    })?;
    // Window fallback for touch pointerup/pointercancel: catches pointers whose target
    // <span> was replaced mid-gesture by ratzilla's resize rebuild or that lifted outside #term.
    on(&window, "pointerup", {
        let (shell, touch, pinch) = (shell.clone(), touch.clone(), pinch.clone());
        move |event| {
            if let Some(event) = event.dyn_ref::<PointerEvent>()
                && is_touch(event)
            {
                let id = event.pointer_id();
                pinch.borrow_mut().up(id);
                shell.viewer_pointer_cancel(id);
                touch.borrow_mut().cancel(id);
            }
        }
    })?;
    on(&window, "pointercancel", {
        let (shell, touch, pinch) = (shell.clone(), touch.clone(), pinch.clone());
        move |event| {
            if let Some(event) = event.dyn_ref::<PointerEvent>()
                && is_touch(event)
            {
                let id = event.pointer_id();
                pinch.borrow_mut().up(id);
                shell.viewer_pointer_cancel(id);
                touch.borrow_mut().cancel(id);
            }
        }
    })?;
    // A touch on the grid is all ours: taps, swipes and long presses come from the
    // pointer events above. Its `touchend` is cancelled so the browser makes no mouse
    // events and no click of it as well. On iOS those follow some 40 ms after the tap and,
    // under a one-line field (which lets taps through to the grid), move the focus to the
    // page: the field a tap had just focused lost it before its keyboard could open.
    on_active(&term, "touchend", {
        let shell = shell.clone();
        move |event| {
            if !shell.stopped() && !dom::is_page_zoomed() && event.cancelable() {
                event.prevent_default();
            }
        }
    })?;
    // iOS Safari pinch gestures (`gesturestart`, `gesturechange`, `gestureend`) on
    // `document`: intercept over the chat to step text size, or over the picture viewer
    // to zoom the picture itself; leave alone when externally page-zoomed.
    on_active(&document, "gesturestart", {
        let (shell, touch, pinch) = (shell.clone(), touch.clone(), pinch.clone());
        move |event| {
            if shell.stopped() || dom::is_page_zoomed() || shell.video_interactive() {
                return;
            }
            event.prevent_default();
            shell.cancel_glide();
            touch.borrow_mut().clear();
            if shell.viewer_interactive() {
                pinch.borrow_mut().clear();
                shell.viewer_gesture_start();
            } else {
                pinch.borrow_mut().start_scale(false);
            }
        }
    })?;
    on_active(&document, "gesturechange", {
        let (shell, pinch) = (shell.clone(), pinch.clone());
        move |event| {
            if shell.stopped() || dom::is_page_zoomed() || shell.video_interactive() {
                return;
            }
            event.prevent_default();
            let scale = js_sys::Reflect::get(&event, &JsValue::from_str("scale"))
                .ok()
                .and_then(|v| v.as_f64());
            if let Some(scale) = scale {
                if shell.viewer_interactive() {
                    let cx = js_sys::Reflect::get(&event, &JsValue::from_str("clientX"))
                        .ok()
                        .and_then(|v| v.as_f64())
                        .unwrap_or(f64::NAN);
                    let cy = js_sys::Reflect::get(&event, &JsValue::from_str("clientY"))
                        .ok()
                        .and_then(|v| v.as_f64())
                        .unwrap_or(f64::NAN);
                    shell.viewer_gesture_change(scale, cx, cy);
                } else {
                    let delta = pinch.borrow_mut().feed_scale(scale, false);
                    if delta != 0 {
                        shell.run(Work::StepTextSize(delta));
                    }
                }
            }
        }
    })?;
    on_active(&document, "gestureend", {
        let (shell, pinch) = (shell.clone(), pinch.clone());
        move |event| {
            if !shell.stopped() && !dom::is_page_zoomed() && !shell.video_interactive() {
                event.prevent_default();
            }
            pinch.borrow_mut().end_scale();
            shell.viewer_gesture_end();
        }
    })?;
    // Native TouchEvent ground-truth reconciliation: catches dropped pointerup/pointercancel
    // events when the DOM grid rebuilds mid-pinch and blocks Safari page-zoom over the chat
    // and picture viewer.
    on_active(&document, "touchstart", {
        let (shell, touch, pinch) = (shell.clone(), touch.clone(), pinch.clone());
        move |event| {
            if shell.stopped() {
                return;
            }
            let Some(touch_ev) = event.dyn_ref::<TouchEvent>() else {
                return;
            };
            let count = touch_ev.touches().length();
            if count == 1 {
                if pinch.borrow().blocks_single_touch() {
                    pinch.borrow_mut().clear();
                }
                if shell.viewer_blocks_single_touch() {
                    shell.viewer_clear_gesture();
                }
            }
            if count >= 2 {
                shell.cancel_glide();
                touch.borrow_mut().clear();
                if !dom::is_page_zoomed() && !shell.video_interactive() && touch_ev.cancelable() {
                    touch_ev.prevent_default();
                }
            }
        }
    })?;
    on_active(&document, "touchmove", {
        let shell = shell.clone();
        move |event| {
            if shell.stopped() || dom::is_page_zoomed() || shell.video_interactive() {
                return;
            }
            let Some(touch_ev) = event.dyn_ref::<TouchEvent>() else {
                return;
            };
            if touch_ev.touches().length() >= 2 && touch_ev.cancelable() {
                touch_ev.prevent_default();
            }
        }
    })?;
    on(&window, "touchend", {
        let (shell, touch, pinch) = (shell.clone(), touch.clone(), pinch.clone());
        move |event| {
            let Some(touch_ev) = event.dyn_ref::<TouchEvent>() else {
                return;
            };
            if touch_ev.touches().length() == 0 {
                pinch.borrow_mut().sync_no_active_touches();
                shell.viewer_sync_no_active_touches();
                if let Some(ptr) = touch.borrow().active_pointer() {
                    let touch_ref = touch.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        yield_turn().await;
                        if touch_ref.borrow().tracks(ptr) {
                            touch_ref.borrow_mut().cancel(ptr);
                        }
                    });
                }
            }
        }
    })?;
    on(&window, "touchcancel", {
        let (shell, touch, pinch) = (shell.clone(), touch.clone(), pinch.clone());
        move |event| {
            let Some(touch_ev) = event.dyn_ref::<TouchEvent>() else {
                return;
            };
            if touch_ev.touches().length() == 0 {
                pinch.borrow_mut().sync_no_active_touches();
                shell.viewer_sync_no_active_touches();
                touch.borrow_mut().clear();
            }
        }
    })?;
    // If capture is lost without a normal up/cancel, drop the gesture so other pointers
    // are never locked out and no stale long press fires.
    on(&term, "lostpointercapture", {
        let (shell, held, bar_hold, touch, pinch) = (
            shell.clone(),
            held.clone(),
            bar_hold.clone(),
            touch.clone(),
            pinch.clone(),
        );
        move |event| {
            if let Some(event) = event.dyn_ref::<PointerEvent>() {
                if is_touch(event) {
                    let id = event.pointer_id();
                    pinch.borrow_mut().up(id);
                    shell.viewer_pointer_cancel(id);
                    touch.borrow_mut().cancel(id);
                } else {
                    if bar_hold
                        .get()
                        .is_some_and(|h| h.pointer == event.pointer_id())
                    {
                        bar_hold.set(None);
                    }
                    if pressed(&held, event).is_some() {
                        held.set(None);
                        shell.set_pointer_held(false);
                        refresh_hover_cursor(&shell, event);
                    }
                }
            }
        }
    })?;
    // A right click or long press opens the app's menu, not the browser's (the browser's
    // again once the app is closed).
    on(&term, "contextmenu", {
        let shell = shell.clone();
        move |event| {
            if !shell.stopped() {
                event.prevent_default();
            }
        }
    })?;
    let wheel_scroll = Rc::new(Cell::new(WheelScroll::default()));
    on_active(&term, "wheel", {
        let (shell, term, wheel_scroll) = (shell.clone(), term.clone(), wheel_scroll.clone());
        move |event| {
            if let Some(event) = event.dyn_ref::<WheelEvent>() {
                wheel(&shell, &term, &wheel_scroll, event);
            }
        }
    })?;

    // Show/hide the engine-drawn key bar and update `#field` presentation if the primary
    // pointer changes (e.g. tablet docking a mouse).
    if let Some(query) = dom::coarse_query() {
        on(&query, "change", {
            let shell = shell.clone();
            move |_| shell.update_coarse_pointer(dom::coarse_pointer())
        })?;
    }
    // Repaint picture canvases when `devicePixelRatio` changes without a viewport resize
    // (window dragged to another monitor, or browser zoom).
    shell.arm_dpr_watch();

    // Native text field (#field-text, #field-line, #field-secret) and Send button (#field-send)
    // (step 15 / Task 129, docs/developers/WEB-PHASE-2.md §3).
    let [secret, shown_secret] = shell.field().secrets();
    let field_targets: [EventTarget; 4] = [
        shell.field().textarea().clone().into(),
        shell.field().line().clone().into(),
        secret.clone().into(),
        shown_secret.clone().into(),
    ];
    for target in field_targets {
        on(&target, "pointerdown", {
            let shell = shell.clone();
            move |event| {
                if !shell.stopped()
                    && let Some(event) = event.dyn_ref::<PointerEvent>()
                {
                    shell.observe_pointer_type(&event.pointer_type());
                    shell.field_tapped();
                }
            }
        })?;
        on(&target, "beforeinput", {
            let shell = shell.clone();
            move |event| {
                if let Some(event) = event.dyn_ref::<DomInputEvent>() {
                    field_beforeinput(&shell, event);
                }
            }
        })?;
        on(&target, "input", {
            let shell = shell.clone();
            move |event| {
                if shell.field().is_desktop() {
                    if shell.field().is_from_target(&event) {
                        desktop_input(&shell, event.dyn_ref::<DomInputEvent>());
                    }
                } else {
                    field_input(&shell);
                }
            }
        })?;
        on(&target, "compositionstart", {
            let shell = shell.clone();
            move |_| {
                shell.on_composition_start();
                if !shell.stopped()
                    && shell.field().is_desktop()
                    && !shell.field().begin_desktop_composition()
                {
                    shell.rewrite_field();
                }
            }
        })?;
        on(&target, "compositionend", {
            let shell = shell.clone();
            move |event| {
                if !shell.stopped() {
                    let generation = shell.on_composition_end(dom::now_ms());
                    if shell.field().is_desktop() {
                        if shell.field().is_from_target(&event) {
                            desktop_composed(&shell, event.dyn_ref::<CompositionEvent>());
                        }
                        return;
                    }
                    field_input(&shell);
                    let weak = Rc::downgrade(&shell);
                    wasm_bindgen_futures::spawn_local(async move {
                        matrix_rat_engine::engine::yield_turn().await;
                        let Some(shell) = weak.upgrade() else {
                            return;
                        };
                        if !shell.stopped() {
                            if shell.take_composition_reread(generation) {
                                field_input(&shell);
                            }
                            field_selection(&shell);
                        }
                    });
                }
            }
        })?;
        on(&target, "focus", {
            let shell = shell.clone();
            move |_| {
                // On a computer the field follows the app, never the app the field.
                if !shell.stopped() && !shell.field().is_desktop() {
                    shell.field().set_overlay_focused(true);
                    shell.run(Work::Input(InputEvent::Shell(ShellCommand::FocusText)));
                }
            }
        })?;
        on(&target, "blur", {
            let shell = shell.clone();
            move |_| {
                // Ignore stale blur emitted when swapping/detaching one field control
                // while another field control already holds DOM focus.
                if !shell.stopped() && !shell.field().is_dom_focused() {
                    shell.cancel_composition_state();
                    if shell.field().is_desktop() {
                        shell.field().forget_keys();
                        return;
                    }
                    shell.field().set_overlay_focused(false);
                    shell.set_composer_selection(None);
                    shell.clear_room_filter_active();
                    // The keyboard goes away now, perhaps without a last viewport event.
                    shell.recheck_viewport_after_blur();
                }
            }
        })?;
        on(&target, "select", {
            let shell = shell.clone();
            move |_| field_selection(&shell)
        })?;
        on(&target, "click", {
            let shell = shell.clone();
            move |_| field_selection(&shell)
        })?;
    }
    on(&document, "selectionchange", {
        let shell = shell.clone();
        move |_| field_selection(&shell)
    })?;
    // A click anywhere on the page takes the focus from the field; on a computer it is back as
    // soon as the button is let go.
    on(&document, "pointerup", {
        let shell = shell.clone();
        move |_| {
            let weak = Rc::downgrade(&shell);
            wasm_bindgen_futures::spawn_local(async move {
                matrix_rat_engine::engine::yield_turn().await;
                if let Some(shell) = weak.upgrade() {
                    shell.recover_field_focus();
                }
            });
        }
    })?;
    let send_button: EventTarget = shell.field().send_button().clone().into();
    on(&send_button, "pointerdown", {
        let shell = shell.clone();
        move |event| {
            if let Some(event) = event.dyn_ref::<PointerEvent>() {
                field_send_down(&shell, event);
            }
        }
    })?;
    on(&send_button, "contextmenu", {
        let shell = shell.clone();
        move |event| {
            if !shell.stopped() {
                event.prevent_default();
            }
        }
    })?;

    // ratzilla measures the grid again on a window resize (its own listener, added
    // before this one) and builds it in its next draw.
    on(&window, "resize", {
        let (shell, window) = (shell.clone(), window.clone());
        move |_| {
            if let Some(viewport) = window.visual_viewport() {
                shell.observe_visual_viewport(dom::visual_viewport_metrics(&viewport));
            }
            shell.refresh_cached_grid();
            shell.sync_overlay_rect();
            shell.ask_frame();
        }
    })?;
    if let Some(viewport) = window.visual_viewport() {
        on(&viewport, "resize", {
            let (shell, viewport) = (shell.clone(), viewport.clone());
            move |_| {
                shell.observe_visual_viewport(dom::visual_viewport_metrics(&viewport));
                shell.refresh_cached_grid();
                shell.sync_overlay_rect();
            }
        })?;
        on(&viewport, "scroll", {
            let shell = shell.clone();
            move |_| {
                shell.refresh_cached_grid();
                shell.sync_overlay_rect();
            }
        })?;
    }

    // The window's focus, for the engine's notices and read receipts.
    on(&window, "focus", {
        let shell = shell.clone();
        move |_| {
            shell.set_window_focused(true);
            shell.run(Work::Input(InputEvent::FocusGained));
            shell.close_open_room_notifications();
        }
    })?;
    on(&window, "blur", {
        let (shell, held, bar_hold, touch, pinch) = (
            shell.clone(),
            held.clone(),
            bar_hold.clone(),
            touch.clone(),
            pinch.clone(),
        );
        move |_| {
            shell.set_window_focused(false);
            shell.cancel_glide();
            held.set(None);
            shell.set_pointer_held(false);
            bar_hold.set(None);
            touch.borrow_mut().clear();
            pinch.borrow_mut().clear();
            shell.viewer_clear_gesture();
            let _ = shell.clear_latched();
            shell.run(Work::Input(InputEvent::FocusLost));
        }
    })?;
    on(&document, "visibilitychange", {
        let (shell, document, held, bar_hold, touch, pinch) = (
            shell.clone(),
            document.clone(),
            held.clone(),
            bar_hold.clone(),
            touch.clone(),
            pinch.clone(),
        );
        move |_| {
            if document.hidden() {
                shell.set_document_hidden(true);
                shell.pause_video();
                shell.run(Work::StopRecording);
                shell.cancel_glide();
                held.set(None);
                shell.set_pointer_held(false);
                bar_hold.set(None);
                touch.borrow_mut().clear();
                pinch.borrow_mut().clear();
                shell.viewer_clear_gesture();
                let _ = shell.clear_latched();
                shell.run(Work::Input(InputEvent::FocusLost));
                shell.run(Work::FlushDraft);
            } else {
                let focused = document.has_focus().unwrap_or(false);
                shell.set_document_hidden(false);
                shell.set_window_focused(focused);
                shell.close_open_room_notifications();
                shell.nudge_sync();
                if focused {
                    shell.run(Work::Input(InputEvent::FocusGained));
                }
            }
        }
    })?;

    // Save the active draft immediately and clear any typed secret before the page
    // suspends into the back-forward cache or unloads.
    on(&window, "pagehide", {
        let shell = shell.clone();
        move |_| {
            if !shell.stopped() {
                // The page goes (or into the back-forward cache): its sound stops and
                // its `Blob`s go. A locked screen is no `pagehide`: there it plays on.
                shell.pause_animations_for_pagehide();
                shell.stop_audio(true);
                shell.close_video_and_notify(true);
                crate::encode_dom::terminate();
                shell.close_emoji_and_notify();
                shell.cancel_recording_and_notify();
                shell.run(Work::FlushDraft);
                shell.field().wipe_secret();
            }
        }
    })?;
    // A listener of its own, after the one above: between the two the worker has its turn,
    // and mostly begins the save of the draft that was asked for there, which may then finish.
    // Mostly, not always: while it waits for something else, the save comes after this and is
    // refused in a page that goes into the back-forward cache, or that has no Web Locks. What
    // was typed was stored before, as typing paused, at `beforeunload` or as the page was
    // hidden, so that at most the last words are lost, where the browser said neither before
    // it left the page. The page loads anew when it is shown again, in any case
    // (`dom::reload_when_shown_again`).
    on(&window, "pagehide", |event| {
        lock::on_pagehide(
            event
                .dyn_ref::<PageTransitionEvent>()
                .is_some_and(PageTransitionEvent::persisted),
        );
    })?;

    // Android Back button: clear any stale sentinel from a reload-while-overlay-open,
    // then dismiss the topmost overlay when our single history sentinel is popped.
    dom::clear_stale_overlay_history_sentinel();
    on(&window, "popstate", {
        let shell = shell.clone();
        move |event| {
            shell.on_popstate(dom::is_overlay_history_event(&event));
        }
    })?;

    // Returning from background or regaining connectivity nudges sync (at most once per 2 s).
    on(&window, "online", {
        let shell = shell.clone();
        move |_| shell.nudge_sync()
    })?;
    // That there is no network can be relied on, unlike that there is one: the server need not
    // be reachable for `online`.
    on(&window, "offline", {
        let shell = shell.clone();
        move |_| shell.network_gone()
    })?;
    on(&window, "pageshow", {
        let shell = shell.clone();
        move |event| {
            shell.resume_after_pageshow();
            if !event
                .dyn_ref::<PageTransitionEvent>()
                .is_some_and(PageTransitionEvent::persisted)
            {
                shell.nudge_sync();
            }
        }
    })?;

    // Leaving the page while a send is on its way loses it, and so it does the rest that
    // `App::reload_loses` names, such as files that wait to be sent or a recovery key that
    // is shown: the browser asks first.
    on(&window, "beforeunload", {
        let shell = shell.clone();
        move |event| {
            // The draft goes to the store now, not only at `pagehide`: on a reload or
            // a navigation the page runs on while the next one loads, time for the store's
            // write; at `pagehide` the page is about to go, and a write begun then may not
            // be finished.
            if !shell.stopped() {
                shell.run(Work::FlushDraft);
            }
            if !shell.stopped()
                && shell.reload_held()
                && let Some(event) = event.dyn_ref::<BeforeUnloadEvent>()
            {
                event.prevent_default();
                // Older browsers ask only with a return value set.
                event.set_return_value("");
            }
        }
    })?;

    // The system's colour scheme, while the app runs: the theme pairing follows it.
    if let Some(query) = dom::light_query() {
        on(&query, "change", {
            let shell = shell.clone();
            move |_| shell.run(Work::Scheme(dom::color_scheme()))
        })?;
    }

    // Hidden file picker (step 16): chosen files are read into `App::on_files_for`, cancel
    // resets the input and leaves the app as it was.
    let picker: EventTarget = shell.files().picker().clone().into();
    on(&picker, "change", {
        let shell = shell.clone();
        move |_| files_dom::on_picker_change(&shell)
    })?;
    on(&picker, "cancel", {
        let shell = shell.clone();
        move |_| files_dom::on_picker_cancel(&shell)
    })?;

    // Step 16: drops anywhere on the page always prevent navigation while the app runs;
    // dropped files go to `App::on_files_for` and drops without files (links, text) are
    // ignored.
    for kind in ["dragenter", "dragover"] {
        on(&document, kind, {
            let shell = shell.clone();
            move |event| {
                if let Some(event) = event.dyn_ref::<DragEvent>() {
                    files_dom::drag_over(&shell, event);
                }
            }
        })?;
    }
    on(&document, "drop", {
        let shell = shell.clone();
        move |event| {
            if let Some(event) = event.dyn_ref::<DragEvent>() {
                files_dom::drop_files(&shell, event);
            }
        }
    })?;

    // Attach this shell to the page-wide `navigator.serviceWorker` `message` listener
    // installed in `start.rs` so `sw.js`'s `notice-probe` and `notice-click` see it.
    notify_dom::attach_shell(shell);
    Ok(())
}
