//! What the Matrix worker tells the app: each `MatrixEvent` changes the state here, or is handed to
//! the file of its subject. Answers to a question asked for another room or window, or in a
//! session that has ended, are dropped. The events are declared in
//! `matrix/protocol/events.rs`; keys and clicks are in `input.rs` and `mouse.rs`.

use super::{App, drafts, typed};
use crate::action::Action;
use crate::app::os_request::OsRequest;
use crate::app::status::SESSION_UNSAVED_LONG;
use crate::app::timeline::MAX_EMPTY_FORWARD;
use crate::app::worker_restart::WorkerState;
use crate::lineedit::LineEdit;
use crate::matrix::{MatrixCmd, MatrixEvent, Recovered, RecoveryStatus, SyncStatus};
use crate::modal::{LoginForm, Modal};
use crate::time::Instant;

impl App {
    pub fn on_matrix(&mut self, event: MatrixEvent) {
        let clicked = matches!(event, MatrixEvent::NoticeClicked { .. });
        self.by_itself(|app| {
            app.on_matrix_event(event);
            // A room the answer opened (a join, an upgrade, a link) may have been opened
            // from a replaced room kept in the list only while it was open.
            app.hide_left_replaced();
        });
        if clicked {
            self.done_by_user(typed::Input::Click);
        }
    }

    /// What is heard between the end of a session and the next [`MatrixEvent::LoggedIn`].
    /// The rest is of the session that has ended, whose last words come late: none of it is
    /// kept for the next account or shown over the login form.
    pub(super) fn heard_while_logged_out(event: &MatrixEvent) -> bool {
        matches!(
            event,
            // The login screen, and the login that comes.
            MatrixEvent::NeedLogin { .. }
                | MatrixEvent::NeedReauth { .. }
                | MatrixEvent::Blocked { .. }
                | MatrixEvent::BrowserLoginUrl(_)
                | MatrixEvent::BrowserLoginBack { .. }
                | MatrixEvent::LoginQr { .. }
                | MatrixEvent::LoginFailed(_)
                | MatrixEvent::LoginTooLateToStop
                | MatrixEvent::NewLogin
                | MatrixEvent::LoggedIn { .. }
                // The new session's tokens can be refreshed before it says `LoggedIn`.
                | MatrixEvent::SessionSaved(_)
                // The logout is done; what one from the form for a login again deletes.
                | MatrixEvent::LoggedOut
                | MatrixEvent::EarlierStores(_)
                // What the store of the login that comes has.
                | MatrixEvent::DraftsCameBack { .. }
                | MatrixEvent::Queued { request: None, .. }
                // The worker's own state. (`Error`: a login went well, and its session does
                // not start.)
                | MatrixEvent::SessionRestarting
                | MatrixEvent::Error(_)
                | MatrixEvent::WorkerCrashing
                | MatrixEvent::WorkerCrashed
                | MatrixEvent::WorkerNeedsRestart
                // The file of drafts need not hold this one any more, nor the app that one.
                | MatrixEvent::DraftSaved { .. }
                | MatrixEvent::DraftsKept { .. }
                // An archive that was written is a room in plain text: the user is told
                // where it is, whatever became of the session (`on_archived`).
                | MatrixEvent::Collect(crate::matrix::CollectEvent::Archived { .. })
        )
    }

    /// Whether `event` says only that nobody has looked. A worker that begins its session anew
    /// refuses what it was asked before the app knew of that, and some of these refusals look like
    /// an answer: nothing found, nothing measured, an error. The open window waits no longer by then
    /// (`clear_in_flight_for_restart`): it asks again once there is a session, or says already that
    /// the answer does not come. Every other refusal has somebody who has to hear it: they are
    /// named in `app/worker_restart/refusals.rs`.
    pub(super) fn is_refusal(&self, event: &MatrixEvent) -> bool {
        self.worker_restarting()
            && matches!(
                event,
                MatrixEvent::SearchResults { .. }
                    | MatrixEvent::UserSearchResults { .. }
                    | MatrixEvent::DirectoryError { .. }
                    | MatrixEvent::UserProfile { .. }
                    | MatrixEvent::PinnedList { .. }
                    | MatrixEvent::ThreadsFailed { .. }
                    | MatrixEvent::Source { .. }
                    | MatrixEvent::EditHistory { .. }
                    | MatrixEvent::DoctorStoreSizes { .. }
                    | MatrixEvent::DoctorMediaMetrics { .. }
            )
    }

