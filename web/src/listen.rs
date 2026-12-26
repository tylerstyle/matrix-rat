//! The page's listeners: our own, never ratzilla's (its listeners sit on the grid, which
//! it replaces on a resize, ratzilla #192; and it has only `keydown` and the mouse).
//! Keys and paste on the document, the pointer, touch and wheel on `#term`, which stays
//! when ratzilla rebuilds the grid inside it; the window's size and focus; the colour
//! scheme (docs/WEB-PHASE-2.md §2).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use matrix_rat_engine::engine::{
    BarKey, InputEvent, Instant, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    ShellCommand, TextKind, Zeroizing, sleep_until, yield_turn,
};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    AddEventListenerOptions, BeforeUnloadEvent, ClipboardEvent, CompositionEvent, DragEvent,
    Element, Event, EventTarget, HtmlElement, InputEvent as DomInputEvent, KeyboardEvent,
    MediaQueryList, PageTransitionEvent, PointerEvent, TouchEvent, VisualViewport, WheelEvent,
};

use crate::dom;
use crate::field::{BeforeInputAction, FieldKeyAction, FieldSelection, GestureFocus};
use crate::files_dom;
use crate::keys::{self, KeyDown, ReloadButtonKey};
use crate::lock;
use crate::notify_dom;
use crate::pictures::DprWatchState;
use crate::pointer::{self, PinchStart, PinchZoom, TouchEffect, TouchGesture, WheelScroll};
use crate::shell::{Shell, Work};
use crate::typing::{self, Step};
use crate::viewport;

/// A mouse press on the grid, while it is held: the pointer, its button, the cell it
/// was last at, and whether a drag moved it to another cell.
#[derive(Clone, Copy)]
struct Press {
    pointer: i32,
    button: MouseButton,
    cell: (u16, u16),
    moved: bool,
}

/// A mouse press held on `Ctrl` or `Alt` on the key bar: short release taps `Off <-> Latched`
/// (or releases `Locked`); holding >= `KEYBAR_LONG_PRESS_MS` locks the modifier across keys.
#[derive(Clone, Copy, PartialEq, Eq)]
struct BarHold {
    pointer: i32,
    key: BarKey,
    generation: u64,
}

/// The press being dragged; other pointers (and touch) wait until it ends.
type Held = Cell<Option<Press>>;
/// The active mouse press on `Ctrl`/`Alt` on the key bar.
type KeyBarHold = Cell<Option<BarHold>>;
/// The active touch gesture; other pointers (and mouse) wait until it ends.
type Touch = RefCell<TouchGesture>;
/// Two-pointer / iOS Safari pinch-to-resize state over `#term`.
type Pinch = RefCell<PinchZoom>;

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

struct DprListener {
    query: MediaQueryList,
    closure: Closure<dyn FnMut(Event)>,
}

/// Watches `matchMedia("(resolution: <dpr>dppx)")` with a one-shot `change` listener and
/// re-arms with the new DPR whenever it changes (including when a `change` fires after an
/// `A -> B -> A` transition), removing and dropping each old `(MediaQueryList, Closure)`
/// pair so moving across displays or stopping the shell never leaks listeners.
#[derive(Default)]
pub(crate) struct DprWatch {
    state: Cell<DprWatchState>,
    active: RefCell<Option<DprListener>>,
}

impl DprWatch {
    /// Marks the active one-shot listener as consumed when its `change` event fires so
    /// [`Self::arm`] always registers a fresh listener even if `dpr` bounced back to its
    /// previous value.
    pub(crate) fn on_fired(&self) {
        let mut state = self.state.get();
        state.on_fired();
        self.state.set(state);
    }

    pub(crate) fn arm(&self, shell: &Rc<Shell>) {
        if shell.stopped() {
            self.clear();
            return;
        }
        let dpr = dom::device_pixel_ratio();
        if !self.state.get().needs_arm(dpr) {
            return;
        }
        self.clear();
        let Some(query) = dom::resolution_query(dpr) else {
            return;
        };
        let options = AddEventListenerOptions::new();
        options.set_once(true);
        let weak = Rc::downgrade(shell);
        let closure = Closure::<dyn FnMut(Event)>::new(move |_| {
            if let Some(shell) = weak.upgrade() {
                shell.on_dpr_media_change();
            }
        });
        if query
            .add_event_listener_with_callback_and_add_event_listener_options(
                "change",
                closure.as_ref().unchecked_ref(),
                &options,
            )
            .is_ok()
        {
            let mut state = self.state.get();
            state.mark_armed(dpr);
            self.state.set(state);
            *self.active.borrow_mut() = Some(DprListener { query, closure });
        }
    }

    pub(crate) fn clear(&self) {
        let mut state = self.state.get();
        state.clear();
        self.state.set(state);
        if let Some(listener) = self.active.borrow_mut().take() {
            let _ = listener.query.remove_event_listener_with_callback(
                "change",
                listener.closure.as_ref().unchecked_ref(),
            );
        }
    }
}

struct LifecycleListeners {
    document: EventTarget,
    on_freeze: Closure<dyn FnMut(Event)>,
    on_resume: Closure<dyn FnMut(Event)>,
}

/// Page Lifecycle `"freeze"` / `"resume"` listeners on `document` with guaranteed cleanup
/// in [`Self::clear`] and [`Drop`] (`A1-8`, `A1-9`).
#[derive(Default)]
pub(crate) struct LifecycleWatch {
    active: RefCell<Option<LifecycleListeners>>,
}

