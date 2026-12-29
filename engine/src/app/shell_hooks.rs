//! What the shell around the app calls: what it says at start (platform, start link, terminal
//! abilities), what it takes each turn (requests, text to copy, whether to draw or to end), and
//! how a copy, a paste or an opened link went. Keys and clicks come in elsewhere, and what
//! the browser's page asks about pictures is in `page_pictures.rs`.

use super::App;
use super::RoomTest;
use super::os_request::OsRequest;
use crate::input::InputEvent;
#[cfg(test)]
use crate::matrix::MatrixHandle;
use crate::modal::Modal;

/// Maximum number of concurrent in-flight `OsRequest::ReadClipboard` requests remembered
/// before the oldest entry is evicted.
pub(crate) const MAX_PENDING_PASTES: usize = 4;

impl App {
    /// Asks for `target` (a link, or a saved file's path) to be opened by the
    /// desktop's program for it. Best effort: the login form, for one, also shows
    /// the address to open by hand.
    pub(crate) fn open_externally(&mut self, target: String) {
        self.os_requests.push(OsRequest::Open(target));
    }

    /// What the desktop is to do, for the event loop.
    pub fn take_os_requests(&mut self) -> Vec<OsRequest> {
        // What was asked of the browser's sound and recorder through their channels, in order.
        self.drain_audio_controls();
        self.drain_record_controls();
        let mut requests = std::mem::take(&mut self.os_requests);
        requests.extend(self.images.take_os_requests());
        requests
    }

    /// The session ends: of what the shell was asked and has not taken yet, only what
    /// [`OsRequest::outlives_the_session`] says is still done.
    pub(super) fn forget_os_requests(&mut self) {
        // What the browser's sound and recorder are told is asked like the rest.
        self.drain_audio_controls();
        self.drain_record_controls();
        let plays = |request: &OsRequest| matches!(request, OsRequest::PlayAudio { .. });
        let was_to_play = self.os_requests.iter().any(plays);
        self.os_requests.retain(OsRequest::outlives_the_session);
        if was_to_play {
            // The page's element was readied for that sound, and stops only what it plays.
            self.release_browser_audio();
        }
    }

    /// Changed settings are written to the storage, and a changed `theme` setting
    /// there is noticed. Not in the demo, which changes nothing for good.
    pub fn set_config_stored(&mut self, stored: bool) {
        self.config_stored = stored;
    }

    /// The saved messages are kept in the storage, read once a session says whose
    /// they are. Not in the demo.
    pub fn set_saved_stored(&mut self, stored: bool) {
        self.bookmarks.stored = stored;
    }

    /// Whether the login screen offers a login by the browser (on by default). The
    /// browser's shell turns it off on a page on plain http elsewhere than this machine,
    /// where account services take no redirect; the login screen then says so.
    pub fn set_browser_login_offered(&mut self, offered: bool) {
        self.browser_login = offered;
    }

    /// A Matrix link or address to open once the rooms are there (the terminal's
    /// comes from the command line).
    pub fn set_startup_target(&mut self, target: Option<String>) {
        self.startup_target = target;
    }

    /// The room for which `matches` holds, to open once the rooms are there (the
    /// browser's: a tapped notification names its room only by an opaque tag).
    pub fn set_startup_room(&mut self, matches: RoomTest) {
        self.startup_room = Some(matches);
    }

    /// Whether `Shift-Enter` is told from `Enter` here (in the terminal, its keyboard
    /// protocol), for the doctor's report.
    pub fn set_keyboard_enhanced(&mut self, enhanced: bool) {
        self.found.keyboard_enhanced = Some(enhanced);
    }

    /// Whether the terminal draws text larger (kitty's text sizing protocol), as it
    /// answered at start: messages of a few emoji are drawn big there (see `ui::jumbo`).
    pub fn set_text_sizing(&mut self, sizing: bool) {
        self.found.text_sizing = Some(sizing);
    }

    /// Whether the terminal named itself, at start, as one that does not draw kitty
    /// pictures right, for the doctor's report.
    pub fn set_placeholders_broken(&mut self, broken: bool) {
        self.found.placeholders_broken = broken;
    }

