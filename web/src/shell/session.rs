//! The session as the page has it: a login, its end, what is let go of then, and another tab that
//! takes it over. What a reload would lose, and the offer of a newer version. Stopping the page
//! itself is in `shell.rs` (`stop_inner`).

use super::{LOAD_AGAIN_KEY, OPEN_ROOM_KEY, Shell, Work};
use crate::field::GestureFocus;
use crate::{dom, files_dom, notify_dom, page};
use matrix_rat_engine::engine::{MatrixEvent, ReloadLoses, UpdateBanner, set_browser_write_fenced};
use std::rc::Rc;

impl Shell {
    /// What leaving the page now would lose (`App::reload_loses`), for the browser's question
    /// (`beforeunload`) and for a page that would load again by itself
    /// ([`Self::reload_by_hand`]) alike. `None` while the app is busy: nobody can tell.
    fn reload_loses(&self) -> Option<ReloadLoses> {
        self.app.try_borrow().ok().map(|app| app.reload_loses())
    }

    /// Leaving the page now would lose something, so the browser asks first (`beforeunload`).
    pub(crate) fn reload_held(&self) -> bool {
        self.reload_loses().is_some_and(ReloadLoses::anything)
    }

    /// A session is kept from here on: the browser is asked to keep it, and the loader
    /// knows whose it is.
    pub(super) fn on_logged_in(&self) {
        dom::note_own_login(true);
        if !self.storage_kept.replace(true) {
            wasm_bindgen_futures::spawn_local(dom::keep_storage());
        }
    }

    /// Tears down session-owned DOM and media resources when a session ends at `event`.
    pub(super) fn on_session_ended(self: &Rc<Self>, event: &MatrixEvent) {
        let nobody_logged_in = page::nobody_logged_in(event);
        if nobody_logged_in {
            // Also where no room was open since the page was loaded.
            dom::session_remove(OPEN_ROOM_KEY);
        }
        if matches!(event, MatrixEvent::LoggedOut) {
            // Not where a login is needed: every start without one says that, and these
            // times are what keeps a page from loading itself again without end. They name
            // nobody and count for half a minute.
            dom::session_remove(LOAD_AGAIN_KEY);
        }
        // What was being written, unless the worker stopped the page.
        crate::written::on_session_end(event);
        // The elements that play sound and video stay for the next session.
        self.stop_audio(false);
        self.close_video(false);
        self.cancel_composition_state();
        self.release_session_media();
        if nobody_logged_in {
            dom::note_own_login(false);
            notify_dom::close_all_notifications(self);
        }
    }

    /// Lets go of all that the page itself holds of a chat: the layers over the grid, the
    /// pictures and what waits to be decoded or read, the downloads, a recording, the badge.
    /// The one place for it, for the end of a session and for a page that stops. What the two
    /// do differently stands with each: sound and video, the text field, the notifications.
    pub(super) fn release_session_media(&self) {
        self.clear_emoji();
        self.cancel_recording();
        self.clear_badge();
        files_dom::let_go_of_downloads();
        self.files.clear_pending();
        crate::encode_dom::terminate();
        notify_dom::clear_notice_key_cache();
        if let Ok(mut avatars) = self.avatars.try_borrow_mut() {
            avatars.clear();
        }
        if let Ok(mut backdrop) = self.backdrop.try_borrow_mut() {
            backdrop.clear();
        }
        if let Ok(mut jumbo) = self.jumbo.try_borrow_mut() {
            jumbo.clear();
        }
        if let Ok(mut pictures) = self.pictures.try_borrow_mut() {
            pictures.clear();
        }
        if self.viewer_open.replace(false) {
            dom::set_viewer_open(false);
        }
        self.last_viewer_id.set(None);
        self.last_viewer_gen.set(None);
        if let Ok(mut vz) = self.viewer_zoom.try_borrow_mut() {
            vz.reset();
        }
        if let Ok(mut queue) = self.decode_queue.try_borrow_mut() {
            queue.clear();
        }
        if let Ok(mut queue) = self.avatar_downscale_queue.try_borrow_mut() {
            queue.clear();
        }
        if let Ok(mut bitmaps) = self.bitmaps.try_borrow_mut() {
            bitmaps.clear();
        }
    }

    /// Arms the browser session write fence synchronously (`H1` / `M1`) so `token_saver`,
    /// `SaveDraft`, `UnknownToken`, and session storage helpers cannot write while this
    /// page has given up `mr.worker`.
    pub(crate) fn arm_write_fence(&self) {
        set_browser_write_fenced(true);
        if let Some(worker) = &self.worker {
            worker.arm_write_fence();
        }
    }

    /// Disarms the browser session write fence once `mr.worker` has been cleanly re-acquired
    /// on `resume`.
    pub(crate) fn disarm_write_fence(&self) {
        set_browser_write_fenced(false);
        if let Some(worker) = &self.worker {
            worker.disarm_write_fence();
        }
    }

    /// Another page of matrix-rat took over while this page still held `mr.worker`
    /// (`lock`): flushes draft & tokens cleanly, stops worker, and shows `text`.
    pub(crate) fn lose(&self, text: &str) {
        self.end_well(text, false);
    }

    /// What the page says where it must not load again by itself: a new start would not have
    /// all that is written and not sent, or leaving the page by hand would make the browser
    /// ask ([`Self::reload_held`]). Nor while the app is busy, when nobody can tell.
    pub(crate) fn reload_by_hand(&self) -> Option<String> {
        let loses = self.reload_loses();
        if loses == Some(ReloadLoses::default()) && self.drafts_stored() {
            return None;
        }
        Some(page::reload_to_continue(loses.unwrap_or_default()))
    }

    /// What the page says when another tab took over: `said`, and what its Reload loses. (Asked
    /// before the page stops, which lets go of the files.)
    pub(crate) fn taken_over(&self, said: &str) -> String {
        page::with_what_is_lost(said, self.reload_loses().unwrap_or_default())
    }

    /// Whether the store holds all that is written and not sent, as far as known.
    pub(super) fn drafts_stored(&self) -> bool {
        !self.draft_refused.get() && self.app.try_borrow().is_ok_and(|app| app.drafts_stored())
    }

    /// Session ownership was already lost (e.g. taken over while frozen, `H1`): arms the
    /// write fence, abandons the worker WITHOUT saving drafts, uploads, or tokens, and
    /// shows `text` with Reload.
    pub(crate) fn abandon(&self, text: &str) {
        self.end_well(text, true);
    }

    /// Invoked by the pure-JS trap guard before releasing Web Locks (`M1`): arms the
    /// write fence and abandons the worker WITHOUT touching the crash overlay (which JS
    /// owns for the trap note).
    pub(crate) fn abandon_for_trap(&self) {
        self.stop_inner("", true, false);
    }

    pub(crate) fn on_update_prompt(&self, banner: UpdateBanner) {
        if self.stopped() {
            return;
        }
        if self.busy.get() {
            self.queue
                .borrow_mut()
                .push_back((Work::UpdateBanner(banner), GestureFocus::None));
            return;
        }
        if let Ok(mut app) = self.app.try_borrow_mut() {
            app.set_update_banner(banner);
            if app.take_dirty() {
                drop(app);
                self.ask_frame();
            }
        }
    }

    pub(crate) fn set_page_note_if_none(&self, note: &'static str) {
        if self.stopped() {
            return;
        }
        if let Ok(mut app) = self.app.try_borrow_mut()
            && !app.has_page_note()
        {
            app.set_page_note(Some(note));
            if app.take_dirty() {
                drop(app);
                self.ask_frame();
            }
        }
    }
}