impl LifecycleWatch {
    pub(crate) fn install(&self, shell: &Rc<Shell>) -> Result<(), &'static str> {
        self.clear();
        let document: EventTarget = dom::document().ok_or("no document")?.into();
        let on_freeze = {
            let weak: Weak<Shell> = Rc::downgrade(shell);
            Closure::<dyn FnMut(Event)>::new(move |_| {
                if let Some(shell) = weak.upgrade() {
                    lock::on_freeze(&shell);
                }
            })
        };
        let on_resume = {
            let weak: Weak<Shell> = Rc::downgrade(shell);
            Closure::<dyn FnMut(Event)>::new(move |_| {
                if let Some(shell) = weak.upgrade() {
                    lock::on_resume(&shell);
                }
            })
        };
        document
            .add_event_listener_with_callback("freeze", on_freeze.as_ref().unchecked_ref())
            .map_err(|_| "a listener could not be added")?;
        if document
            .add_event_listener_with_callback("resume", on_resume.as_ref().unchecked_ref())
            .is_err()
        {
            let _ = document
                .remove_event_listener_with_callback("freeze", on_freeze.as_ref().unchecked_ref());
            return Err("a listener could not be added");
        }
        *self.active.borrow_mut() = Some(LifecycleListeners {
            document,
            on_freeze,
            on_resume,
        });
        Ok(())
    }

    pub(crate) fn clear(&self) {
        if let Some(listeners) = self.active.borrow_mut().take() {
            let _ = listeners.document.remove_event_listener_with_callback(
                "freeze",
                listeners.on_freeze.as_ref().unchecked_ref(),
            );
            let _ = listeners.document.remove_event_listener_with_callback(
                "resume",
                listeners.on_resume.as_ref().unchecked_ref(),
            );
        }
    }
}

impl Drop for LifecycleWatch {
    fn drop(&mut self) {
        self.clear();
    }
}

struct MotionListener {
    query: MediaQueryList,
    closure: Closure<dyn FnMut(Event)>,
}

/// Watches `matchMedia("(prefers-reduced-motion: reduce)")` with guaranteed cleanup in
/// [`Self::clear`] and [`Drop`].
#[derive(Default)]
pub(crate) struct MotionWatch {
    active: RefCell<Option<MotionListener>>,
}

impl MotionWatch {
    pub(crate) fn install(&self, shell: &Rc<Shell>) -> Result<(), &'static str> {
        self.clear();
        let Some(query) = dom::reduced_motion_query() else {
            return Ok(());
        };
        let weak: Weak<Shell> = Rc::downgrade(shell);
        let closure = Closure::<dyn FnMut(Event)>::new(move |_| {
            if let Some(shell) = weak.upgrade() {
                shell.run(Work::ReducedMotion(dom::prefers_reduced_motion()));
            }
        });
        query
            .add_event_listener_with_callback("change", closure.as_ref().unchecked_ref())
            .map_err(|_| "a listener could not be added")?;
        *self.active.borrow_mut() = Some(MotionListener { query, closure });
        Ok(())
    }

    pub(crate) fn clear(&self) {
        if let Some(listener) = self.active.borrow_mut().take() {
            let _ = listener.query.remove_event_listener_with_callback(
                "change",
                listener.closure.as_ref().unchecked_ref(),
            );
        }
    }
}

impl Drop for MotionWatch {
    fn drop(&mut self) {
        self.clear();
    }
}

/// `window.visualViewport` and the pin last written for it (`--vv-*`), in one place for
/// its listeners ([`install_viewport`]) and for the checks without an event: the shell's
/// beat and the settle checks after the text field's blur (iOS standalone web apps
/// sometimes end a keyboard's dismissal without a last `visualViewport` `resize`).
pub(crate) struct ViewportWatch {
    viewport: VisualViewport,
    pins: Cell<viewport::PinTracker>,
    keyboard: Cell<viewport::KeyboardTracker>,
    kbd_open: Cell<bool>,
    push_back: Cell<viewport::PushBack>,
}

impl ViewportWatch {
    /// Current visual-viewport metrics.
    fn metrics(&self) -> viewport::VisualViewportMetrics {
        dom::visual_viewport_metrics(&self.viewport)
    }

    /// Takes `next` as written and says what changed since the pin written last.
    fn update(&self, next: Option<viewport::ViewportPin>) -> viewport::PinChange {
        let mut pins = self.pins.get();
        let change = pins.update(next);
        self.pins.set(pins);
        change
    }

    /// Updates `body.mr-kbd-open` only when the soft-keyboard-open boolean changes, and
    /// scrolls the page back where the browser pushed it up for nothing
    /// ([`viewport::KeyboardTracker::pushed_up`]); its `scroll` and `resize` bring the pin.
    fn sync_kbd_open(&self, metrics: viewport::VisualViewportMetrics) -> bool {
        let sample = dom::keyboard_sample(metrics);
        let mut keyboard = self.keyboard.get();
        let open = keyboard.update(sample);
        self.keyboard.set(keyboard);
        let mut push_back = self.push_back.get();
        let scroll_back = push_back.take(keyboard.pushed_up(sample));
        self.push_back.set(push_back);
        if scroll_back {
            dom::reset_page_scroll();
        }
        if self.kbd_open.replace(open) == open {
            return false;
        }
        dom::set_kbd_open(open);
        true
    }