    /// Where the app runs (`Platform::Terminal` by default). Call once right after
    /// [`Self::new_in_scheme`] and before the first event, for every new `App`, in a
    /// non-terminal shell (`Platform::Browser`). Hides actions and settings the browser
    /// cannot carry out, adjusts wording, and overrides terminal-only config fields in
    /// memory; the forced values are never written back to storage and nothing re-applies
    /// them afterwards.
    pub fn set_platform(&mut self, platform: crate::platform::Platform) {
        self.platform = platform;
        if platform.is_browser() {
            // Always on in the browser; the Mouse setting is hidden.
            self.mouse = true;
            // Search history is not fetched in the browser (no local search index).
            self.search_history = false;
            // Both `auto` and `desktop` mean the browser's notifications, with the same
            // icon resolution.
            self.notify_auto = crate::notify::NotifyMode::Desktop;
            // `terminal` notifications are not offered in the browser: treat a saved
            // `terminal` mode as `auto` (browser notifications).
            if self.notify_mode == crate::notify::NotifyMode::Terminal {
                self.notify_mode = crate::notify::NotifyMode::Auto;
            }
            if self.notify_mode_on == crate::notify::NotifyMode::Terminal {
                self.notify_mode_on = crate::notify::NotifyMode::Auto;
            }
            // `notification_click_command` is a shell command: read and ignored in the
            // browser (the empty string still lets `RaiseWindow` focus the tab).
            if let Some(command) = &mut self.notification_click_command {
                command.clear();
            }
            // Browser uses halfblocks as its fallback protocol (never terminal graphics
            // protocols like kitty); bound per-frame encodings so a screen of thumbnails
            // fills in progressively without stalling the page's single thread.
            if !matches!(
                self.images.graphics.protocol,
                Some(crate::images::Protocol::Halfblocks)
            ) {
                self.images = crate::images::ImageStore::new(crate::images::Graphics::halfblocks());
            }
            self.images
                .set_encode_budget(Some(crate::images::BROWSER_ENCODE_PER_FRAME));
            self.images.set_browser_pictures(
                self.found.image_mode != crate::config::ImageMode::Halfblocks,
            );
        }
        self.images.set_platform(platform);
    }

    /// Whether Enter on a phone's own keyboard, and the key bar's `↵`, send the message
    /// (the browser's setting "Enter on phones"); the default is a new line. The browser
    /// shell reads it for the keyboard's Enter, the app itself for `↵`.
    pub fn phone_enter_sends(&self) -> bool {
        // (Not while the chat is only being made: its first message is not sent from there.)
        self.phone_enter == crate::config::PhoneEnter::Send && self.message_begun().is_none()
    }

    /// Where the app runs.
    pub fn platform(&self) -> crate::platform::Platform {
        self.platform
    }

    /// The app is to end: the user quit, or the shell ended it.
    pub fn should_quit(&self) -> bool {
        self.should_quit
    }

    /// Ends the app at the shell's next turn (a signal, a closed window).
    pub fn quit(&mut self) {
        self.should_quit = true;
    }

    /// The user asked to quit (a key, the palette, a command, a menu). Quitting would
    /// throw a recovery key away unseen: one on screen is saved first, and one being
    /// made is left only when asked twice. So is a voice message recorded here and not
    /// sent, and a message begun to somebody there is no chat with yet. (The shell ending the app, by a signal or a closed window, is not held up:
    /// [`Self::quit`].)
    pub(crate) fn quit_asked(&mut self) {
        if !self.recovery_holds_leaving(crate::recovery::Leave::Quit)
            && !self.voice_holds_leaving(crate::recovery::Leave::Quit)
            && !self.message_holds_leaving(crate::recovery::Leave::Quit)
        {
            self.should_quit = true;
        } else {
            self.asks_for_it_again();
        }
    }

    /// Whether something changed since the last frame, cleared by asking: the shell
    /// draws when it did.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// The screen is to be drawn again: the shell had handed it to something else.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Whether browser timeline layout encountered a highlightable code block while the
    /// lazy syntax pack was not yet installed (cleared on read).
    pub fn take_want_syntaxes(&self) -> bool {
        crate::highlight::take_want_syntaxes()
    }

