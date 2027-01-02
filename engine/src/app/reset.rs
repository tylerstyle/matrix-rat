//! What of the app goes when a session ends, by a logout or by the server. [`App::reset_session`]
//! names every field of [`App`], so that a new one has to be placed: it goes, or it stays in a
//! group that says why. The test for it is `fresh.rs`.
//!
//! This is only what the app holds in memory. So it is also done where the session has not ended
//! but cannot be used here for now (`MatrixEvent::Blocked`). What was saved for the account goes
//! with a logout, in `logout.rs` ([`App::forget_what_the_account_kept`]). For a login that the
//! server ended, `matrix_events.rs` says what is deleted, and `ended.rs` tells the user what is
//! gone.
//!
//! What the user is asked before a logout is in `logout.rs`, too.

use super::{App, ComposeMode, OsRequest, TimelineState, WorkerState, bump_search_gen};
use crate::matrix::SyncStatus;
use crate::modal::Modal;

impl App {
    /// Nothing of a previous session may linger behind the login form.
    ///
    /// Every field of the app is named here, so that a new one has to be placed: either it
    /// goes with the session, or it stays (`_`), in the group that says why.
    pub(crate) fn reset_session(&mut self) {
        // First: what follows asks the shell to stop things.
        self.forget_os_requests();
        // The sound and video belong to a room of the session, and so does a recording.
        self.stop_audio();
        self.drop_video();
        // So do the transcripts and translations: they are the account's messages.
        self.forget_notes();
        // So do a summary that is being made and an archive that is being written.
        self.forget_collections();
        self.cancel_recording();
        let Self {
            // What goes with the session, or in part.
            session_unsaved,
            earlier_stores,
            session_restarting,
            worker_state,
            worker_restarted,
            fs_queries,
            pending_pastes,
            rooms,
            active,
            sidebar,
            timeline,
            composer,
            compose_mode,
            modal,
            asking,
            controls,
            matrix,
            sync,
            sync_trouble,
            user_id,
            own_profile,
            recovery_prompted,
            recovery_due,
            first_room,
            chat_closed,
            active_from,
            mention_from,
            writing,
            room_history,
            edit_stash,
            typing_sent,
            history_run,
            pending_copy,
            count_notices,
            detailed_notices,
            counted_notices,
            push,
            previews,
            spaces,
            space,
            space_at,
            space_rooms,
            shown_notices,
            logged_out,
            session_started,
            pending_notices,
            saving,
            saved,
            confirm_large,
            row_cache,
            verify,
            toast,
            toast_truncated,
            toast_room,
            tell_later,
            images,
            threads,
            attach,
            big_uploads,
            waited,
            queued,
            quitting,
            sends_wait,
            edits,
            drafts,
            offline_drafts,
            #[cfg(not(target_family = "wasm"))]
            pending_drafts_load_user,
            unread,
            complete,
            manage,
            replaced,
            search_gen,
            pending_jump,
            pending_date_jump,
            rooms_received,
            caught_up,
            ignored_users,
            user_search_gen,
            user_search_debounce,
            dir_search_gen,
            dir_search_debounce,
            devices,
            keywords,
            identities,
            bookmarks,
            recent_emoji,
            emotes,
            gallery_behind,
            timeline_viewer,
            ringing_call,
            clicks,
            rows_seen,
            touched,
            os_requests,
            audio,
            video,

            // Ended above, by functions of their own. The rest of them is of the settings and
            // of what this machine or browser can do.
            notes: _,
            collect: _,

            // Where the app runs, and what was found out about it.
            platform: _,
            browser_login: _,
            key_bar: _,
            coarse_pointer: _,
            preview_commit: _,
            update_banner: _,
            page_note: _,
            crash_note: _,
            crash_pill_hidden: _,
            crash_note_this_run: _,
            is_demo: _,
            window_focused: _,
            focus_lost_at: _,
            clock_seen: _,
            found: _,
            notification_permission: _,
            today: _,
            date_clock: _,
            time_zone: _,
            screen: _,
            truecolor: _,
            no_color: _,
            probes: _,
            storage: _,

            // The settings and the theme: this device's, whoever is logged in.
            esc_closes_chat: _,
            rooms_bar: _,
            typing_notices: _,
            read_receipts: _,
            do_not_disturb: _,
            window_title: _,
            read_markers: _,
            remove_picture_metadata: _,
            search_history: _,
            mouse: _,
            notify_mode: _,
            notify_mode_on: _,
            notify_auto: _,
            notification_preview: _,
            room_previews: _,
            link_previews: _,
            date_style: _,
            skin_tone: _,
            big_emoji: _,
            animated_images: _,
            quick_reactions_config: _,
            phone_enter: _,
            text_size: _,
            record_voice: _,
            download_dir: _,
            notification_click_command: _,
            keymap: _,
            config_stored: _,
            color_scheme: _,
            base_theme: _,
            theme_dark: _,
            theme_light: _,
            wanted_theme: _,
            config_theme: _,
            config_theme_dark: _,
            config_theme_light: _,
            theme: _,
            theme_names: _,

            // They count on, so that nothing late is taken for the next session's.
            modal_gen: _,
            next_paste_id: _,
            user_info_requests: _,
            generation: _,
            next_gen: _,
            doctor_generation: _,
            theme_rev: _,
            timeline_rev: _,
            ids_of: _,

            // Where the user's hands are: the login form, too, must know that somebody was
            // just typing. (`field_place` and `keys_went` may hold the ids of a room and of
            // its open thread, until the next input. They are the only ones that do: `asked`
            // is a key, for 0.7 s.)
            focus: _,
            help_open: _,
            help_lines: _,
            enter_moved: _,
            moved_by: _,
            asked: _,
            key_bar_latch: _,
            dragging_splitter: _,
            typing_from: _,
            keys_went: _,
            field_taken: _,
            field_stale: _,
            field_place: _,

            // Of the last frame: made anew with the next.
            composer_view: _,
            title_written: _,
            hits,
            video_bottom_rows: _,
            backdrop_dim: _,
            jumbo: _,
            overlay_cutouts: _,
            browser_quick_react: _,
            repaint: _,
            dirty: _,

            // For the shell, which takes them at its next turn, before it hears of any event.
            should_quit: _,
            suspend_requested: _,
            editor_request: _,
            pending_drafts_remove_requested: _,

            // Set by a logout and by the worker's end, and taken back by the next login
            // (`explicit_logout`) or by the next worker ([`Self::attach_worker`]).
            explicit_logout: _,
            worker_crashing: _,
            crash_unsure,
            direct_retries,
            worker_restart_requested: _,

            // For the login to come: what the user named at the start of the program.
            startup_target: _,
            startup_room: _,
            startup_missing_since: _,
            startup_room_wait: _,
            // The account's, but not the session's: the room to open again after a reload. It
            // stays where the same login goes on, and goes where that is over (`NeedLogin`,
            // `forget_what_the_account_kept`).
            reopen_room: _,
            // Written with the first room that the next list of rooms opens.
            auto_opened: _,
            ended,
        } = self;
        // What ran of them was stopped above.
        audio.reset_session();
        video.reset_session();
        rooms.clear();
        // They stand for the rooms and messages by their positions (see `drawn`).
        hits.clear();
        *rows_seen = Default::default();
        *touched = None;
        // The whole list kept for a replaced room that was open would list them again.
        *replaced = Default::default();
        *active = 0;
        // The next session starts as every one does: its first room opens by itself.
        *chat_closed = false;
        *first_room = Default::default();
        *active_from = None;
        *mention_from = None;
        *writing = false;
        room_history.clear();
        *timeline = TimelineState::default();
        composer.take();
        *compose_mode = ComposeMode::Normal;
        *edit_stash = None;
        *typing_sent = None;
        *threads = Default::default();
        *user_id = None;
        *recovery_prompted = false;
        *recovery_due = false;
        *session_unsaved = false;
        *earlier_stores = 0;
        // (Not that the user is typing: none of it is for the login form that opens now.)
        *verify = crate::verify::VerifyState {
            last_key: verify.last_key,
            ..Default::default()
        };
        tell_later.clear();
        *logged_out = true;
        spaces.clear();
        *space = None;
        *space_at = None;
        space_rooms.clear();
        sidebar.reset_session();
        *session_started = None;
        pending_notices.clear();
        // So do the icon files of its desktop notifications, the shell's.
        os_requests.push(OsRequest::ClearNoticeIcons);
        count_notices.clear();
        detailed_notices.clear();
        counted_notices.clear();
        shown_notices.clear();
        *row_cache = None;
        *session_restarting = false;
        if matrix.is_some() {
            // A respawned worker that landed on login/reauth/blocked is running and
            // awaiting user input, not still restarting.
            *worker_state = WorkerState::Running;
            *worker_restarted = false;
        }
        #[cfg(not(target_family = "wasm"))]
        {
            *pending_drafts_load_user = None;
        }
        fs_queries.clear_all();
        saving.clear();
        saved.clear();
        *confirm_large = None;
        *asking = Default::default();
        *controls = Default::default();
        images.clear();
        previews.clear();
        attach.clear();
        // The worker stops them with the session.
        big_uploads.clear();
        *waited = Default::default();
        *queued = Default::default();
        crash_unsure.clear();
        direct_retries.clear();
        sends_wait.clear();
        *edits = Default::default();
        // (What went with this session stays, for the next login of its account to tell. A logout
        // empties it: `Self::forget_what_ended`.)
        ended.reset_session();
        // (It was asked about things of the session that ends.)
        *quitting = Default::default();
        drafts.clear();
        offline_drafts.clear_owner_if_empty();
        *unread = Default::default();
        *complete = Default::default();
        manage.reset_session();
        *own_profile = None;
        pending_pastes.clear();
        *pending_jump = None;
        *pending_date_jump = None;
        *rooms_received = false;
        *caught_up = false;
        *search_gen += 1;
        // The next session's worker says again how far its fetch is.
        *history_run = crate::matrix::HistoryRun::Off;
        ignored_users.clear();
        bump_search_gen(user_search_gen, user_search_debounce);
        bump_search_gen(dir_search_gen, dir_search_debounce);
        devices.reset_session();
        // A copy not sent yet may be the account's recovery key: wiped as it goes.
        *pending_copy = None;
        keywords.reset_session();
        push.reset_session();
        identities.reset();
        bookmarks.reset_session();
        *recent_emoji = Default::default();
        *emotes = Default::default();
        *ringing_call = None;
        clicks.reset_session();
        if let Some(Modal::New(popup)) = modal {
            popup.clear_user_search();
            popup.clear_dir_search();
            // What was written to somebody goes with the account it was written from
            // (`keep_begun_chat` has it if that account did not log out).
            popup.stop_waiting();
            popup.message.clear();
        }
        if modal.as_ref().is_some_and(Self::closes_with_the_session) {
            *modal = None;
        }
        *gallery_behind = None;
        *timeline_viewer = None;
        *toast = None;
        *toast_truncated = false;
        *toast_room = None;
        *sync = Some(SyncStatus::Stopped);
        *sync_trouble = None;
    }