    /// Reads the visual viewport and does what its `resize`/`scroll` listener does when
    /// something changed since the pin written last (the pin, and `resize` on `window` for
    /// a new size); while nothing changed, nothing is written.
    pub(crate) fn recheck(&self) -> viewport::PinChange {
        let metrics = self.metrics();
        let next = viewport::viewport_pin(metrics);
        let change = self.update(next);
        let kbd_changed = self.sync_kbd_open(metrics);
        match change {
            viewport::PinChange::Unchanged => {
                if kbd_changed {
                    dom::dispatch_resize();
                }
            }
            viewport::PinChange::Moved => {
                dom::apply_viewport_pin(next);
                if kbd_changed {
                    dom::dispatch_resize();
                }
            }
            viewport::PinChange::Resized => {
                dom::apply_viewport_pin(next);
                dom::dispatch_resize();
            }
        }
        change
    }
}

/// Tracks `window.visualViewport` so `body` (and therefore `#term` and `#field`)
/// follows mobile soft keyboards while keeping full layout size during pinch-zoom
/// (docs/WEB-PHASE-2.md §3). Gives the [`ViewportWatch`] its listeners share, for the
/// checks without an event; `None` in a browser without a visual viewport.
///
/// Installed BEFORE `DomBackend::new_by_id("term")` so:
/// 1. the initial `--vv-*` CSS custom properties are in place before ratzilla's first
///    measurement;
/// 2. our `window` `resize` sync runs BEFORE ratzilla's own `resize` listener, so
///    ratzilla measures `#term` at the updated viewport size in one pass;
/// 3. `visualViewport` `resize`/`scroll` events that change width, height, or zoom state
///    without a browser `window` `resize` (iOS soft keyboard) dispatch `resize` on
///    `window` so ratzilla re-measures `#term`.
pub(crate) fn install_viewport() -> Result<Option<Rc<ViewportWatch>>, &'static str> {
    let window = dom::window().ok_or("no window")?;
    let Some(viewport) = window.visual_viewport() else {
        return Ok(None);
    };
    let initial_metrics = dom::visual_viewport_metrics(&viewport);
    let initial = viewport::viewport_pin(initial_metrics);
    dom::apply_viewport_pin(initial);
    let mut keyboard = viewport::KeyboardTracker::default();
    let initial_kbd = keyboard.update(dom::keyboard_sample(initial_metrics));
    if initial_kbd {
        dom::set_kbd_open(true);
    }
    let watch = Rc::new(ViewportWatch {
        viewport: viewport.clone(),
        pins: Cell::new(viewport::PinTracker::new(initial)),
        keyboard: Cell::new(keyboard),
        kbd_open: Cell::new(initial_kbd),
        push_back: Cell::new(viewport::PushBack::default()),
    });

    on(&window, "resize", {
        let watch = watch.clone();
        move |_| {
            let metrics = watch.metrics();
            let next = viewport::viewport_pin(metrics);
            if watch.update(next) != viewport::PinChange::Unchanged {
                dom::apply_viewport_pin(next);
            }
            let _ = watch.sync_kbd_open(metrics);
        }
    })?;

    for kind in ["resize", "scroll"] {
        on(&viewport, kind, {
            let watch = watch.clone();
            move |_| {
                let _ = watch.recheck();
            }
        })?;
    }
    Ok(Some(watch))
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
    // (step 15 / Task 129, docs/WEB-PHASE-2.md §3).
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

    // Hidden file picker (step 16): chosen files are read into `App::on_files`, cancel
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
    // dropped files go to `App::on_files` and drops without files (links, text) are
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

/// A tap or primary press on the native text field's Send button (`mr.text_field=always`):
/// `pointerdown` with `preventDefault` leaves the soft keyboard as it is (open stays open,
/// closed stays closed) while sending `ShellCommand::Submit`.
fn field_send_down(shell: &Rc<Shell>, event: &PointerEvent) {
    if shell.stopped() {
        return;
    }
    shell.cancel_glide();
    if !is_touch(event) && event.button() != 0 {
        return;
    }
    event.prevent_default();
    if shell.field().send_button().disabled() {
        return;
    }
    shell.run_gesture(
        Work::Input(InputEvent::Shell(ShellCommand::Submit)),
        GestureFocus::Preserve,
    );
    shell.observe_pointer_type(&event.pointer_type());
}

/// Intercepts `beforeinput` on `#field-text` / `#field-line` / `#field-secret` for step 14's latched
/// `Ctrl`/`Alt` chords (phone soft keyboards) and mobile soft-keyboard line-break submits.
fn field_beforeinput(shell: &Rc<Shell>, event: &DomInputEvent) {
    if shell.stopped() {
        return;
    }
    if shell.field().is_desktop() {
        let field = shell.field();
        if !field
            .typing()
            .allows(&event.input_type(), field.is_composing())
        {
            event.prevent_default();
        }
        return;
    }
    let input_type = event.input_type();
    let data = event.data();
    let (action, _) = shell.handle_field_beforeinput(&input_type, data.as_deref());
    match action {
        BeforeInputAction::Allow => {}
        BeforeInputAction::Key(key) => {
            event.prevent_default();
            if keys::accepts(key, shell.binds(key)) {
                shell.run_gesture(Work::Input(InputEvent::Key(key)), GestureFocus::KeyOrBar);
            }
        }
        BeforeInputAction::Submit => {
            event.prevent_default();
            shell.run_gesture(
                Work::Input(InputEvent::Shell(ShellCommand::Submit)),
                GestureFocus::Preserve,
            );
        }
    }
}

