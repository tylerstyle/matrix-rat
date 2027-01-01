//! Whether the Matrix worker runs, and what happens when it crashes: what waited for its answers
//! is let go, unsent text is saved, a new worker is attached and the open room asked for again.
//! The worker itself is in `matrix/mod.rs`; the end of a session is `App::reset_session`.

use super::{App, rooms};
use crate::matrix::{MatrixCmd, MatrixHandle, SyncStatus};
use crate::modal::Modal;

/// Summary of unsent work rescued during [`App::clear_in_flight_for_restart`].
#[derive(Clone, Copy, Default)]
pub(crate) struct RestartRescue {
    pub(crate) returned_files: bool,
    pub(crate) restored_text: bool,
    /// Files that were being saved: whoever fetched them is gone, and they are not saved.
    pub(crate) unsaved_files: usize,
}

impl RestartRescue {
    /// `said`, and that files were not saved.
    fn with_unsaved(self, said: &str) -> String {
        let unsaved = match self.unsaved_files {
            0 => return said.to_owned(),
            1 => "The file you were saving is not saved; save it again".to_owned(),
            n => format!("{n} files you were saving are not saved; save them again"),
        };
        format!("{}. {unsaved}", said.trim_end_matches(['…', '.']))
    }
}

/// What a window says where something needs the worker and none runs: it is started anew, or has
/// stopped for good. ("Offline" is another thing: the network is gone, and what is sent waits.) It
/// has room in one row of every window on a phone of 36 columns, where a form has 30 for it.
pub(crate) const NOT_CONNECTED: &str = "Not connected; try later.";

/// The same as a notice, which has no full stop.
pub(crate) const NOT_CONNECTED_NOTICE: &str = NOT_CONNECTED.split_at(NOT_CONNECTED.len() - 1).0;

/// Why something was not fetched.
pub(super) const STOPPED: &str = "the connection stopped";

/// Lifecycle state of the background Matrix worker as shown in the status bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum WorkerState {
    /// Normal operation (or `--demo`, which has no worker).
    #[default]
    Running,
    /// The worker crashed and the shell is waiting out the backoff before respawning it,
    /// or a manual restart is in flight.
    Restarting,
    /// The automatic restart budget was exhausted (>3 crashes in 5 minutes); the user must
    /// click `[ Restart ]` or run `Restart connection` from the command palette.
    Stopped,
}

impl App {
    /// True only when running in `--demo` mode (set once at construction; never flips on
    /// a live worker crash or session restart). Legacy tests that attach a mock handle
    /// directly onto `App::demo()` (`app.matrix = Some(_)`) are treated as live while the
    /// handle is present.
    pub(crate) fn is_demo(&self) -> bool {
        self.is_demo && self.matrix.is_none()
    }

    /// True when a live Matrix worker is attached, running, and not in the 5 s session
    /// error retry backoff.
    pub(crate) fn worker_live(&self) -> bool {
        !self.is_demo()
            && self.matrix.is_some()
            && self.worker_state == WorkerState::Running
            && !self.session_restarting
    }