    /// Popups that show the session's rooms or messages go with it. Every popup is named, so
    /// that a new one has to be placed.
    fn closes_with_the_session(modal: &Modal) -> bool {
        match modal {
            Modal::GlobalSearch(_)
            | Modal::IgnoredUsers(_)
            | Modal::Report(_)
            | Modal::Pinned(_)
            | Modal::ReasonConfirm(_)
            | Modal::Sessions(_)
            | Modal::Keys(_)
            | Modal::UserInfo(_)
            | Modal::OwnProfile(_)
            | Modal::PollForm(_)
            | Modal::PollVote(_)
            | Modal::Stickers(_)
            | Modal::Emoji(_)
            | Modal::QuickReact(_)
            | Modal::Details(_)
            | Modal::Threads(_)
            | Modal::Keywords(_)
            | Modal::Identities(_)
            | Modal::Saved(_)
            // (What ran for an archive or a catch-up was forgotten before.)
            | Modal::Collect(_)
            | Modal::Gallery(_)
            | Modal::Toast(_) => true,
            // Whoever ends a session closes these before, or opens the login form in their
            // place.
            Modal::Login(_)
            | Modal::Recovery(_)
            | Modal::New(_)
            | Modal::RoomInfo(_)
            | Modal::Settings(_)
            | Modal::Verify(_)
            | Modal::Palette(_)
            | Modal::Menu(_)
            | Modal::Keybinds(_)
            | Modal::Search(_)
            | Modal::Doctor(_)
            | Modal::CrashNote(_) => false,
        }
    }
}