/// Pushes the native field's full text and grapheme-aligned caret to `App` as one `Edit`.
/// Not when the field has lost the focus meanwhile and its text is the engine's already (a
/// tap on a message commits an open word on blur): the caret the browser reports for a
/// blurred field must not replace the engine's, nor take the focus back.
fn field_input(shell: &Rc<Shell>) {
    if shell.stopped() {
        return;
    }
    shell.field().note_dom_changed();
    let Some((text, cursor)) = shell.field().read_value_and_cursor() else {
        return;
    };
    if !shell.field().is_dom_focused() && shell.active_text_matches(&text) {
        return;
    }
    shell.run(Work::Input(InputEvent::Edit { text, cursor }));
}

/// Something was typed into the field on a computer: its text goes to the app, or, where it is
/// not from an input method or a dead key, the app's into the field.
fn desktop_input(shell: &Rc<Shell>, event: Option<&DomInputEvent>) {
    if shell.stopped() {
        return;
    }
    let (field, kind) = (shell.field(), event.map(DomInputEvent::input_type));
    let typed = !field.drops_input(false)
        && kind
            .as_deref()
            .is_none_or(|kind| field.typing().allows(kind, field.is_composing()));
    if field.is_for_secret() {
        // What a composition makes is known at its end.
        if !field.is_composing() {
            let inserted = typed && kind.as_deref() == Some("insertText");
            desktop_secret(
                shell,
                event.filter(|_| inserted).and_then(DomInputEvent::data),
            );
        }
    } else if typed {
        desktop_edit(shell);
    } else {
        shell.rewrite_field();
    }
}

/// Empties the field for a secret on a computer and hands the app what was typed there. That is
/// what the browser says was typed, never what the field holds: a password manager may have
/// put something there.
fn desktop_secret(shell: &Rc<Shell>, typed: Option<String>) {
    let typed = Zeroizing::new(typed.unwrap_or_default());
    shell.rewrite_field();
    for key in typing::secret_keys(&typed) {
        shell.run(Work::Input(InputEvent::Key(key)));
    }
}

/// A composition in the field on a computer is over. Its text is the app's already, unless the
/// browser says the last of it only now, or right after this.
fn desktop_composed(shell: &Rc<Shell>, event: Option<&CompositionEvent>) {
    if shell.field().drops_input(true) {
        shell.rewrite_field();
    } else if shell.field().is_for_secret() {
        desktop_secret(shell, event.and_then(CompositionEvent::data));
    } else {
        desktop_edit(shell);
    }
}

/// Hands the field's text and caret on a computer to the app if they are not the app's.
fn desktop_edit(shell: &Rc<Shell>) {
    let Some(InputEvent::Edit { text, cursor }) = shell.desktop_edit() else {
        shell.rewrite_field();
        return;
    };
    if shell.active_text_and_cursor_matches(&text, cursor) {
        // Out of a composition the field may still want the text around the caret.
        shell.follow_app();
        return;
    }
    // A click ends a composition and takes the focus first: the caret of a field without it is
    // not where the app's is.
    if !shell.field().is_dom_focused() && shell.active_text_matches(&text) {
        return;
    }
    shell.run(Work::Input(InputEvent::Edit { text, cursor }));
}

/// Pushes caret movement or non-collapsed composer selection inside the focused native field to `App`.
fn field_selection(shell: &Rc<Shell>) {
    if !shell.stopped() && shell.field().is_desktop() {
        shell.field().hold_caret();
        return;
    }
    if shell.stopped()
        || shell.is_busy()
        || !shell.field().active()
        || !shell.field().is_dom_focused()
        || shell.field().is_composing()
    {
        return;
    }
    let Some((kind, text, selection)) = shell.field().read_selection() else {
        return;
    };
    match selection {
        FieldSelection::Caret(cursor) => {
            shell.set_composer_selection(None);
            if !shell.active_text_and_cursor_matches(&text, cursor) {
                shell.run(Work::Input(InputEvent::Edit { text, cursor }));
            }
        }
        FieldSelection::Range(start, end) => {
            if kind == TextKind::Composer {
                shell.set_composer_selection(Some((start, end)));
            } else {
                shell.set_composer_selection(None);
            }
        }
    }
}

