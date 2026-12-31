//! Fingers on the page as the browser counts them, beside the pointer events of `pointers.rs`: iOS
//! Safari's own pinch, and the page's `touch…` events, which still come when the grid was built anew
//! under a finger and its pointer events are gone.

use std::rc::Rc;

use js_sys::Reflect;
use matrix_rat_engine::engine::yield_turn;
use wasm_bindgen::JsValue;
use web_sys::{Document, Element, Event, TouchEvent, Window};

use super::pointers::Pointers;
use crate::dom;
use crate::listener::{NotAdded, on, on_active, with};
use crate::shell::Work;

pub(super) fn install(
    pointers: &Rc<Pointers>,
    window: &Window,
    document: &Document,
    term: &Element,
) -> Result<(), NotAdded> {
    // A touch on the grid is all ours: taps, swipes and long presses come from the
    // pointer events. Its `touchend` is cancelled so the browser makes no mouse
    // events and no click of it as well. On iOS those follow some 40 ms after the tap and,
    // under a one-line field (which lets taps through to the grid), move the focus to the
    // page: the field a tap had just focused lost it before its keyboard could open.
    on_active(
        term,
        "touchend",
        with(&pointers.shell, |shell, event: &Event| {
            if !shell.stopped() && !dom::is_page_zoomed() && event.cancelable() {
                event.prevent_default();
            }
        }),
    )?;
    // iOS Safari pinch gestures (`gesturestart`, `gesturechange`, `gestureend`) on
    // `document`: intercept over the chat to step text size, or over the picture viewer
    // to zoom the picture itself; leave alone when externally page-zoomed.
    on_active(
        document,
        "gesturestart",
        with(pointers, Pointers::gesture_start),
    )?;
    on_active(
        document,
        "gesturechange",
        with(pointers, Pointers::gesture_change),
    )?;
    on_active(
        document,
        "gestureend",
        with(pointers, Pointers::gesture_end),
    )?;
    // Native TouchEvent ground-truth reconciliation: catches dropped pointerup/pointercancel
    // events when the DOM grid rebuilds mid-pinch and blocks Safari page-zoom over the chat
    // and picture viewer.
    on_active(
        document,
        "touchstart",
        with(pointers, Pointers::touch_start),
    )?;
    on_active(document, "touchmove", with(pointers, Pointers::touch_move))?;
    on(window, "touchend", with(pointers, Pointers::touch_end))?;
    on(
        window,
        "touchcancel",
        with(pointers, Pointers::touch_cancel),
    )
}

/// What the browser gives `event` as `name`, where that is a number.
pub(super) fn number(event: &Event, name: &str) -> Option<f64> {
    Reflect::get(event, &JsValue::from_str(name)).ok()?.as_f64()
}

impl Pointers {
    /// Whether two fingers are the browser's now: it moves and zooms the page, or the video's
    /// controls get them.
    fn leaves_two_fingers(&self) -> bool {
        self.shell.stopped() || dom::is_page_zoomed() || self.shell.video_interactive()
    }

    fn gesture_start(self: &Rc<Self>, event: &Event) {
        if self.leaves_two_fingers() {
            return;
        }
        event.prevent_default();
        self.shell.cancel_glide();
        self.touch.borrow_mut().clear();
        if self.shell.viewer_interactive() {
            self.pinch.borrow_mut().clear();
            self.shell.viewer_gesture_start();
        } else {
            self.pinch.borrow_mut().start_scale(false);
        }
    }

    fn gesture_change(self: &Rc<Self>, event: &Event) {
        if self.leaves_two_fingers() {
            return;
        }
        event.prevent_default();
        let Some(scale) = number(event, "scale") else {
            return;
        };
        if self.shell.viewer_interactive() {
            let x = number(event, "clientX").unwrap_or(f64::NAN);
            let y = number(event, "clientY").unwrap_or(f64::NAN);
            self.shell.viewer_gesture_change(scale, x, y);
        } else {
            let delta = self.pinch.borrow_mut().feed_scale(scale, false);
            if delta != 0 {
                self.shell.run(Work::StepTextSize(delta));
            }
        }
    }

    fn gesture_end(self: &Rc<Self>, event: &Event) {
        if !self.leaves_two_fingers() {
            event.prevent_default();
        }
        self.pinch.borrow_mut().end_scale();
        self.shell.viewer_gesture_end();
    }

    fn touch_start(self: &Rc<Self>, event: &TouchEvent) {
        let shell = &self.shell;
        if shell.stopped() {
            return;
        }
        let count = event.touches().length();
        if count == 1 {
            if self.pinch.borrow().blocks_single_touch() {
                self.pinch.borrow_mut().clear();
            }
            if shell.viewer_blocks_single_touch() {
                shell.viewer_clear_gesture();
            }
        }
        if count >= 2 {
            shell.cancel_glide();
            self.touch.borrow_mut().clear();
            if !self.leaves_two_fingers() && event.cancelable() {
                event.prevent_default();
            }
        }
    }

    fn touch_move(self: &Rc<Self>, event: &TouchEvent) {
        if self.leaves_two_fingers() {
            return;
        }
        if event.touches().length() >= 2 && event.cancelable() {
            event.prevent_default();
        }
    }

    fn touch_end(self: &Rc<Self>, event: &TouchEvent) {
        if event.touches().length() != 0 {
            return;
        }
        self.no_finger_is_down();
        // Not at once: its `pointerup`, which makes a tap of it, may still come.
        if let Some(pointer) = self.touch.borrow().active_pointer() {
            let this = self.clone();
            wasm_bindgen_futures::spawn_local(async move {
                yield_turn().await;
                if this.touch.borrow().tracks(pointer) {
                    this.touch.borrow_mut().cancel(pointer);
                }
            });
        }
    }

    fn touch_cancel(self: &Rc<Self>, event: &TouchEvent) {
        if event.touches().length() == 0 {
            self.no_finger_is_down();
            self.touch.borrow_mut().clear();
        }
    }

    fn no_finger_is_down(&self) {
        self.pinch.borrow_mut().sync_no_active_touches();
        self.shell.viewer_sync_no_active_touches();
    }
}
