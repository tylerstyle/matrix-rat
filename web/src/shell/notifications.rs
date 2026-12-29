//! The browser's notifications: whether one could be shown, taking them away again, and the number
//! on the app's icon. Showing them and the clicks on them are in `crate::notify_dom` and the service
//! worker.

use super::Shell;
use crate::notify::FallbackNote;
use crate::{dom, notify_dom};
use std::rc::Rc;

impl Shell {
    /// Whether this shell currently owns a live Matrix session (started, not stopped, not
    /// `?demo`, not framed). Used to answer `sw.js`'s `notice-probe`.
    pub(crate) fn owns_session(&self) -> bool {
        !self.demo && !self.stopped() && self.worker.is_some() && !dom::is_framed()
    }

    /// Whether the session is ready to act on a clicked notification (room list arrived,
    /// or on the login screen / logged out).
    pub(crate) fn notice_click_ready(&self) -> bool {
        self.app
            .try_borrow()
            .is_ok_and(|app| app.notice_click_ready())
    }

    pub(crate) fn notify_fallback_failed(
        &self,
        worker_supported: bool,
        worker_failed: bool,
    ) -> Option<FallbackNote> {
        self.notify
            .try_borrow_mut()
            .ok()?
            .on_fallback_failed(worker_supported, worker_failed)
    }

    pub(crate) fn notify_worker_rejected(&self) -> bool {
        self.notify
            .try_borrow_mut()
            .is_ok_and(|mut state| state.on_worker_rejected())
    }

    pub(crate) fn notify_worker_shown(&self) {
        if let Ok(mut state) = self.notify.try_borrow_mut() {
            state.on_worker_shown();
        }
    }

    pub(crate) fn register_fallback_notification(
        self: &Rc<Self>,
        tag: Option<String>,
        notification: wasm_bindgen::JsValue,
    ) {
        if let Ok(mut dom_state) = self.notify_dom.try_borrow_mut() {
            dom_state.register_fallback(self, tag, notification);
        }
    }

    pub(crate) fn remove_fallback_notification(
        &self,
        tag: Option<&str>,
        target: &wasm_bindgen::JsValue,
    ) {
        if let Ok(mut dom_state) = self.notify_dom.try_borrow_mut() {
            dom_state.remove_fallback(tag, target);
        }
    }

    pub(crate) fn close_fallback_notifications(&self) {
        if let Ok(mut dom_state) = self.notify_dom.try_borrow_mut() {
            dom_state.clear();
        }
    }

    /// How often all notifications were taken away ([`notify_dom::close_all_notifications`]).
    pub(crate) fn notifications_cleared(&self) -> Option<u64> {
        Some(self.notify_dom.try_borrow().ok()?.times_cleared())
    }

    pub(crate) fn take_fallback_notification(&self, tag: &str) -> Option<wasm_bindgen::JsValue> {
        self.notify_dom
            .try_borrow_mut()
            .ok()?
            .take_fallback_for_tag(tag)
    }

    /// Clears browser notifications for whichever room is currently open at the bottom
    /// of its main timeline (not scrolled up, not in a thread view, not covered by an
    /// overlay), and ends its per-room notice cooldown, called when the tab returns to
    /// visibility.
    pub(crate) fn close_open_room_notifications(self: &Rc<Self>) {
        if self.stopped() {
            return;
        }
        let open = self
            .app
            .try_borrow()
            .ok()
            .and_then(|app| app.open_room_at_main_bottom().map(str::to_owned));
        if let Some(room_id) = open {
            if let Ok(mut app) = self.app.try_borrow_mut() {
                app.clear_room_notice_cooldown(&room_id);
            }
            notify_dom::close_room_notifications(self, &room_id);
        }
    }

    /// Someone else set the badge: the next effects write the page's own again.
    pub(super) fn forget_badge(&self) {
        let mut badge = self.badge.get();
        badge.forget();
        self.badge.set(badge);
    }

    pub(super) fn clear_badge(&self) {
        let mut badge = self.badge.get();
        if badge.clear() {
            self.badge.set(badge);
            dom::clear_app_badge();
        }
    }
}