/// A key: to the app, with the browser's own action stopped, only when the engine binds
/// it in the current screen to an action not hidden in the browser.
fn keydown(shell: &Rc<Shell>, event: &KeyboardEvent) {
    // Once the app is closed or stopped, every key is the browser's again.
    if shell.stopped() {
        return;
    }
    shell.cancel_glide();
    let (key, code) = (event.key(), event.code());
    // The update prompt's Reload button, a real button in the top bar: Enter and Space
    // press it (the browser does, so the key must not be stopped or sent to the app),
    // and Escape lets go of it.
    let target = event.target();
    if let Some(el) = target
        .as_ref()
        .and_then(|target| target.dyn_ref::<Element>())
        && el.id() == "bar-reload"
    {
        match keys::reload_button_key(
            &key,
            event.ctrl_key() || shell.latch().ctrl.is_active(),
            event.alt_key() || shell.latch().alt.is_active(),
            event.meta_key(),
        ) {
            ReloadButtonKey::Activate => return,
            ReloadButtonKey::Blur => {
                if let Some(button) = el.dyn_ref::<HtmlElement>() {
                    let _ = button.blur();
                }
                shell.recover_field_focus();
                event.prevent_default();
                return;
            }
            ReloadButtonKey::Pass => {}
        }
    }
    let down = KeyDown {
        key: &key,
        code: &code,
        ctrl: event.ctrl_key(),
        alt: event.alt_key(),
        shift: event.shift_key(),
        meta: event.meta_key(),
        alt_graph: event.get_modifier_state("AltGraph"),
        composing: event.is_composing(),
        key_code: event.key_code(),
        repeat: event.repeat(),
    };
    // While the video overlay is topmost, let the browser exit element fullscreen on Esc
    // first, trap Tab inside the overlay's visible controls, route keys bound by the
    // engine in video mode (Esc, q, F1, plus Save/Help/Palette under custom bindings),
    // let native `<video controls>` / overlay buttons keep Space, Enter, Arrow, etc., and
    // swallow scrolling keys on the bare overlay container.
    if shell.video_interactive() {
        let on_control = target.as_ref().is_some_and(|t| {
            shell
                .video()
                .is_some_and(|video| video.is_control_target(t))
        });
        let fullscreen = crate::video_dom::document_fullscreen_element().is_some();
        let ctrl = event.ctrl_key() || shell.latch().ctrl.is_active();
        let alt = event.alt_key() || shell.latch().alt.is_active();
        let meta = event.meta_key();
        if !ctrl
            && !alt
            && !meta
            && key == "Tab"
            && let Some(video) = shell.video()
        {
            video.note_tab_direction(event.shift_key());
        }
        let engine_bound = shell.peek_keydown(down).is_some_and(|k| shell.binds(k));
        match crate::video::route_key(&key, ctrl, alt, meta, on_control, fullscreen, engine_bound) {
            crate::video::KeyRoute::Native | crate::video::KeyRoute::ExitFullscreen => return,
            crate::video::KeyRoute::Swallow => {
                event.prevent_default();
                return;
            }
            crate::video::KeyRoute::Engine => {}
        }
    }
    if shell.emoji_interactive() {
        if target
            .as_ref()
            .is_some_and(|t| shell.emoji().is_some_and(|e| e.is_overlay_target(t)))
        {
            return;
        }
        if key == "Escape" {
            event.prevent_default();
            shell.run(Work::EmojiClose);
            return;
        }
        // Always allow Tab to move focus back into `#emoji-overlay` if focus escaped.
        if key == "Tab" {
            return;
        }
        return;
    }
    // Step 15: keys in the native text field edit natively unless they mean more than
    // editing (Enter, Esc, Tab, Up/Down, PageUp/PageDown, F-keys, app Ctrl/Alt chords,
    // or any key with step 14's key-bar latch active).
    let in_field = target
        .as_ref()
        .is_some_and(|t| shell.field().is_field_target(t));
    if in_field && !shell.field().is_desktop() {
        let (action, had_bar_modifier) = shell.route_field_key(&down, dom::now_ms());
        let key = match action {
            FieldKeyAction::Engine(key) => key,
            FieldKeyAction::Submit => {
                // Return sends (the setting "Enter on phones"); the keyboard stays as it is.
                event.prevent_default();
                shell.run_gesture(
                    Work::Input(InputEvent::Shell(ShellCommand::Submit)),
                    GestureFocus::Preserve,
                );
                return;
            }
            FieldKeyAction::Ignore => {
                // Safari's confirming Enter immediately after compositionend: neither send
                // nor insert a stray newline.
                event.prevent_default();
                return;
            }
            FieldKeyAction::Native => return,
        };
        if !keys::accepts(key, shell.binds(key)) {
            if had_bar_modifier && !event.ctrl_key() && !event.alt_key() && !event.meta_key() {
                event.prevent_default();
            }
            return;
        }
        event.prevent_default();
        shell.run_gesture(Work::Input(InputEvent::Key(key)), GestureFocus::KeyOrBar);
        return;
    }
    if shell.field().is_desktop() {
        match shell.desktop_keydown(&down, in_field) {
            Step::Native => {}
            Step::Stop => event.prevent_default(),
            Step::Key(key) => {
                event.prevent_default();
                shell.run_gesture(Work::Input(InputEvent::Key(key)), GestureFocus::KeyOrBar);
            }
        }
        return;
    }
    let had_bar_modifier = shell.latch_active();
    let Some(key) = shell.apply_keydown(down) else {
        return;
    };
    if !keys::accepts(key, shell.binds(key)) {
        if had_bar_modifier && !event.ctrl_key() && !event.alt_key() && !event.meta_key() {
            event.prevent_default();
        }
        return;
    }
    event.prevent_default();
    shell.run_gesture(Work::Input(InputEvent::Key(key)), GestureFocus::KeyOrBar);
}

/// Pasted files and pictures go to `App::on_files`; otherwise pasted text becomes
/// `InputEvent::Paste(text)` while the grid takes keys and on a computer, or pastes natively
/// into a phone's `#field` when focused (and `input` carries the result to the engine as `InputEvent::Edit`).
fn paste(shell: &Rc<Shell>, event: &ClipboardEvent) {
    if shell.stopped() {
        return;
    }
    // Files and pictures first: copying a file in a desktop file manager can also put its
    // name or path in `text/plain`, which must not be pasted alongside the file.
    if files_dom::paste_files(shell, event) {
        return;
    }
    // On a computer the app pastes, as everywhere.
    if !shell.field().is_desktop()
        && event
            .target()
            .is_some_and(|target| shell.field().is_field_target(&target))
    {
        return;
    }
    let Some(data) = event.clipboard_data() else {
        return;
    };
    let Ok(text) = data.get_data("text/plain") else {
        return;
    };
    if text.is_empty() {
        return;
    }
    event.prevent_default();
    shell.run(Work::Input(InputEvent::Paste(text)));
}