    fn on_matrix_event(&mut self, event: MatrixEvent) {
        let of_the_session_before = self.logged_out && !Self::heard_while_logged_out(&event);
        if of_the_session_before || self.is_refusal(&event) {
            return;
        }
        self.dirty = true;
        if crate::shell::held_events::HeldEvents::is_session_boundary(&event) {
            self.hear_all_late_drafts();
        }
        match event {
            MatrixEvent::NeedLogin { reason } => {
                self.composer.set_selection(None);
                let untold = self.qr_login_to_tell();
                let last = self.stash_for_session_reset(false);
                self.count_what_ends();
                self.tell_last_drafts(last);
                self.offline_drafts.a_new_store_comes();
                self.reset_session();
                self.remove_notes_file();
                // The session ended for good: a login again is a new device, and may be
                // another account's.
                self.forget_push();
                self.reopen_room = None;
                let mut form = LoginForm::new(reason)
                    .browser_login(self.browser_login)
                    .code_login(Action::LoginQr.available_on(self.platform));
                if let Some(untold) = untold {
                    form.show_code(*untold);
                }
                self.open_modal(Modal::Login(form));
            }
            MatrixEvent::Blocked { hold, reason } => {
                // Not the session's end: what it keeps here (the notes on disk, push)
                // stays for when it opens again.
                self.composer.set_selection(None);
                let untold = self.qr_login_to_tell();
                self.stash_for_session_reset(true);
                self.count_what_ends();
                self.reset_session();
                let mut form = LoginForm::blocked(hold, reason)
                    .browser_login(self.browser_login)
                    .code_login(Action::LoginQr.available_on(self.platform));
                if let Some(untold) = untold {
                    form.show_code(*untold);
                }
                self.open_modal(Modal::Login(form));
            }
            MatrixEvent::NeedReauth { target, reason } => {
                // Soft logout: keep notes.json on disk until reauth, as with saved.json.
                self.composer.set_selection(None);
                // The same login goes on after it (the form keeps the account): a
                // recovery key on screen is shown again then, as it cannot be later.
                let shown_key = self.take_shown_recovery_key();
                let room_open = self.open_room_id().is_some();
                let last = self.stash_for_session_reset(true);
                self.count_what_ends();
                self.tell_last_drafts(last);
                self.reset_session();
                self.first_room.login_again_asked(room_open);
                self.devices.pending_key = shown_key;
                self.note_whose_login_ended(&target.user_id);
                self.count_saved_at_login(&target.user_id);
                let form = LoginForm::reauth(target, reason).browser_login(self.browser_login);
                self.open_modal(Modal::Login(form));
            }
            MatrixEvent::LoggedOut => {
                self.composer.set_selection(None);
                self.caught_up = false;
                self.forget_what_ended();
                self.forget_what_the_account_kept();
                // The SDK holds the stores open until the page goes: the next start
                // deletes them.
                if self.platform.is_browser() {
                    self.os_requests.push(OsRequest::Reload);
                }
            }
            MatrixEvent::LoginFailed(error) => {
                if let Some(Modal::Login(form)) = &mut self.modal {
                    form.leave_code();
                    form.browser_url = None;
                    form.set_attempt_error(error);
                }
            }
            MatrixEvent::LoginTooLateToStop => {
                if let Some(Modal::Login(form)) = &mut self.modal {
                    // A login by a code asked for in the moment since Esc was not taken;
                    // should it have been after all, nobody would see its code.
                    let by_code = form.code.is_some();
                    form.stopped_too_late();
                    if by_code {
                        self.send_matrix(MatrixCmd::CancelLogin);
                    }
                }
            }
            MatrixEvent::EarlierStores(count) => self.earlier_stores = count,
            MatrixEvent::DraftsCameBack { places, note } => self.on_drafts_came_back(places, note),
            MatrixEvent::DraftsKept {
                user_id,
                places,
                noted,
            } => {
                if noted {
                    self.ended.take(&user_id);
                }
                self.on_drafts_kept(&user_id, places);
            }
            MatrixEvent::Queued {
                request,
                queued,
                drafts,
            } => self.on_queued(request, queued, drafts),
            MatrixEvent::SessionSaved(saved) => {
                if !saved && !self.session_unsaved {
                    self.show_toast(SESSION_UNSAVED_LONG);
                }
                self.session_unsaved = !saved;
            }
            // In the browser the page goes there itself, and comes back with the
            // answer: its address is not shown (it holds the login's state). Only while
            // the login is under way: one given up (Esc) does not leave the page.
            MatrixEvent::BrowserLoginUrl(url) if self.platform.is_browser() => {
                if let Some(Modal::Login(form)) = &self.modal
                    && form.busy.is_some()
                {
                    self.os_requests.push(OsRequest::Navigate(url));
                }
            }
            MatrixEvent::BrowserLoginBack { homeserver, again } => {
                if let Some(Modal::Login(form)) = &mut self.modal {
                    if let Some(homeserver) = homeserver
                        && !form.is_reauth()
                    {
                        form.homeserver = LineEdit::from(homeserver);
                    }
                    // The login starts again by itself (`invalid_client`): under way, as
                    // if the user had asked; Esc gives it up.
                    if again && form.busy.is_none() {
                        form.busy = Some("Going to the login page…".to_owned());
                    }
                }
            }
            MatrixEvent::LoginQr { request, step } => self.on_qr_login(request, step),
            MatrixEvent::BrowserLoginUrl(url) => {
                self.open_externally(url.clone());
                if let Some(Modal::Login(form)) = &mut self.modal {
                    form.browser_url = Some(url);
                }
            }
            MatrixEvent::WorkerCrashed => self.on_worker_crashed(false),
            MatrixEvent::WorkerCrashing => self.worker_crashing = true,
            MatrixEvent::WorkerNeedsRestart => self.on_worker_stopped_with(
                "Previous connection did not finish shutting down; please restart matrix-rat.",
            ),
            MatrixEvent::SessionRestarting => {
                self.session_restarting = true;
                self.stash_sent_drafts_for_restart();
                let rescue = self.clear_in_flight_for_restart();
                self.sync = Some(SyncStatus::Connecting);
                match (rescue.returned_files, rescue.restored_text) {
                    (true, true) => {
                        self.show_toast(
                            "Connection restarting; attached files and unsent message were kept",
                        );
                    }
                    (true, false) => {
                        self.show_toast(
                            "Connection restarting; attached files were returned to the composer",
                        );
                    }
                    (false, true) => {
                        self.show_toast("Connection restarting; your unsent message was kept");
                    }
                    (false, false) => {}
                }
                self.dirty = true;
            }
            MatrixEvent::NewLogin => self.first_room.logged_in(),
            MatrixEvent::LoggedIn { user_id } => {
                let first_login = self.user_id.is_none();
                let restarted = !first_login || self.worker_restarted || self.session_restarting;
                // Only clear in-flight work here if neither `on_worker_crashed` nor
                // `SessionRestarting` already ran it (prevents duplicating handed files
                // or falsely failing running work).
                let already_cleared = self.worker_restarted || self.session_restarting;
                self.worker_restarted = false;
                self.session_restarting = false;
                self.worker_state = WorkerState::Running;
                if restarted && !already_cleared {
                    self.stash_sent_drafts_for_restart();
                    let rescue = self.clear_in_flight_for_restart();
                    match (rescue.returned_files, rescue.restored_text) {
                        (true, true) => {
                            self.show_toast(
                                "Connection restarted; attached files and unsent message were kept",
                            );
                        }
                        (true, false) => {
                            self.show_toast(
                                "Connection restarted; attached files were returned to the composer",
                            );
                        }
                        (false, true) => {
                            self.show_toast(
                                "Connection restarted; your unsent message was returned to the composer",
                            );
                        }
                        (false, false) => {}
                    }
                }
                if self.login_too_late_to_stop() {
                    self.show_toast("It was too late to stop: this device is logged in");
                }
                if matches!(self.modal, Some(Modal::Login(_))) {
                    self.modal = None;
                }
                if first_login {
                    if self.bookmarks.stored {
                        self.load_saved(&user_id);
                        self.recent_emoji =
                            crate::emoji::RecentEmoji::load(self.storage.as_ref(), &user_id);
                    } else {
                        self.recent_emoji = crate::emoji::RecentEmoji::for_owner(&user_id);
                    }
                    self.load_notes(&user_id);
                }
                self.explicit_logout = false;
                let file_read_for = self.offline_drafts.file_read_for.take();
                // (Only where the worker had gone before its last news were heard, at a quit.)
                if file_read_for.as_ref() != Some(&user_id)
                    && !self.is_demo()
                    && !self.offline_drafts.is_file_applied_for(&user_id)
                {
                    self.offline_drafts.file_due_for(&user_id);
                }
                self.user_id = Some(user_id);
                self.send_matrix(MatrixCmd::Previews(self.room_previews));
                self.logged_out = false;
                self.caught_up = false;
                self.session_started = Some(Instant::now());
                self.unread.session_begins();
                self.discover_push();
                self.offline_drafts.no_answers_come();
                self.offline_drafts.all_came_back();
                // (Before the rooms and the drafts of the store, which may come right after.)
                if !self.take_in_what_was_read() {
                    self.flush_offline_drafts();
                }
                self.reopen_begun_chat();
                if restarted {
                    self.resume_after_restart();
                }
                self.maybe_open_startup_target();
            }
            MatrixEvent::CaughtUp => {
                self.caught_up = true;
                self.ended.caught_up();
                self.unread.caught_up();
                self.follow_first_room();
            }
            MatrixEvent::SyncTrouble(trouble) => self.sync_trouble = Some(trouble),
            MatrixEvent::Sync(status) => {
                self.sync = Some(status);
                if self.sync == Some(SyncStatus::Synced) {
                    // The connection is back: older history that could not be loaded is
                    // asked for again: at once if its place is on screen (also in a full
                    // view, where only scrolling up asks otherwise), else once it is.
                    if self.timeline.older_failed.take().is_some() {
                        self.timeline.auto_fill_failed = false;
                        self.timeline.older_armed |= self.timeline.at_top;
                        self.dirty = true;
                    }
                    // So is a short slice's newer end, which stopped filling at a failure.
                    if std::mem::take(&mut self.timeline.empty_forward_batches) > 0 {
                        self.dirty = true;
                    }
                    self.maybe_open_startup_target();
                }
            }
            MatrixEvent::Rooms(rooms) => {
                self.rooms_received = true;
                self.apply_rooms(rooms);
                self.apply_pending_restored_drafts();
                self.saved_rooms_arrived();
                // A room that was just joined or created is opened when it is listed.
                self.open_pending_room();
                self.search_check_room();
                self.maybe_open_startup_target();
                self.follow_first_room();
                self.tell_interrupted_uploads();
                self.tell_waited();
            }
            MatrixEvent::Recovery(status) => {
                // The latest word counts: a device that got its keys meanwhile (by a
                // verification) is not asked for the key any more. Asked once a session.
                // A popup for it that is open already (by hand) is the one asked.
                self.recovery_due = status == RecoveryStatus::NeedsKey
                    && !self.recovery_prompted
                    && !matches!(self.modal, Some(Modal::Recovery(_)));
                self.recovery_prompt_tick();
            }
            MatrixEvent::RecoverResult(Ok(recovered)) => {
                self.devices.key_at_work = false;
                if matches!(self.modal, Some(Modal::Recovery(_))) {
                    self.modal = None;
                }
                // Asked and answered: not asked for again this session, also when the
                // window was opened by hand before any prompt.
                self.recovery_prompted = true;
                self.recovery_due = false;
                self.show_toast(match recovered {
                    Recovered::All => "Encrypted history unlocked",
                    Recovered::NotTheMainKey => {
                        "Unlocked, but verify this device too, with one that is verified: your \
                         recovery key does not hold your account's main key."
                    }
                });
                self.maybe_open_startup_target();
            }
            MatrixEvent::RecoverResult(Err(error)) => {
                self.devices.key_at_work = false;
                match &mut self.modal {
                    Some(Modal::Recovery(form)) => {
                        form.busy = false;
                        form.error = Some(error);
                    }
                    _ => self.show_toast(format!("Recovery failed: {error}")),
                }
            }
            MatrixEvent::Timeline {
                room_id,
                generation,
                messages,
                reached_start,
                detached,
            } => {
                if self.pending_jump.as_ref().is_some_and(|pending| {
                    pending.generation == generation && pending.room_id == room_id
                }) {
                    self.on_jump_arrived(generation, room_id, messages, reached_start, detached);
                } else if generation == self.generation
                    && self.room_id().as_deref() == Some(&room_id)
                {
                    let messages = self.place_unread_line(messages, detached.is_some());
                    let messages = self.thread_snapshot(messages, reached_start);
                    let messages = self.with_big_uploads(messages, detached.is_some());
                    let same_timeline = self.timeline.generation == Some(generation);
                    self.apply_timeline(messages, same_timeline);
                    self.timeline.generation = Some(generation);
                    self.forget_notes_of_deleted();
                    self.sync_pinned_flags(&room_id);
                    self.sync_saved_flags(&room_id);
                    self.search_sync();
                    // Only adds: a timeline short of the start says nothing of what was
                    // loaded before. Forgetting it takes a `TimelineReset`.
                    self.timeline.reached_start |= reached_start;
                    match detached {
                        Some(info) => {
                            self.timeline.detached = true;
                            self.timeline.reached_end |= info.reached_end;
                        }
                        None => {
                            self.timeline.detached = false;
                            self.timeline.detached_new = 0;
                            self.timeline.reached_end = false;
                            self.timeline.loading_newer = false;
                            self.timeline.want_newer = false;
                        }
                    }
                    self.follow_lead();
                }
            }
            MatrixEvent::TimelineReset {
                room_id,
                generation,
            } => {
                // The timeline that follows says afresh whether the start is loaded, and,
                // for a slice around an event, whether the end is (a live view's end is
                // never asked for, and stays unreached). Any pagination request the worker
                // was running for this view may have been aborted across a reset or
                // restore, so the app can ask again.
                if generation == self.generation && self.room_id().as_deref() == Some(&room_id) {
                    self.timeline.generation = None;
                    self.timeline.reached_start = false;
                    self.timeline.empty_batches = 0;
                    self.timeline.auto_fill_failed = false;
                    self.timeline.loading_older = false;
                    self.timeline.older_failed = None;
                    self.timeline.older_failures = 0;
                    self.timeline.reached_end = false;
                    self.timeline.empty_forward_batches = 0;
                    self.timeline.loading_newer = false;
                    self.reset_thread_start_confirmed();
                    self.cancel_viewer_dig_on_reset();
                    self.cancel_search_dig_on_reset();
                }
            }
            MatrixEvent::DetachedNew { generation, count } => {
                if generation == self.generation && self.timeline.detached {
                    self.timeline.detached_new = count;
                }
            }
            MatrixEvent::JumpFailed { generation, reason } => {
                self.on_jump_failed(generation, reason);
            }
            MatrixEvent::Paginated {
                generation,
                reached_start,
            } => {
                if generation == self.generation {
                    // Did this request bring anything to show?
                    // (The messages on screen: a thread's while one is open.)
                    let shown = self.messages().len();
                    let view = &mut self.timeline;
                    view.loading_older = false;
                    view.older_failed = None;
                    view.older_failures = 0;
                    view.reached_start |= reached_start;
                    let grew = shown > view.count_at_request;
                    view.empty_batches = if grew {
                        0
                    } else {
                        view.empty_batches.saturating_add(1)
                    };
                    if grew || view.reached_start {
                        view.auto_fill_failed = false;
                    }
                    self.search_after_load();
                    self.viewer_after_load();
                }
            }
            MatrixEvent::PaginateFailed {
                generation,
                newer: true,
            } => {
                // Not the end of the slice: scrolling down asks again. Filling the view by
                // itself stops at once (asking a failing server again and again brings
                // nothing) until the sync is back. Only a request in flight counts (a
                // late refusal of a restart does not).
                if generation == self.generation {
                    let view = &mut self.timeline;
                    if std::mem::take(&mut view.loading_newer) {
                        view.empty_forward_batches = MAX_EMPTY_FORWARD;
                    }
                    self.dirty = true;
                }
            }
            MatrixEvent::PaginateFailed {
                generation,
                newer: false,
            } => {
                if generation == self.generation {
                    let view = &mut self.timeline;
                    let was_loading = view.loading_older;
                    view.loading_older = false;
                    // Only a load that was actually in flight counts: a late refusal
                    // emitted during `SessionRestarting` backoff must neither stop
                    // auto-fill for the reconnected session nor say its history failed.
                    // A failure is not the start: the view says so, and asks again once
                    // the sync is back, the user scrolls up, or its pause is over.
                    if was_loading {
                        view.older_armed = false;
                        view.auto_fill_failed = true;
                        view.older_failed = Some(crate::time::Instant::now());
                        view.older_failures = view.older_failures.saturating_add(1);
                    }
                    self.search_after_load_failed();
                    self.viewer_after_load_failed();
                    self.dirty = true;
                }
            }
            MatrixEvent::PaginatedForwards {
                generation,
                reached_end,
            } => {
                if generation == self.generation {
                    let shown = self.messages().len();
                    let view = &mut self.timeline;
                    view.loading_newer = false;
                    view.reached_end |= reached_end;
                    let grew = shown > view.forward_count_at_request;
                    view.empty_forward_batches = if grew {
                        0
                    } else {
                        view.empty_forward_batches.saturating_add(1)
                    };
                }
            }
            MatrixEvent::Typing { generation, names } => {
                if generation == self.generation
                    && let Some(room) = self.open_index().and_then(|open| self.rooms.get_mut(open))
                {
                    room.typing = (!names.is_empty()).then(|| names.join(", "));
                }
            }
            MatrixEvent::ActionFailed(error) => {
                self.show_toast(error);
            }
            MatrixEvent::Error(error) => {
                self.sync = Some(SyncStatus::Error(error.clone()));
                self.show_toast(error);
            }
            MatrixEvent::Image { key, full, result } => {
                self.images.on_loaded(&key, full, result);
            }
            MatrixEvent::ImageBytes {
                key,
                full,
                bytes,
                mime,
                original,
                target,
                moves,
                from_full,
            } => {
                self.images
                    .on_image_bytes(&key, full, bytes, mime, original, target, moves, from_full);
            }
            MatrixEvent::BrowserAnim { key, result } => {
                self.images.on_browser_anim(&key, result);
                self.dirty = true;
            }
            MatrixEvent::Avatar { url, result } => self.images.on_avatar(&url, result),
            MatrixEvent::AvatarBytes {
                url,
                bytes,
                mime,
                original,
            } => {
                self.images.on_avatar_bytes(&url, bytes, mime, original);
            }
            MatrixEvent::EmotePicture { url, result } => self.images.on_emote(&url, result),
            MatrixEvent::Animation {
                key,
                viewer,
                job,
                result,
            } => self.on_animation(&key, viewer, job, result),
            MatrixEvent::EmoteBytes {
                url,
                bytes,
                mime,
                original,
            } => {
                self.images.on_emote_bytes(&url, bytes, mime, original);
            }
            MatrixEvent::LinkPreview { url, result } => self.on_link_preview(&url, result),
            MatrixEvent::Spaces(spaces) => self.apply_spaces(spaces),
            MatrixEvent::Notice(notice) => self.on_detailed_notice(notice),
            MatrixEvent::LateNotice(notice) => self.on_late_notice(notice),
            MatrixEvent::SuppressedNotice { room_id } => {
                self.detailed_notices
                    .insert(room_id.clone(), Instant::now());
                self.count_notices
                    .retain(|(_, waiting)| waiting.room_id != room_id);
            }
            MatrixEvent::NoticeClicked { room_id, event } => {
                self.on_notice_click(&room_id, event);
            }
            MatrixEvent::FileSaved { key, open, result } => self.on_file_saved(key, open, result),
            MatrixEvent::AudioFetched { id, result } => self.on_audio_fetched(id, result),
            MatrixEvent::VideoFetched { id, result } => self.on_video_fetched(id, result),
            MatrixEvent::SpeechFetched { id, result } => self.on_speech_fetched(id, result),
            MatrixEvent::Security(security) => self.on_security(security),
            MatrixEvent::Verification(update) => self.on_verification(update),
            MatrixEvent::CrossSigningSetUp(result) => self.on_cross_signing_set_up(result),
            MatrixEvent::UploadLimit(bytes) => self.attach.limit = Some(bytes),
            MatrixEvent::FilesNotSent { send, reason } => self.on_files_not_sent(send, &reason),
            MatrixEvent::FileOfSend { send, at, result } => {
                self.on_file_of_send(send, at, result);
            }
            MatrixEvent::FileTakenOut { send, at, taken } => {
                self.on_file_taken_out(send, at, taken);
            }
            MatrixEvent::FilesSent(send) => self.on_files_sent(send),
            MatrixEvent::FilesPartlySent { send, from, reason } => {
                self.send_is_cut(send, from, |app| {
                    app.on_files_partly_sent(send, from, &reason);
                });
            }
            // (They all come back into the message box.)
            MatrixEvent::FilesUnsure { send, from: 0 } => self.on_files_unsure(send, 0),
            MatrixEvent::FilesUnsure { send, from } => {
                self.send_is_cut(send, from, |app| app.on_files_unsure(send, from));
            }
            MatrixEvent::TextQueued(send) => self.draft_queued(drafts::Hand::Text(send)),
            // While the worker crashes, the crash's rescue gives it back with the others.
            MatrixEvent::TextNotSent { .. } if self.worker_crashing => {}
            MatrixEvent::TextNotSent { send, reason } => {
                self.draft_not_sent(drafts::Hand::Text(send), &reason);
            }
            MatrixEvent::TextUnsure(send) => self.on_text_unsure(send),
            MatrixEvent::EditQueued(send) => self.on_edit_queued(send),
            MatrixEvent::EditNoted(edit) => self.on_edit_noted(edit),
            MatrixEvent::EditNotSent { send, reason } => self.on_edit_not_sent(send, &reason),
            MatrixEvent::EditUnsure(send) => self.on_edit_unsure(send),
            MatrixEvent::NotDeleted(item) => self.on_not_deleted(&item),
            MatrixEvent::MessageWent { number, event_id } => {
                self.on_message_went(number, event_id);
            }
            MatrixEvent::MessagesFound(found) => self.on_messages_found(found),
            // Whoever logged out was asked before, and the login form is there by now.
            MatrixEvent::NotSent(_) if self.logged_out => {}
            // The toast of the crash follows at once.
            MatrixEvent::NotSent(said) if self.worker_crashing => self.tell_until_read(&said),
            MatrixEvent::NotSent(said) => self.show_toast(said),
            MatrixEvent::AloneUnsure(what) => self.on_alone_unsure(what),
            MatrixEvent::SendsWait { room_id, waiting } => self.on_sends_wait(room_id, waiting),
            MatrixEvent::QueueWaits { room_id, held_up } => self.on_queue_waits(room_id, held_up),
            MatrixEvent::BigUpload(update) => self.on_big_upload(update),
            MatrixEvent::BigUploadsInterrupted { uploads, more } => {
                self.on_big_uploads_interrupted(uploads, more);
            }
            MatrixEvent::Waited(waited) => self.on_waited(waited),
            MatrixEvent::NothingWaited => self.tell_what_ended(),
            MatrixEvent::RoomMembers {
                room_id,
                members,
                can_mention_room,
            } => self.on_room_members(room_id, members, can_mention_room),
            MatrixEvent::Draft {
                room_id,
                thread,
                text,
            } => self.draft_told((room_id, thread), text),
            MatrixEvent::DraftSaved {
                room_id,
                thread,
                save,
            } => self.on_draft_saved(room_id, thread, save),
            MatrixEvent::DraftNotSaved {
                room_id,
                thread,
                save,
            } => self.on_draft_not_saved(room_id, thread, save),
            MatrixEvent::Manage(event) => self.on_manage(event),
            MatrixEvent::SearchResults {
                generation,
                hits,
                done,
                note,
            } => self.on_search_results(generation, hits, done, note),
            MatrixEvent::SearchHistory(run) => self.history_run = run,
            MatrixEvent::IgnoredUsers(users) => self.on_ignored_users_list(users),
            MatrixEvent::EmotePacks { room_id, catalog } => self.on_emote_packs(room_id, catalog),
            MatrixEvent::ImagePackGlobalResult {
                room_id,
                state_key,
                enabled,
                result,
            } => self.on_image_pack_global_result(&room_id, &state_key, enabled, result),
            MatrixEvent::Threads(page) => self.on_threads(page),
            MatrixEvent::ThreadsFailed {
                room_id,
                generation,
                why,
            } => self.on_threads_failed(&room_id, generation, &why),
            MatrixEvent::IgnoreResult {
                request,
                user_id,
                ignored,
                result,
            } => self.on_ignore_result(request, user_id, ignored, result),
            MatrixEvent::ReportResult(result) => self.on_report_result(result),
            MatrixEvent::UserSearchResults {
                generation,
                results,
                more,
            } => self.on_user_search_results(generation, results, more),
            MatrixEvent::DirectoryResults(page) => self.on_directory_results(page),
            MatrixEvent::DirectoryError {
                generation,
                message,
            } => self.on_directory_error(generation, message),
            MatrixEvent::Source { request, result } => self.on_event_source(request, result),
            MatrixEvent::EditHistory { request, result } => self.on_edit_history(request, result),
            MatrixEvent::RoomPower { room_id, power } => {
                let known = power.levels_known;
                if let Some(room) = self.rooms.iter_mut().find(|r| r.id == room_id) {
                    room.power = power;
                }
                if known {
                    self.on_permissions_arrived(&room_id);
                }
            }
            MatrixEvent::RoomBridges { room_id, networks } => {
                // A bridged room is not upgraded from its info.
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.room_id == room_id
                {
                    info.set_bridged(!networks.is_empty());
                }
                if let Some(room) = self.rooms.iter_mut().find(|r| r.id == room_id)
                    && room.bridges != networks
                {
                    room.bridges = networks;
                    self.dirty = true;
                }
            }
            MatrixEvent::PinnedEvents { room_id, ids } => self.on_pinned_events(room_id, ids),
            MatrixEvent::PinnedList {
                room_id,
                items,
                error,
            } => self.on_pinned_list(room_id, items, error),
            MatrixEvent::ForwardResult {
                to_room_id,
                to_room_name,
                result,
            } => {
                self.on_forward_result(to_room_id, to_room_name, result);
            }
            MatrixEvent::TryEnded { attempt, open } => self.direct_retries.ended(attempt, open),
            MatrixEvent::Devices(event) => self.on_devices_event(event),
            MatrixEvent::Keywords(event) => self.on_keywords_event(event),
            MatrixEvent::Push(event) => self.on_push_event(event),
            MatrixEvent::Identity(event) => self.on_identity_event(event),
            MatrixEvent::Saved(event) => self.on_saved_event(event),
            // Answers for `matrix-rat serve`; the app never asks for them.
            #[cfg(not(target_family = "wasm"))]
            MatrixEvent::Agent(_) => {}
            MatrixEvent::Collect(event) => self.on_collect(event),
            MatrixEvent::DoctorStoreSizes { generation, sizes } => {
                self.on_doctor_store_sizes(generation, sizes);
            }
            MatrixEvent::DoctorMediaMetrics {
                generation,
                metrics,
            } => self.on_doctor_media_metrics(generation, metrics),
            MatrixEvent::DecryptionRetried {
                event_id, result, ..
            } => self.on_decryption_retried(&event_id, result),
            MatrixEvent::OwnProfile(profile) => self.on_own_profile(profile),
            MatrixEvent::OwnProfileResult { what, result } => {
                self.on_own_profile_result(what, result);
            }
            MatrixEvent::UserProfile { request, result } => {
                self.on_user_profile(request, result.map(|p| *p));
            }
            MatrixEvent::CallRinging(ring) => {
                self.ringing_call = Some(ring.clone());
                if !self.window_focused {
                    self.on_notice(crate::matrix::Notice {
                        room_id: ring.room_id.clone(),
                        room: ring.room_name.clone(),
                        sender: ring.caller.clone(),
                        body: "Incoming call".to_owned(),
                        highlight: true,
                        thread: None,
                    });
                }
                if !self.chat_in_sight() {
                    self.show_toast(format!(
                        "Incoming call from {} in {}",
                        ring.caller, ring.room_name
                    ));
                }
            }
            MatrixEvent::CallStoppedRinging { room_id, event_id } => {
                if self
                    .ringing_call
                    .as_ref()
                    .is_some_and(|ring| ring.room_id == room_id && ring.event_id == event_id)
                {
                    self.ringing_call = None;
                }
            }
            MatrixEvent::CallDeclineResult { result, .. } => match result {
                Ok(()) => self.show_toast("Call declined"),
                Err(_) => self.show_toast("Could not decline call"),
            },
            MatrixEvent::CallLink { result, .. } => {
                match result
                    .ok()
                    .and_then(|url| crate::matrix::checked_matrix_to_url(&url))
                {
                    Some(url) => self.open_externally(url),
                    None => self.show_toast("Could not open call link"),
                }
            }
            MatrixEvent::DateEvent {
                request,
                room_id,
                result,
            } => {
                if self
                    .pending_date_jump
                    .as_ref()
                    .is_some_and(|(req, rid)| *req == request && *rid == room_id)
                {
                    self.pending_date_jump = None;
                    match result {
                        Ok(event_id) => self.jump_to_event(room_id, event_id, None),
                        Err(crate::matrix::DateJumpError::NotFound) => {
                            self.show_toast("No messages on or after that date");
                        }
                        Err(crate::matrix::DateJumpError::Unsupported) => {
                            self.show_toast(
                                "Homeserver does not support jumping that far back by date",
                            );
                        }
                        Err(crate::matrix::DateJumpError::Failed) => {
                            self.show_toast("Could not look up that date");
                        }
                    }
                }
            }
        }
        // A menu about something that is gone closes.
        self.menu_follow();
        self.prune_pending_pastes();
    }
}