    /// Truthful message for modal/action refusals when no live worker can take a request:
    /// demo text in `--demo`, [`NOT_CONNECTED`] in live mode.
    pub(crate) fn offline_or_demo_reason(&self) -> &'static str {
        if self.is_demo() {
            rooms::NO_ACCOUNT
        } else {
            NOT_CONNECTED
        }
    }

    /// The same for a notice.
    pub(crate) fn offline_or_demo_notice(&self) -> &'static str {
        if self.is_demo() {
            rooms::NO_ACCOUNT
        } else {
            NOT_CONNECTED_NOTICE
        }
    }

    /// Says what became of the work that was under way: `said` of what came back, and which files
    /// were not saved, after `began` where nothing came back.
    pub(super) fn tell_rescue(&mut self, rescue: RestartRescue, said: Option<&str>, began: &str) {
        if said.is_some() || rescue.unsaved_files > 0 {
            self.show_toast(rescue.with_unsaved(said.unwrap_or(began)));
        }
    }

    pub(crate) fn worker_restarting(&self) -> bool {
        self.worker_state == WorkerState::Restarting || self.session_restarting
    }

    pub(crate) fn worker_stopped(&self) -> bool {
        self.worker_state == WorkerState::Stopped
    }

    pub(crate) fn worker_can_restart(&self) -> bool {
        self.worker_state == WorkerState::Stopped
            && self.matrix.is_none()
            && !self.platform.is_browser()
    }

    /// Called by the terminal shell when the background Matrix worker dies unexpectedly
    /// (`MatrixEvent::WorkerCrashed` or unexpected event-channel EOF). Drops the dead
    /// handle, clears every in-flight guard/spinner, preserves drafts/composer/rooms/active
    /// room, and surfaces either restarting or persistent fail-visible stopped state.
    pub fn on_worker_crashed(&mut self, auto_restarting: bool) {
        self.by_itself(Self::hear_all_late_drafts);
        self.matrix = None;
        self.session_restarting = false;
        if !auto_restarting {
            // Clear any earlier stale transient toast before rescuing in-flight work so
            // the persistent red `✕ connection stopped  [ Restart ]` pill shows right
            // away when nothing needed rescuing, while any file/message rescue notice
            // produced below still reaches the user.
            self.toast = None;
            self.toast_truncated = false;
            self.toast_room = None;
        }
        self.stash_sent_drafts_for_restart();
        let rescue = self.by_itself(Self::clear_in_flight_for_restart);
        self.worker_crashing = false;
        let unsure = self.take_crash_unsure();
        self.worker_restarted = true;
        self.worker_restart_requested = false;
        if auto_restarting {
            self.worker_state = WorkerState::Restarting;
            self.sync = Some(SyncStatus::Connecting);
            let msg = match (rescue.returned_files, rescue.restored_text) {
                (true, true) => {
                    "Connection stopped unexpectedly; restarting (attached files and unsent message kept)"
                }
                (true, false) => {
                    "Connection stopped unexpectedly; restarting (attached files returned)"
                }
                (false, true) => {
                    "Connection stopped unexpectedly; restarting (unsent message kept)"
                }
                (false, false) => "Connection stopped unexpectedly; restarting…",
            };
            let look =
                unsure.map(|look| format!("Connection stopped unexpectedly; restarting. {look}"));
            self.tell_rescue(rescue, look.as_deref().or(Some(msg)), "");
        } else {
            self.worker_state = WorkerState::Stopped;
            self.sync = Some(SyncStatus::Stopped);
            let look = unsure.map(|look| format!("Connection stopped. {look}"));
            let said = match (rescue.returned_files, rescue.restored_text) {
                _ if let Some(look) = &look => Some(look.as_str()),
                (true, true) => Some("Connection stopped; attached files and unsent message kept"),
                (true, false) => {
                    Some("Connection stopped; attached files were returned to the composer")
                }
                (false, true) => Some("Connection stopped; your unsent message was kept"),
                (false, false) => None,
            };
            self.tell_rescue(rescue, said, "Connection stopped");
        }
        self.dirty = true;
    }

    /// Transitions the live app directly to `Stopped` with an explicit manual-restart
    /// notice (used when the previous `Client` did not drop within the respawn fence).
    pub fn on_worker_stopped_with(&mut self, toast: &str) {
        self.matrix = None;
        self.session_restarting = false;
        self.stash_sent_drafts_for_restart();
        let rescue = self.by_itself(Self::clear_in_flight_for_restart);
        self.worker_crashing = false;
        let unsure = self.take_crash_unsure();
        self.worker_restarted = true;
        self.worker_restart_requested = false;
        self.worker_state = WorkerState::Stopped;
        self.sync = Some(SyncStatus::Stopped);
        let said = unsure.map_or_else(|| toast.to_owned(), |look| format!("{toast} {look}"));
        self.tell_rescue(rescue, Some(&said), "");
        self.dirty = true;
    }

    /// Attaches a newly spawned background Matrix worker after a crash or manual restart.
    /// Keeps `worker_state = WorkerState::Restarting` until `MatrixEvent::LoggedIn` arrives
    /// so commands are held/refused cleanly during worker startup and never duplicated.
    /// Does not disturb demo mode (`--demo` never calls this).
    pub fn attach_worker(&mut self, handle: MatrixHandle) {
        self.is_demo = false;
        self.matrix = Some(handle);
        self.session_restarting = false;
        self.worker_crashing = false;
        self.crash_unsure.clear();
        self.worker_state = WorkerState::Restarting;
        self.worker_restart_requested = false;
        self.sync = Some(SyncStatus::Connecting);
        self.dirty = true;
    }

    /// Requests an immediate manual worker restart (resets the shell's restart budget).
    pub(crate) fn request_worker_restart(&mut self) {
        if !self.worker_can_restart() {
            return;
        }
        self.worker_restart_requested = true;
        self.worker_state = WorkerState::Restarting;
        self.sync = Some(SyncStatus::Connecting);
        self.show_toast("Restarting connection…");
        self.dirty = true;
    }

    /// Returns `true` once when the user clicked `[ Restart ]` or ran `Restart connection`.
    pub fn take_worker_restart_request(&mut self) -> bool {
        std::mem::take(&mut self.worker_restart_requested)
    }

    /// Returns the newly logged-in account ID once while the worker is live so the
    /// terminal shell can load and flush `pending-drafts.json` only after `LoggedIn`.
    /// Leaves the request queued if the worker crashed or entered restart backoff before
    /// the load started.
    #[cfg(not(target_family = "wasm"))]
    pub fn take_pending_drafts_load_user(&mut self) -> Option<String> {
        if !self.worker_live() {
            return None;
        }
        let wanted = self.pending_drafts_load_user.as_deref()?;
        if !self.is_account(wanted) || self.offline_drafts.is_file_applied_for(wanted) {
            self.pending_drafts_load_user = None;
            return None;
        }
        self.pending_drafts_load_user.take()
    }

    /// Returns `true` once after explicit logout so the terminal shell removes
    /// `pending-drafts.json` and any set-aside or half-written siblings, and the browser's what
    /// a page left ([`Self::drafts_of_a_page_that_goes`]).
    pub fn take_pending_drafts_remove_request(&mut self) -> bool {
        std::mem::take(&mut self.pending_drafts_remove_requested)
    }

    /// Current live `search_history` toggle, used when respawning a crashed worker.
    pub fn search_history_enabled(&self) -> bool {
        self.search_history
    }

    /// Clears all in-flight worker request guards and modal busy flags while preserving
    /// user-visible UI state (`composer`, `drafts`, `rooms`, `active`, `threads`, open
    /// modals). Returns which unsent work (files and/or text) was rescued.
    pub(crate) fn clear_in_flight_for_restart(&mut self) -> RestartRescue {
        let unsaved_files = std::mem::take(&mut self.saving).len();
        self.sends_wait.clear();
        self.confirm_large = None;
        self.timeline.loading_older = false;
        self.timeline.loading_newer = false;
        self.timeline.want_newer = false;
        self.timeline.auto_fill_failed = false;
        self.timeline.empty_forward_batches = 0;
        self.timeline.generation = None;
        self.cancel_viewer_dig();
        // What failed before the restart is asked for afresh, from the first pause.
        self.timeline.older_failed = None;
        self.timeline.older_failures = 0;
        self.pending_jump = None;
        self.pending_date_jump = None;
        self.complete.clear_pending_member_fetch();
        let returned_files = self.return_handed_files_on_restart();
        let restored_edit = self.keep_edits_on_restart();
        let restored_text = self.give_sends_back_on_restart() || restored_edit;
        if self.big_uploads.fail_running_on_restart() {
            self.timeline_rev += 1;
        }
        self.forget_collections();
        self.gallery_walk_stopped();
        self.no_audio_comes();
        self.no_video_comes();
        self.no_speech_comes();
        self.devices.key_at_work = false;
        self.devices.recovery_request = None;
        self.devices.catch_request = None;
        self.devices.catch_again = false;
        self.devices.fetching = None;
        self.devices.leave_asked = None;
        self.devices.leaving_anyway = false;
        self.devices.retried.clear();
        self.verify.setting_up = false;
        self.verify.flow = None;
        self.verify.newest = 0;
        self.verify.dismissed = None;
        self.verify.unsigned = None;
        self.verify.deferred = false;
        if matches!(
            &self.modal,
            Some(Modal::Verify(popup)) if popup.kind == crate::verify::PopupKind::Flow
        ) {
            self.modal = None;
        }
        self.identities.pending.clear();
        self.identities.watch = None;
        self.keywords.watch = None;
        self.devices.watch = None;
        self.push.reset_session();
        self.grant_restarted();
        self.qr_login_restarted();
        self.queued.stop_waiting();

        let why = self.offline_or_demo_reason();
        if let Some(modal) = &mut self.modal {
            match modal {
                Modal::Recovery(form) => {
                    form.busy = false;
                }
                Modal::New(popup) => {
                    popup.stop_waiting();
                    popup.stop_looking(why);
                    popup.past_asked = None;
                    popup.stop_checking();
                }
                Modal::RoomInfo(popup) => {
                    popup.busy = None;
                    popup.pending = None;
                    popup.give_up_access();
                }
                Modal::UserInfo(popup) => {
                    popup.loading = false;
                    popup.busy = None;
                    popup.pending = None;
                }
                Modal::OwnProfile(popup) => {
                    popup.busy = None;
                    popup.pending = None;
                }
                Modal::Sessions(popup) => match &mut popup.stage {
                    // (Adding a device: `grant_restarted`, above.)
                    crate::devices::SessionStage::List | crate::devices::SessionStage::Grant(_) => {
                    }
                    crate::devices::SessionStage::Rename(rename) => {
                        rename.request = None;
                    }
                    crate::devices::SessionStage::SignOut(sign_out) => {
                        sign_out.request = None;
                    }
                },
                Modal::Keys(popup) => match &mut popup.stage {
                    crate::devices::KeysStage::Status => {}
                    crate::devices::KeysStage::Export(form) => {
                        form.request = None;
                    }
                    crate::devices::KeysStage::Import(form) => {
                        form.request = None;
                    }
                    crate::devices::KeysStage::SetUp(form) => {
                        form.request = None;
                    }
                    crate::devices::KeysStage::Key(shown) => {
                        if let Some(save) = &mut shown.save {
                            save.request = None;
                        }
                    }
                    crate::devices::KeysStage::Catch(form) => {
                        form.request = None;
                    }
                },
                Modal::Keywords(popup) => {
                    popup.pending = None;
                }
                Modal::Pinned(popup) => {
                    popup.loading = false;
                }
                Modal::Details(popup) => popup.stop_waiting(),
                Modal::Threads(popup) => popup.stop_waiting(),
                // (The next tick asks for what is in view.)
                Modal::Saved(popup) => popup.asked.clear(),
                Modal::GlobalSearch(search) => search.stop_waiting(),
                Modal::Stickers(popup) => {
                    popup.loading = false;
                }
                Modal::Collect(crate::app::collect::Popup::Archive(popup)) => {
                    if matches!(
                        popup.stage,
                        crate::app::collect::ArchiveStage::Running { .. }
                    ) {
                        popup.stage = crate::app::collect::ArchiveStage::Failed(
                            "The connection restarted before the archive finished.".to_owned(),
                        );
                    }
                }
                Modal::Collect(crate::app::collect::Popup::CatchUp(popup)) => {
                    if matches!(
                        popup.stage,
                        crate::app::collect::CatchUpStage::Collecting { .. }
                    ) {
                        popup.stage = crate::app::collect::CatchUpStage::failed(
                            "The connection restarted before messages finished loading.",
                        );
                    }
                }
                Modal::Login(form) => {
                    // (How a login by a code ended stays until it was seen.)
                    if form.code.is_none() {
                        form.busy = None;
                    }
                    form.browser_url = None;
                }
                Modal::Search(bar) => {
                    if bar.digging > 0 {
                        bar.digging = 0;
                        bar.note = Some("connection restarted · Enter tries again");
                    }
                }
                Modal::Emoji(_)
                | Modal::QuickReact(_)
                | Modal::Settings(_)
                | Modal::Verify(_)
                | Modal::Palette(_)
                | Modal::Menu(_)
                | Modal::Keybinds(_)
                | Modal::IgnoredUsers(_)
                | Modal::Report(_)
                | Modal::ReasonConfirm(_)
                | Modal::PollForm(_)
                | Modal::PollVote(_)
                | Modal::Identities(_)
                | Modal::Doctor(_)
                | Modal::CrashNote(_)
                | Modal::Gallery(_)
                | Modal::Toast(_) => {}
            }
        }
        RestartRescue {
            returned_files,
            restored_text,
            unsaved_files,
        }
    }

    /// Re-opens the active room/thread with a fresh generation, flushes any unsent draft,
    /// and asks again what the open window waits for, after a session or worker restart.
    pub(super) fn resume_after_restart(&mut self) {
        self.watch_edits_again();
        self.ask_emotes_again();
        if !self.chat_closed && self.room().is_some_and(|room| !room.is_pending()) {
            if let Some(root) = self.threads.open_root().map(str::to_owned) {
                self.generation = self.allocate_gen();
                if let Some(room_id) = self.room_id() {
                    self.send_matrix(MatrixCmd::OpenThread {
                        room_id,
                        root,
                        generation: self.generation,
                    });
                }
                self.follow_room_emotes();
            } else {
                self.request_timeline();
            }
            self.request_members_for_open_room();
        }
        if std::mem::take(&mut self.devices.pending_dismiss_hint) {
            self.send_matrix(MatrixCmd::Devices(
                crate::matrix::DevicesCmd::DismissRecoveryHint,
            ));
        }
        self.save_draft();
        self.flush_offline_drafts();
        let user_info_args = match &self.modal {
            Some(Modal::UserInfo(popup)) => Some((popup.user_id.clone(), popup.room_id.clone())),
            _ => None,
        };
        let pinned_room = match &self.modal {
            Some(Modal::Pinned(popup)) => Some(popup.room_id.clone()),
            _ => None,
        };
        match &self.modal {
            Some(Modal::Sessions(_) | Modal::Keys(_)) => {
                self.devices_watch_begin();
            }
            Some(Modal::RoomInfo(popup)) => {
                let room_id = popup.room_id.clone();
                self.manage(crate::matrix::ManageCmd::Info { room_id });
                self.ask_access();
            }
            Some(Modal::Keywords(_)) => {
                self.reissue_keywords_watch();
            }
            Some(Modal::New(_)) => {
                self.ask_preview_again();
                self.search_again();
                self.ask_past_messages();
                self.check_person();
            }
            Some(Modal::Doctor(_)) => self.measure_again(),
            Some(Modal::GlobalSearch(_)) => self.search_messages_again(),
            Some(Modal::Threads(_)) => self.threads_again(),
            _ => {}
        }
        if let Some((user_id, room_id)) = user_info_args {
            let req = self.next_user_info_request();
            if let Some(Modal::UserInfo(popup)) = &mut self.modal {
                popup.request = req;
                popup.loading = true;
            }
            self.send_matrix(MatrixCmd::FetchUserProfile {
                request: req,
                user_id,
                room_id,
            });
        }
        if let Some(room_id) = pinned_room {
            if let Some(Modal::Pinned(popup)) = &mut self.modal {
                // What is listed stays in sight until the answer is here: the keys act on it.
                popup.loading = popup.items.is_empty();
            }
            self.send_matrix(MatrixCmd::FetchPinned { room_id });
        }
        self.identity_watch();
    }
}

#[cfg(test)]
mod every_request;
#[cfg(test)]
mod on_its_way;
#[cfg(test)]
mod open_window;
#[cfg(test)]
mod refusals;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod ways;
#[cfg(test)]
mod while_down;