/// A mouse event for the app at a cell.
fn mouse(kind: MouseEventKind, (column, row): (u16, u16), event: &web_sys::MouseEvent) -> Work {
    Work::Input(InputEvent::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: pointer::modifiers(event.shift_key(), event.ctrl_key(), event.alt_key()),
    }))
}

/// A touch-synthesized mouse event (no keyboard modifiers).
fn touch_mouse(kind: MouseEventKind, (column, row): (u16, u16)) -> Work {
    Work::Input(InputEvent::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }))
}

/// Delivers the engine input events produced by a touch gesture.
fn emit_touch(shell: &Rc<Shell>, effect: TouchEffect, time_ms: f64) {
    match effect {
        TouchEffect::Tap { cell } => {
            if let Some(key) = shell.key_bar_hit(cell.0, cell.1) {
                shell.press_bar_key(key);
                return;
            }
            if shell.is_composer_send_hit(cell.0, cell.1) {
                shell.press_composer_send();
                return;
            }
            let gesture = if shell.is_paste_text_hit(cell.0, cell.1) {
                GestureFocus::Preserve
            } else {
                GestureFocus::GridTap {
                    tapped_text_hit: shell.is_text_hit(cell.0, cell.1),
                }
            };
            shell.run_gesture(
                touch_mouse(MouseEventKind::Down(MouseButton::Left), cell),
                gesture,
            );
            shell.run(touch_mouse(MouseEventKind::Up(MouseButton::Left), cell));
        }
        TouchEffect::LongPress { cell } => {
            if let Some(key) = shell.key_bar_hit(cell.0, cell.1) {
                if matches!(key, BarKey::Ctrl | BarKey::Alt) {
                    shell.long_press_bar_key(key);
                }
                return;
            }
            if shell.is_composer_send_hit(cell.0, cell.1) {
                return;
            }
            shell.run(touch_mouse(MouseEventKind::Down(MouseButton::Right), cell));
            shell.run(touch_mouse(MouseEventKind::Up(MouseButton::Right), cell));
        }
        TouchEffect::Swipe { lines, cell } => {
            shell.run(Work::Input(InputEvent::Scroll {
                column: cell.0,
                row: cell.1,
                lines,
            }));
        }
        TouchEffect::GlideStart {
            velocity_px_per_ms,
            cell,
        } => {
            shell.start_glide(velocity_px_per_ms, cell, time_ms);
        }
    }
}

fn is_touch(event: &PointerEvent) -> bool {
    event.pointer_type() == "touch"
}

/// Refreshes `#term`'s hover cursor class for a non-touch pointer event's cell.
fn refresh_hover_cursor(shell: &Shell, event: &PointerEvent) {
    if shell.stopped() {
        return;
    }
    if shell.emoji_interactive() || shell.video_interactive() {
        shell.reset_hover_cursor();
    } else if let Some(cell) = shell
        .cached_grid()
        .and_then(|grid| grid.cell_at(event.client_x().into(), event.client_y().into()))
    {
        shell.update_hover_cursor(cell.0, cell.1);
    } else {
        shell.reset_hover_cursor();
    }
}

/// The press held, if `event` is its pointer's.
fn pressed(held: &Held, event: &PointerEvent) -> Option<Press> {
    held.get()
        .filter(|press| press.pointer == event.pointer_id())
}

fn spawn_long_press(
    shell: &Rc<Shell>,
    touch: &Rc<Touch>,
    pointer: i32,
    generation: u64,
    start_cell: Option<(u16, u16)>,
) {
    let shell_weak = Rc::downgrade(shell);
    let touch_ref = touch.clone();
    let delay_ms = if start_cell.is_some_and(|c| {
        matches!(
            shell.key_bar_hit(c.0, c.1),
            Some(BarKey::Ctrl | BarKey::Alt)
        )
    }) {
        pointer::KEYBAR_LONG_PRESS_MS
    } else {
        pointer::LONG_PRESS_MS
    };
    let deadline = Instant::now() + Duration::from_millis(delay_ms);
    wasm_bindgen_futures::spawn_local(async move {
        sleep_until(deadline).await;
        let Some(shell) = shell_weak.upgrade() else {
            return;
        };
        if shell.stopped() {
            return;
        }
        let effect = touch_ref.borrow_mut().long_press(pointer, generation);
        if let Some(effect) = effect {
            emit_touch(&shell, effect, 0.0);
        }
    });
}

