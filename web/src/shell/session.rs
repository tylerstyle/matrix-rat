//! The session as the page has it: a login, its end, what is let go of then, and another tab that
//! takes it over. What a reload would lose, and the offer of a newer version. Stopping the page
//! itself is in `shell.rs` (`stop_inner`).

use super::{LOAD_AGAIN_KEY, OPEN_ROOM_KEY, Shell, Work};
use crate::field::GestureFocus;
use crate::{dom, files_dom, notify_dom, page};
use matrix_rat_engine::engine::{
    App, MatrixEvent, ReloadLoses, UpdateBanner, is_browser_write_fenced, set_browser_write_fenced,
};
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

    /// Whether this page still has the login, or has let go of it: to another tab, or as the
    /// browser froze the page. What is kept beside the login is another page's then.
    fn has_the_login(&self) -> bool {
        !self.stopped() && !is_browser_write_fenced()
    }

    /// After each piece of work: what a page left of its drafts goes as the store takes them, and
    /// with a logout.
    pub(super) fn keep_what_still_waits(&self, app: &mut App) {
        let has_the_login = self.has_the_login();
        // (The app says each of these once: a page that gets the login back asks then.)
        let Some(drafts_left) = self.drafts_left.as_ref().filter(|_| has_the_login) else {
            return;
        };
        if app.take_pending_drafts_remove_request() {
            drafts_left.forget(has_the_login);
        } else if let Some(left) = app.take_what_still_waits() {
            drafts_left.still_waits(has_the_login, &left);
        }
    }

    /// The page goes, and with it the drafts that the store has not confirmed: the next one finds
    /// them.
    pub(crate) fn leave_drafts(&self) {
        if let Some(drafts_left) = &self.drafts_left {
            let left = App::drafts_of_a_page_that_goes;
            drafts_left.page_goes(self.has_the_login(), &self.app, left);
        }
    }

    /// The session ends at `event`, and the page goes on, mostly with the login form. What the
    /// page holds of a chat goes ([`Self::let_go_of_session`]); what stands here is what a page
    /// that stops does otherwise ([`Self::stop_inner`]), or not at all.
    pub(super) fn on_session_ended(self: &Rc<Self>, event: &MatrixEvent) {
        let nobody_logged_in = page::nobody_logged_in(event);
        if nobody_logged_in {
            // Also where no room was open since the page was loaded.
            dom::session_remove(OPEN_ROOM_KEY);
            if let Some(drafts_left) = &self.drafts_left {
                drafts_left.forget(self.has_the_login());
            }
        }
        if matches!(event, MatrixEvent::LoggedOut) {
            // Not where a login is needed: every start without one says that, and these
            // times are what keeps a page from loading itself again without end. They name
            // nobody and count for half a minute.
            dom::session_remove(LOAD_AGAIN_KEY);
        }
        // What was being written, unless the worker stopped the page: there it is still
        // offered for copying.
        crate::written::on_session_end(event);
        // The elements that play sound and video stay for the next session: a tap made them
        // ready to play, and the next one may come without a tap.
        self.stop_audio(false);
        self.close_video(false);
        // Only what an input method has begun. The rest of the text is the app's, which writes
        // the field anew after this event, for the login form.
        self.cancel_composition_state();
        self.let_go_of_session();
        // The notifications name rooms and people of a login that is no more. (A page that
        // starts again finds the same login, and leaves them.)
        if nobody_logged_in {
            dom::note_own_login(false);
            notify_dom::close_all_notifications(self);
        }
    }

    /// Lets go of all that the page itself holds of a chat: the layers over the grid, the
    /// pictures and what waits to be decoded or read, the downloads, a recording, the badge.
    /// The one place for it, for the end of a session ([`Self::on_session_ended`]) and for a
    /// page that stops ([`Self::stop_inner`]). What the two do differently stands with each.
    ///
    /// Every field of the shell is named here, without `..`: a new one does not compile until
    /// it is placed. If it holds anything of a chat, let go of it here. A field that is named
    /// but not used is an unused variable, which the checks refuse, too. What the page holds
    /// outside the shell (`thread_local!`) is held to the same by the test in `held.rs`.
    pub(super) fn let_go_of_session(&self) {
        let Self {
            avatars,
            backdrop,
            jumbo,
            pictures,
            bitmaps,
            decode_queue,
            avatar_downscale_queue,
            viewer_open,
            last_viewer_id,
            last_viewer_gen,
            viewer_zoom,
            emoji,
            voice,
            files,
            bar_hold,
            badge: _, // `clear_badge`, below.

            // Each end does these in its own way, and says why.
            audio: _,
            video: _,
            video_interactive: _,
            field: _,
            notify_dom: _,

            // The app ends its own session (`App::reset_session`), and these follow it: the
            // next frame draws the grid anew, and the next work finds no room open.
            app: _,
            terminal: _,
            last_open_room: _,
            last_room_id: _,
            title_on: _,
            close_watcher: _,
            close_watcher_seq: _,
            close_watcher_failed: _,
            overlay_history: _,
            // Empty when a session ends (`run_matrix_batch`), but for what the end itself has put
            // there: a sound that stopped. A page that has stopped empties it (`drain`).
            queue: _,

            // The page's own, whoever is logged in: what it is drawing and how large.
            cursor_el: _,
            cell_metrics: _,
            cached_grid: _,
            field_place: _,
            told: _,
            frame_asked: _,
            raf_id: _,
            on_frame: _,
            grid_draw_needed: _,
            viewer_repaint_pending: _,
            busy: _,
            armed: _,
            // Where the pointer is and how fast a finger let go, not on what.
            last_cursor: _,
            last_hover_cell: _,
            pointer_held: _,
            glide: _,
            // The settings, the device and its window.
            theme_rev: _,
            color_scheme: _,
            scheme_changed: _,
            default_colors: _,
            text_size: _,
            keybar_mode: _,
            pointer_modality: _,
            hardware_keyboard: _,
            use_close_watcher: _,
            back: _,
            document_hidden: _,
            window_focused: _,
            dpr_watch: _,
            lifecycle_watch: _,
            motion_watch: _,
            viewport_watch: _,
            // How the page and its worker stand, and what was tried once already.
            demo: _,
            closed: _,
            draft_refused: _,
            // In the browser's storage, where it goes with a logout (`on_session_ended`), and not
            // with a page that stops.
            drafts_left: _,
            by_itself: _,
            storage_kept: _,
            worker: _,
            notify: _,
            sync_nudge: _,
            syntaxes_state: _,
        } = self;
        if let Some(emoji) = emoji {
            emoji.clear();
        }
        // An arrow that goes on would go on in the login form.
        bar_hold.set(None);
        voice.cancel();
        self.clear_badge();
        files_dom::let_go_of_downloads();
        files.clear_pending();
        crate::encode_dom::terminate();
        notify_dom::clear_notice_key_cache();
        // After a trap one of them may still be borrowed: that one goes with the page.
        if let Ok(mut avatars) = avatars.try_borrow_mut() {
            avatars.clear();
        }
        if let Ok(mut backdrop) = backdrop.try_borrow_mut() {
            backdrop.clear();
        }
        if let Ok(mut jumbo) = jumbo.try_borrow_mut() {
            jumbo.clear();
        }
        if let Ok(mut pictures) = pictures.try_borrow_mut() {
            pictures.clear();
        }
        if viewer_open.replace(false) {
            dom::set_viewer_open(false);
        }
        last_viewer_id.set(None);
        last_viewer_gen.set(None);
        if let Ok(mut zoom) = viewer_zoom.try_borrow_mut() {
            zoom.reset();
        }
        if let Ok(mut queue) = decode_queue.try_borrow_mut() {
            queue.clear();
        }
        if let Ok(mut queue) = avatar_downscale_queue.try_borrow_mut() {
            queue.clear();
        }
        if let Ok(mut bitmaps) = bitmaps.try_borrow_mut() {
            bitmaps.clear();
        }
    }

    /// Arms the browser session write fence synchronously so `token_saver`,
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

    /// Session ownership was already lost (e.g. taken over while frozen): arms the
    /// write fence, abandons the worker WITHOUT saving drafts, uploads, or tokens, and
    /// shows `text` with Reload.
    pub(crate) fn abandon(&self, text: &str) {
        self.end_well(text, true);
    }

    /// Invoked by the pure-JS trap guard before releasing Web Locks: arms the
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