    /// Whether the whole screen is to be drawn afresh, not only what changed, cleared
    /// by asking.
    pub fn take_repaint(&mut self) -> bool {
        std::mem::take(&mut self.repaint)
    }

    /// Text for the system clipboard, for the shell to send. It may be a recovery key:
    /// wiped from memory when the shell drops it.
    pub fn take_pending_copy(&mut self) -> Option<zeroize::Zeroizing<String>> {
        self.pending_copy.take()
    }

    /// Whether any overlay that `Esc` dismisses (modal other than an idle, unstoppable, or
    /// login screen that asks nothing; Help; browser video overlay; picture viewer; or
    /// composer completion popup) is currently open. Used by the browser shell to keep at
    /// most one history sentinel for Android Back dismissal.
    pub fn has_dismissible_overlay(&self) -> bool {
        if let Some(modal) = &self.modal {
            return !matches!(
                modal,
                Modal::Login(form)
                    if form.cannot_stop() || (form.busy.is_none() && self.question().is_none())
            );
        }
        self.help_open || self.video_open() || self.images.viewer_open() || self.completion_open()
    }

    /// The shell could not open a link (the browser opens only web and mail links).
    pub fn on_open_refused(&mut self) {
        self.show_toast("This link cannot be opened here");
        self.dirty = true;
    }

    /// The shell could not put the text it was given on the clipboard (the browser has
    /// none on plain http, or refused).
    pub fn on_copy_failed(&mut self) {
        if let Some(Modal::UserInfo(popup)) = &mut self.modal
            && popup.notice.as_deref() == Some("Copied Matrix ID")
        {
            popup.notice = None;
        }
        self.recovery_copy_failed();
        self.show_toast("Could not copy");
        self.dirty = true;
    }

    /// The room that was open when the page was loaded anew: the first list of rooms opens
    /// it instead of the topmost one. Without a word if it is not there any more.
    pub fn set_reopen_room(&mut self, room_id: String) {
        self.reopen_room = Some(room_id);
    }

    /// The room currently open in the chat pane, if any (used by the browser shell to
    /// clear that room's notifications when the user opens it).
    pub fn open_room_id(&self) -> Option<&str> {
        self.room().map(|room| room.id.as_str())
    }

    /// The room currently open at the bottom of its main timeline (not scrolled up,
    /// not detached, not viewing a thread, and not covered by a modal/help/viewer), so
    /// returning to a visible tab clears notifications only when the newest main-timeline
    /// messages are actually in view. Not one that the app may still change for another.
    pub fn open_room_at_main_bottom(&self) -> Option<&str> {
        if self.chat_closed
            || self.modal.is_some()
            || self.help_open
            || self.images.viewer_open()
            || self.video_open()
            || self.timeline.scroll != 0
            || self.timeline.detached
            || self.thread_open()
            || self.first_room_may_change()
        {
            return None;
        }
        self.room().map(|room| room.id.as_str())
    }

    /// Delivers text returned asynchronously by `OsRequest::ReadClipboard { id }`. Matches
    /// `id` against `pending_pastes`: an unknown/evicted/cleared `id` is wiped and dropped
    /// silently; a matched `id` whose active text target changed shows a cancellation toast;
    /// an empty clipboard shows an empty toast.
    pub fn on_clipboard_paste(&mut self, id: u64, text: String) {
        let mut text = zeroize::Zeroizing::new(text);
        let Some(pos) = self
            .pending_pastes
            .iter()
            .position(|(req_id, _)| *req_id == id)
        else {
            return;
        };
        let Some((_, expected)) = self.pending_pastes.remove(pos) else {
            return;
        };
        let current = self.current_paste_target();
        if current.as_ref() != Some(&expected) {
            self.show_toast("Paste cancelled: another field is active");
            self.dirty = true;
            return;
        }
        if expected.pastes_nothing(&text) {
            self.show_toast("The clipboard is empty");
            self.dirty = true;
            return;
        }
        // It is the paste that was asked for, as if the text had been there at once.
        self.on_event(InputEvent::Paste(std::mem::take(&mut *text)));
    }