#[expect(
    clippy::too_many_arguments,
    reason = "DOM pointer state cells shared across term listeners"
)]
fn pointer_down(
    shell: &Rc<Shell>,
    term: &Element,
    held: &Held,
    bar_hold: &Rc<KeyBarHold>,
    bar_hold_gen: &Cell<u64>,
    touch: &Rc<Touch>,
    pinch: &Pinch,
    event: &PointerEvent,
) {
    if shell.stopped() {
        return;
    }
    shell.cancel_glide();
    shell.field().commit_composition();
    shell.observe_pointer_type(&event.pointer_type());
    if is_touch(event) {
        shell.reset_hover_cursor();
        // One pointer at a time: ignore touch while a mouse drag or bar hold is active.
        if held.get().is_some() || bar_hold.get().is_some() {
            return;
        }
        let x = f64::from(event.client_x());
        let y = f64::from(event.client_y());
        let time_ms = event.time_stamp();
        let pointer = event.pointer_id();
        if event.is_primary() {
            pinch.borrow_mut().reset_for_primary(pointer);
            shell.viewer_reset_for_primary(pointer);
            touch.borrow_mut().reset_for_primary(pointer);
        }
        if dom::is_page_zoomed() {
            pinch.borrow_mut().clear();
            if !event.is_primary() || touch.borrow().is_active() {
                touch.borrow_mut().clear();
                return;
            }
            let Some(grid) = shell.grid(term) else {
                return;
            };
            let start_cell = grid.cell_at(x, y);
            let Some(generation) = touch.borrow_mut().down(pointer, x, y, time_ms, &grid) else {
                return;
            };
            spawn_long_press(shell, touch, pointer, generation, start_cell);
            return;
        }
        if shell.viewer_interactive() {
            pinch.borrow_mut().clear();
            let pinch_start = shell.viewer_pointer_down(pointer, x, y);
            if pinch_start == PinchStart::Started {
                touch.borrow_mut().clear();
                event.prevent_default();
                let _ = term.set_pointer_capture(pointer);
                return;
            }
            if shell.viewer_blocks_single_touch() {
                event.prevent_default();
                return;
            }
            let Some(grid) = shell.grid(term) else {
                return;
            };
            let start_cell = grid.cell_at(x, y);
            let Some(generation) = touch.borrow_mut().down(pointer, x, y, time_ms, &grid) else {
                return;
            };
            event.prevent_default();
            let _ = term.set_pointer_capture(pointer);
            spawn_long_press(shell, touch, pointer, generation, start_cell);
            return;
        }
        let pinch_start = pinch.borrow_mut().down(pointer, x, y, false);
        if pinch_start == PinchStart::Started {
            touch.borrow_mut().clear();
            event.prevent_default();
            let _ = term.set_pointer_capture(pointer);
            return;
        }
        if pinch.borrow().blocks_single_touch() {
            event.prevent_default();
            return;
        }
        let Some(grid) = shell.grid(term) else {
            return;
        };
        let start_cell = grid.cell_at(x, y);
        let Some(generation) = touch.borrow_mut().down(pointer, x, y, time_ms, &grid) else {
            return;
        };
        event.prevent_default();
        let _ = term.set_pointer_capture(pointer);
        spawn_long_press(shell, touch, pointer, generation, start_cell);
        return;
    }

    // Another pointer is dragging (touch, pinch, or another mouse/pen): this one waits.
    if touch.borrow().is_active()
        || pinch.borrow().blocks_single_touch()
        || shell.viewer_blocks_single_touch()
        || bar_hold
            .get()
            .is_some_and(|h| h.pointer != event.pointer_id())
        || held
            .get()
            .is_some_and(|press| press.pointer != event.pointer_id())
    {
        return;
    }
    let Some(button) = pointer::button(event.button()) else {
        return;
    };
    let Some(cell) = shell
        .grid(term)
        .and_then(|grid| grid.cell_at(event.client_x().into(), event.client_y().into()))
    else {
        return;
    };
    if button == MouseButton::Left
        && let Some(key) = shell.key_bar_hit(cell.0, cell.1)
    {
        event.prevent_default();
        if matches!(key, BarKey::Ctrl | BarKey::Alt) {
            let pointer = event.pointer_id();
            let _ = term.set_pointer_capture(pointer);
            let generation = bar_hold_gen.get().wrapping_add(1);
            bar_hold_gen.set(generation);
            let hold = BarHold {
                pointer,
                key,
                generation,
            };
            bar_hold.set(Some(hold));
            let shell_weak = Rc::downgrade(shell);
            let bar_hold_ref = bar_hold.clone();
            let deadline = Instant::now() + Duration::from_millis(pointer::KEYBAR_LONG_PRESS_MS);
            wasm_bindgen_futures::spawn_local(async move {
                sleep_until(deadline).await;
                let Some(shell) = shell_weak.upgrade() else {
                    return;
                };
                if shell.stopped() {
                    return;
                }
                if bar_hold_ref.get() == Some(hold) {
                    bar_hold_ref.set(None);
                    shell.long_press_bar_key(key);
                }
            });
        } else {
            shell.press_bar_key(key);
        }
        return;
    }
    if button == MouseButton::Left && shell.is_composer_send_hit(cell.0, cell.1) {
        event.prevent_default();
        shell.press_composer_send();
        return;
    }
    // No selection of the grid's text, no focus moved; the drag stays ours when the
    // pointer leaves the grid.
    event.prevent_default();
    let pointer = event.pointer_id();
    let _ = term.set_pointer_capture(pointer);
    held.set(Some(Press {
        pointer,
        button,
        cell,
        moved: false,
    }));
    shell.set_pointer_held(true);
    let gesture = if button == MouseButton::Left {
        if shell.is_paste_text_hit(cell.0, cell.1) {
            GestureFocus::Preserve
        } else {
            GestureFocus::GridTap {
                tapped_text_hit: shell.is_text_hit(cell.0, cell.1),
            }
        }
    } else {
        GestureFocus::None
    };
    shell.run_gesture(mouse(MouseEventKind::Down(button), cell, event), gesture);
}

