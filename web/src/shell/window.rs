//! The window around the app: hidden or in front, without the focus, smaller because a phone's
//! keyboard came, back on the network.

use super::{Shell, Work};
use crate::{dom, page, viewport};
use matrix_rat_engine::engine::{Instant, sleep_until, yield_turn};
use std::rc::Rc;
use std::time::Duration;

impl Shell {
    /// Nudges the Matrix worker's sync after returning from background or regaining
    /// connectivity, rate-limited to at most once every 2 seconds.
    pub(crate) fn nudge_sync(self: &Rc<Self>) {
        if self.stopped() {
            return;
        }
        let mut gate = self.sync_nudge.get();
        if !gate.should_nudge(dom::now_ms()) {
            return;
        }
        self.sync_nudge.set(gate);
        self.run(Work::NudgeSync);
    }

    /// The browser has lost its network. The nudge that comes with the next one goes through
    /// however soon it is.
    pub(crate) fn network_gone(self: &Rc<Self>) {
        if self.stopped() {
            return;
        }
        self.sync_nudge.set(page::SyncNudgeGate::default());
        self.run(Work::NetworkGone);
    }

    pub(crate) fn set_window_focused(&self, focused: bool) {
        if self.window_focused.replace(focused) != focused {
            if focused {
                self.grid_draw_needed.set(true);
                self.ask_frame();
            } else if !self.sync_pictures_only() {
                let mut bitmaps = self.bitmaps.try_borrow_mut().ok();
                if let Ok(mut pictures) = self.pictures.try_borrow_mut() {
                    pictures.release_all_anims(bitmaps.as_deref_mut());
                }
                self.grid_draw_needed.set(true);
                self.ask_frame();
            }
        }
    }

    pub(crate) fn set_document_hidden(&self, hidden: bool) {
        if self.document_hidden.replace(hidden) != hidden {
            if hidden {
                if !self.sync_pictures_only() {
                    let mut bitmaps = self.bitmaps.try_borrow_mut().ok();
                    if let Ok(mut pictures) = self.pictures.try_borrow_mut() {
                        pictures.release_all_anims(bitmaps.as_deref_mut());
                    }
                    self.grid_draw_needed.set(true);
                    self.ask_frame();
                }
            } else {
                self.grid_draw_needed.set(true);
                self.ask_frame();
            }
        }
    }

    pub(crate) fn pause_animations_for_pagehide(&self) {
        self.document_hidden.set(true);
        let mut bitmaps = self.bitmaps.try_borrow_mut().ok();
        if let Ok(mut pictures) = self.pictures.try_borrow_mut() {
            pictures.release_all_anims(bitmaps.as_deref_mut());
        }
    }

    pub(crate) fn resume_after_pageshow(&self) {
        let hidden = dom::document_hidden();
        let focused = dom::has_document_focus();
        let hidden_changed = self.document_hidden.replace(hidden) != hidden;
        let focus_changed = self.window_focused.replace(focused) != focused;
        if hidden_changed || focus_changed {
            self.grid_draw_needed.set(true);
            self.ask_frame();
        }
    }

    /// Checks the visual viewport against the pin written last and, if it changed with no
    /// event to say so (iOS standalone web apps sometimes end a keyboard's dismissal without
    /// a last `visualViewport` `resize`, which left a blank band the keyboard's height),
    /// does what its listeners do: the pin, `resize` on `window` for a new size, the text
    /// field's overlay for a pan. Reads only while nothing changed. Outside any draw:
    /// `resize` takes ratzilla's grid out until the next frame.
    pub(crate) fn recheck_viewport(&self) {
        if self.stopped() {
            return;
        }
        let Some(watch) = &self.viewport_watch else {
            return;
        };
        if watch.recheck() == viewport::PinChange::Moved {
            self.sync_overlay_rect();
        }
    }

    /// A key that only a real keyboard has: the phone's own is not open then, whatever a turn
    /// left to doubt, and the page gets the height that the browser tells of.
    pub(crate) fn real_key(&self) {
        if self.viewport_watch.as_ref().is_some_and(|w| w.real_key()) {
            self.recheck_viewport();
        }
    }

    /// After a text field got the focus: what the sizes say of the keyboard goes by that, and it
    /// may be open already. In a turn of its own, as the focus can come from within a sync.
    pub(crate) fn recheck_viewport_after_focus(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        wasm_bindgen_futures::spawn_local(async move {
            yield_turn().await;
            if let Some(shell) = weak.upgrade() {
                shell.recheck_viewport();
            }
        });
    }

    /// After `#field-text`, `#field-line`, or `#field-secret` lost the focus, or any control to the
    /// phone's Back: the keyboard goes away, and the pin is checked again once it has settled
    /// ([`viewport::SETTLE_AFTER_BLUR_MS`]) rather than at the next beat only. Each timer holds the
    /// shell weakly, runs once and does nothing after the shell stopped.
    pub(crate) fn recheck_viewport_after_blur(self: &Rc<Self>) {
        if self.stopped() || self.viewport_watch.is_none() {
            return;
        }
        for delay in viewport::SETTLE_AFTER_BLUR_MS {
            let weak = Rc::downgrade(self);
            let deadline = Instant::now() + Duration::from_millis(delay);
            wasm_bindgen_futures::spawn_local(async move {
                sleep_until(deadline).await;
                if let Some(shell) = weak.upgrade() {
                    shell.recheck_viewport();
                }
            });
        }
    }
}