    /// The shell could not read text from the clipboard (`OsRequest::ReadClipboard { id }`
    /// refused or unavailable on plain http). Drops silently if `id` is no longer pending.
    pub fn on_paste_failed(&mut self, id: u64) {
        let Some(pos) = self
            .pending_pastes
            .iter()
            .position(|(req_id, _)| *req_id == id)
        else {
            return;
        };
        let _ = self.pending_pastes.remove(pos);
        self.show_toast("Could not read clipboard");
        self.dirty = true;
    }

    /// Clears all pending clipboard reads if a modal that asked for one has closed or
    /// changed to a different modal.
    pub(super) fn prune_pending_pastes(&mut self) {
        if self.pending_pastes.is_empty() {
            return;
        }
        let current_modal = self.modal.as_ref().map(std::mem::discriminant);
        let modal_closed = self
            .pending_pastes
            .iter()
            .any(|(_, target)| target.modal().is_some() && target.modal() != current_modal);
        if modal_closed {
            self.pending_pastes.clear();
        }
    }

    /// The `mouse` setting: whether clicks go to the app.
    pub fn mouse_on(&self) -> bool {
        self.mouse
    }

    /// The `window_title` setting: whether the window's title shows the unread count
    /// ([`Self::take_window_title`]).
    pub fn window_title_on(&self) -> bool {
        self.window_title
    }

    /// For tests: the configuration is the file at `file`, written to as the
    /// running app writes its own.
    #[cfg(test)]
    pub(crate) fn set_config_file(&mut self, file: &std::path::Path) {
        let files = self.storage.files().expect("the app's storage is files");
        *files = std::mem::take(files).with_config(file);
        self.config_stored = true;
    }

    /// For tests: the saved messages are kept in the file `file`.
    #[cfg(test)]
    pub(crate) fn set_saved_file(&mut self, file: &std::path::Path) {
        let files = self.storage.files().expect("the app's storage is files");
        *files = std::mem::take(files).with_saved(file);
        self.bookmarks.stored = true;
    }

    /// For tests outside `app`: a worker to talk to, as with an account.
    #[cfg(test)]
    pub(crate) fn connect_for_test(&mut self, matrix: MatrixHandle) {
        self.is_demo = false;
        self.matrix = Some(matrix);
    }

    /// For tests: what was asked to be opened since the last look.
    #[cfg(test)]
    pub(crate) fn take_opened(&mut self) -> Vec<String> {
        let (opened, rest) = std::mem::take(&mut self.os_requests)
            .into_iter()
            .partition::<Vec<_>, _>(|request| matches!(request, OsRequest::Open(_)));
        self.os_requests = rest;
        opened
            .into_iter()
            .filter_map(|request| match request {
                OsRequest::Open(target) => Some(target),
                OsRequest::RaiseWindow(_)
                | OsRequest::ClearNoticeIcons
                | OsRequest::ClearCrashNote
                | OsRequest::RequestNotificationPermission
                | OsRequest::PushSubscribe { .. }
                | OsRequest::PushUnsubscribe { .. }
                | OsRequest::Navigate(_)
                | OsRequest::Reload
                | OsRequest::PickFiles { .. }
                | OsRequest::Download { .. }
                | OsRequest::DownloadSecret { .. }
                | OsRequest::ReadClipboard { .. }
                | OsRequest::EstimateStorage { .. }
                | OsRequest::ApplyUpdate
                | OsRequest::DecodeImage { .. }
                | OsRequest::StoreAnimBlob { .. }
                | OsRequest::DownscaleAvatar { .. }
                | OsRequest::SampleBitmapRgba { .. }
                | OsRequest::ReleaseImages(_)
                | OsRequest::UnlockAudio { .. }
                | OsRequest::ReleaseAudio
                | OsRequest::PlayAudio { .. }
                | OsRequest::PlayVoicePreview { .. }
                | OsRequest::AudioControl { .. }
                | OsRequest::UnlockVideo
                | OsRequest::ReleaseVideo
                | OsRequest::PlayVideo { .. }
                | OsRequest::DownloadVideo { .. }
                | OsRequest::CloseVideo
                | OsRequest::StartRecording { .. }
                | OsRequest::RecordControl { .. } => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