fn pointer_move(
    shell: &Rc<Shell>,
    term: &Element,
    held: &Held,
    bar_hold: &KeyBarHold,
    touch: &Touch,
    pinch: &Pinch,
    event: &PointerEvent,
) {
    if shell.stopped() {
        return;
    }
    if is_touch(event) {
        let pointer = event.pointer_id();
        let x = f64::from(event.client_x());
        let y = f64::from(event.client_y());
        let time_ms = event.time_stamp();
        let page_zoomed = dom::is_page_zoomed();
        if !page_zoomed && shell.viewer_interactive() {
            pinch.borrow_mut().clear();
            let (cancel_touch, blocked) = shell.viewer_pointer_move(pointer, x, y);
            if cancel_touch {
                touch.borrow_mut().clear();
            }
            if blocked {
                return;
            }
        } else {
            let (delta, blocked) = {
                let mut p = pinch.borrow_mut();
                (
                    p.move_to(pointer, x, y, page_zoomed || shell.viewer_interactive()),
                    p.blocks_single_touch(),
                )
            };
            if delta != 0 {
                shell.run(Work::StepTextSize(delta));
            }
            if blocked {
                return;
            }
        }
        let Some(grid) = shell.grid(term) else {
            return;
        };
        let effect = touch.borrow_mut().move_to(pointer, x, y, time_ms, &grid);
        if let Some(effect) = effect {
            emit_touch(shell, effect, time_ms);
        }
        return;
    }
    if let Some(hold) = bar_hold.get().filter(|h| h.pointer == event.pointer_id()) {
        let on_key = shell
            .grid(term)
            .and_then(|grid| grid.cell_at(event.client_x().into(), event.client_y().into()))
            .and_then(|cell| shell.key_bar_hit(cell.0, cell.1))
            == Some(hold.key);
        if !on_key {
            bar_hold.set(None);
        }
        return;
    }
    if !is_touch(event) && held.get().is_none() {
        refresh_hover_cursor(shell, event);
    }
    let Some(press) = pressed(held, event) else {
        return;
    };
    let Some(cell) = shell
        .grid(term)
        .and_then(|grid| grid.cell_near(event.client_x().into(), event.client_y().into()))
    else {
        return;
    };
    // A drag is told cell by cell, as a terminal reports it.
    if cell == press.cell {
        return;
    }
    held.set(Some(Press {
        cell,
        moved: true,
        ..press
    }));
    shell.run(mouse(MouseEventKind::Drag(press.button), cell, event));
}

fn pointer_up(
    shell: &Rc<Shell>,
    term: &Element,
    held: &Held,
    bar_hold: &KeyBarHold,
    touch: &Touch,
    pinch: &Pinch,
    event: &PointerEvent,
) {
    if is_touch(event) {
        let pointer = event.pointer_id();
        let x = f64::from(event.client_x());
        let y = f64::from(event.client_y());
        let time_ms = event.time_stamp();
        pinch.borrow_mut().up(pointer);
        let viewer_up = shell.viewer_pointer_up(pointer, x, y);
        let effect = if viewer_up.suppress_tap {
            touch.borrow_mut().cancel(pointer);
            None
        } else {
            touch.borrow_mut().up(pointer, time_ms)
        };
        if !shell.stopped() {
            if let Some(swipe) = viewer_up.swipe {
                let older = matches!(swipe, pointer::ViewerSwipe::Older);
                shell.run(Work::Input(InputEvent::Shell(ShellCommand::ViewerStep(
                    older,
                ))));
            } else if let Some(effect) = effect {
                emit_touch(shell, effect, time_ms);
            }
        }
        return;
    }
    if let Some(hold) = bar_hold.get().filter(|h| h.pointer == event.pointer_id()) {
        bar_hold.set(None);
        if !shell.stopped() {
            shell.press_bar_key(hold.key);
        }
        return;
    }
    let Some(press) = pressed(held, event) else {
        return;
    };
    held.set(None);
    shell.set_pointer_held(false);
    if shell.stopped() {
        return;
    }
    let cell = if press.moved {
        shell
            .grid(term)
            .and_then(|grid| grid.cell_near(event.client_x().into(), event.client_y().into()))
            .unwrap_or(press.cell)
    } else {
        press.cell
    };
    shell.run(mouse(MouseEventKind::Up(press.button), cell, event));
    refresh_hover_cursor(shell, event);
}

/// Wheel over the grid: pixel, line and page modes brought to signed whole lines. With
/// Ctrl it is the browser's zoom. Horizontal-only wheel events still prevent default so
/// sideways trackpad swipes cannot trigger browser back/forward navigation.
fn wheel(shell: &Rc<Shell>, term: &Element, scroll: &Cell<WheelScroll>, event: &WheelEvent) {
    if event.ctrl_key() || shell.stopped() {
        return;
    }
    let delta_y = event.delta_y();
    let delta_x = event.delta_x();
    let has_y = delta_y.is_finite() && delta_y != 0.0;
    let has_x = delta_x.is_finite() && delta_x != 0.0;
    if !has_y && !has_x {
        return;
    }
    event.prevent_default();
    if !has_y {
        return;
    }
    shell.cancel_glide();
    let Some(grid) = shell.grid(term) else {
        return;
    };
    let Some(cell) = grid.cell_near(event.client_x().into(), event.client_y().into()) else {
        return;
    };
    let pane_key = shell.scroll_pane_key(cell.0, cell.1);
    let mut state = scroll.get();
    let result = state.feed(
        delta_y,
        event.delta_mode(),
        event.time_stamp(),
        pane_key,
        &grid,
    );
    scroll.set(state);
    if let Some(lines) = result {
        shell.run(Work::Input(InputEvent::Scroll {
            column: cell.0,
            row: cell.1,
            lines,
        }));
    }
}
