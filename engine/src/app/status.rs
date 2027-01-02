//! What the status line says besides the hints: the connection, an upload, a new version, a note
//! of the page, and the short messages that come and go (toasts). With it stands what the shell
//! does about the connection: wake the sync, pause it, go on. The line is drawn in `ui/status.rs`.

use std::time::Duration;

use super::App;
use super::os_request::OsRequest;
use crate::matrix::{MatrixCmd, SyncStatus};
use crate::model::{Message, SendState};
use crate::not_yet::{UNREACHED, is_not_yet};
use crate::time::Instant;

pub(super) const TOAST_TIME: Duration = Duration::from_secs(3);
/// Truncated toasts (`…`, tappable for full text) stay longer so mobile users have time
/// to read and tap them. So do long ones, wherever they fit.
pub(super) const TOAST_LONG_TIME: Duration = Duration::from_secs(8);
/// The columns of text that can be read in [`TOAST_TIME`].
pub(super) const TOAST_SHORT: usize = 60;

/// What the browser's status line says about a new build from the service worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateBanner {
    #[default]
    None,
    Offer,
    AfterSending,
    Updating,
    /// Not the service worker's: the sync keeps failing with what the server sends, and
    /// a reload is offered in the same place (see [`App::banner`]).
    SyncReload,
}

/// The status line's note while the session's refreshed tokens are not saved.
const SESSION_UNSAVED: &str = "session not saved: trying again";
/// What a toast says when that starts.
pub(super) const SESSION_UNSAVED_LONG: &str = "Could not save the session here. matrix-rat tries again \
     every 30 seconds; until it works, the next start may ask you to log in again.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UploadBar {
    Percent(u8),
    Indeterminate,
}

impl App {
    /// Aggregate progress across active outgoing file/image/audio uploads, and the
    /// index of the first room with an active upload.
    pub(crate) fn upload_progress(&self) -> Option<(UploadBar, Option<usize>)> {
        let mut first_room = None;
        let mut any = false;
        let mut sent_sum = 0u128;
        let mut total_sum = 0u128;
        let mut consider = |room_idx: Option<usize>, m: &Message| {
            // A big file's stand-in: counted below, in whichever room it goes to.
            if m.state == SendState::Sending
                && m.local.is_none()
                && (m.upload.is_some() || m.file.is_some() || m.image.is_some())
            {
                first_room = first_room.or(room_idx);
                any = true;
                if let Some((sent, total)) = m.upload
                    && total > 0
                {
                    sent_sum += u128::from(sent.min(total));
                    total_sum += u128::from(total);
                }
            }
        };
        for (idx, room) in self.rooms.iter().enumerate() {
            for m in &room.messages {
                consider(Some(idx), m);
            }
        }
        if let Some(thread) = &self.threads.open {
            let room_idx = self.open_index();
            for m in thread.room_messages() {
                consider(room_idx, m);
            }
        }
        for (room_idx, upload) in self.big_upload_progress() {
            first_room = first_room.or(room_idx);
            any = true;
            if let Some((sent, total)) = upload
                && total > 0
            {
                sent_sum += u128::from(sent.min(total));
                total_sum += u128::from(total);
            }
        }
        if !any {
            return None;
        }
        let bar = match (sent_sum * 100).checked_div(total_sum) {
            Some(pct) => UploadBar::Percent(pct.min(100) as u8),
            None => UploadBar::Indeterminate,
        };
        Some((bar, first_room))
    }

    pub(crate) fn click_status_upload(&mut self) {
        if let Some((_, Some(idx))) = self.upload_progress()
            && Some(idx) != self.open_index()
        {
            self.show_room(idx);
        }
    }

    /// Sets the sanitized optional preview commit hash (trimmed, ASCII
    /// alphanumeric/`-`/`_`/`.` only, capped at 32 chars) shown in Help and Doctor.
    pub fn set_preview_commit(&mut self, commit: Option<&str>) {
        let clean = commit
            .map(str::trim)
            .map(|s| {
                s.chars()
                    .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                    .take(32)
                    .collect::<String>()
            })
            .filter(|s| !s.is_empty());
        if self.preview_commit != clean {
            self.preview_commit = clean;
            self.dirty = true;
        }
    }

    /// Version string for Help / Doctor (`"1.2.0"` or `"1.2.0 · preview <commit>"`).
    pub(crate) fn version_label(&self) -> String {
        let version = env!("CARGO_PKG_VERSION");
        match &self.preview_commit {
            Some(commit) => format!("{version} · preview {commit}"),
            None => version.to_owned(),
        }
    }

    /// App-prefixed version string (`"matrix-rat 1.2.0"` or `"matrix-rat 1.2.0 · preview <commit>"`).
    pub(crate) fn app_version_label(&self) -> String {
        format!("matrix-rat {}", self.version_label())
    }

    /// Mirrors the browser service worker's update banner into the engine's status line.
    pub fn set_update_banner(&mut self, banner: UpdateBanner) {
        if self.update_banner != banner {
            self.update_banner = banner;
            self.dirty = true;
        }
    }

    /// Sets a persistent browser page note shown on the engine's status line.
    pub fn set_page_note(&mut self, note: Option<&'static str>) {
        if self.page_note != note {
            self.page_note = note;
            self.dirty = true;
        }
    }

    /// Whether a persistent browser page note is already set.
    pub fn has_page_note(&self) -> bool {
        self.page_note.is_some()
    }

    /// What the status line says for as long as it holds: an unsaved session first
    /// (a restart could ask to log in again), then the page's note, then that messages are
    /// being fetched.
    pub(crate) fn status_note(&self) -> Option<&'static str> {
        if self.session_unsaved {
            Some(SESSION_UNSAVED)
        } else if self.page_note.is_some() {
            self.page_note
        } else {
            // May take minutes; the popup says how far it is.
            self.devices.fetching.map(|_| "fetching missed messages")
        }
    }

    /// The Reload pill: in the browser, takes the offered update, or loads the page anew
    /// when the sync keeps failing.
    pub(super) fn apply_update(&mut self) {
        if !self.platform.is_browser() {
            return;
        }
        // The page that loads again would not have the recovery key that is shown, or
        // waits to be, or is being made: it is not shown again. Nor the voice message
        // recorded here, nor the message begun to somebody there is no chat with yet, nor the
        // files that wait to be sent.
        if self.recovery_holds_leaving()
            || self.voice_holds_leaving()
            || self.message_holds_leaving()
            || self.files_hold_reload()
        {
            self.notice_asks_again();
            return;
        }
        match self.banner() {
            UpdateBanner::Offer => self.os_requests.push(OsRequest::ApplyUpdate),
            UpdateBanner::SyncReload => {
                tracing::info!("reloading the page: the sync kept failing");
                self.os_requests.push(OsRequest::Reload);
            }
            UpdateBanner::None | UpdateBanner::AfterSending | UpdateBanner::Updating => {}
        }
    }

    /// Settings > Connection: the sync's state, and its last failure in this session
    /// ("synced · last problem 07:20: store: TransactionInactiveError (4 in a row)").
    pub(crate) fn connection_text(&self) -> String {
        let state = crate::ui::sync_status_label(self.sync.as_ref()).2;
        let Some(trouble) = &self.sync_trouble else {
            return state.to_owned();
        };
        let row = if trouble.in_a_row > 1 {
            format!(" ({} in a row)", trouble.in_a_row)
        } else {
            String::new()
        };
        format!(
            "{state} · last problem {}: {}{row}",
            trouble.at, trouble.why
        )
    }

    /// What the status line offers with its Reload pill, or says about an update: the
    /// service worker's news first; else, in the browser, a reload when the sync keeps
    /// failing with what the server sends (it ended such a loop on an iPhone). Not while
    /// a reload would lose something ([`Self::reload_loses`]).
    pub(crate) fn banner(&self) -> UpdateBanner {
        if self.update_banner != UpdateBanner::None {
            return self.update_banner;
        }
        let stuck = self
            .sync_trouble
            .as_ref()
            .is_some_and(|trouble| trouble.reload);
        if self.platform.is_browser() && stuck && !self.reload_held() {
            UpdateBanner::SyncReload
        } else {
            UpdateBanner::None
        }
    }

    /// Whether an account with no rooms yet is still waiting for the worker's first server
    /// answer (`MatrixEvent::CaughtUp`). Also before it is known whether there is a login
    /// at all: at every start the worker first opens the saved one.
    pub(crate) fn initial_sync_pending(&self) -> bool {
        self.rooms.is_empty()
            && !self.is_logged_out()
            && (self.user_id.is_some() || self.matrix.is_some())
            && !self.caught_up
            && !self.sync_is_down()
    }

    /// Whether the app knows that nothing reaches the server now. (Where a request only waits for
    /// its answer it does not.) A server that answers the sync with an error is there: whatever else
    /// it is asked is tried, and has its own reason if nothing comes of it.
    pub(crate) fn connection_lost(&self) -> bool {
        let trouble = self.sync_trouble.as_ref();
        let there = matches!(self.sync, Some(SyncStatus::Offline))
            && trouble.is_some_and(|trouble| trouble.answered);
        self.sync_is_down() && !there
    }

    /// Why something cannot be done: `why`, or, where that says only that something has not come
    /// from the server yet ([`crate::not_yet`]), that nothing reaches the server now.
    ///
    /// Asked where a reason is shown, and not where it is kept: in [`Self::show_toast`], and where a
    /// window draws its own. The connection may have gone since, or be back.
    pub(crate) fn or_unreached(&self, why: impl Into<String>) -> String {
        let why = why.into();
        if self.connection_lost() && is_not_yet(&why) {
            UNREACHED.to_owned()
        } else {
            why
        }
    }

    /// Whether nothing comes by the sync, for whatever reason.
    fn sync_is_down(&self) -> bool {
        matches!(
            self.sync,
            Some(SyncStatus::Offline | SyncStatus::Error(_) | SyncStatus::Stopped)
        )
    }

    /// Asks the Matrix worker to wake or restart sync when returning from background or
    /// regaining network connectivity.
    pub fn nudge_sync(&mut self) {
        if !self.logged_out {
            self.send_matrix(MatrixCmd::NudgeSync);
        }
    }

    /// What the server answered the sync that failed says nothing of it any more.
    pub(super) fn sync_answer_is_old(&mut self) {
        if let Some(trouble) = &mut self.sync_trouble {
            trouble.answered = false;
        }
    }

    /// The browser has lost its network: the bar says so at once.
    pub fn network_gone(&mut self) {
        self.sync_answer_is_old();
        if !self.logged_out {
            self.send_matrix(MatrixCmd::NetworkGone);
        }
    }

    /// Asks the Matrix worker to pause sync and the send queue before the browser freezes
    /// the tab.
    pub fn pause_sync(&mut self) {
        if !self.logged_out {
            self.send_matrix(MatrixCmd::PauseSync);
        }
    }

    /// Asks the Matrix worker to resume sync and the send queue after the browser unfreezes
    /// the tab.
    pub fn resume_sync(&mut self) {
        if !self.logged_out {
            self.send_matrix(MatrixCmd::ResumeSync);
            // While paused, the worker holds only so many commands and drops what the app
            // says of big uploads past them: it is said again in full, after the resume
            // and after what the worker held, so that what the store notes is what the app
            // has.
            self.renote_big_uploads();
        }
    }

    /// Takes the notice away that is there.
    pub(super) fn hide_toast(&mut self) {
        self.toast = None;
        self.toast_truncated = false;
        self.toast_room = None;
        self.dirty = true;
    }

    pub(crate) fn show_toast(&mut self, text: impl Into<String>) {
        // Toasts often quote what a server or another person said.
        let text = crate::text::sanitize_line(&self.or_unreached(text));
        self.toast = Some((text, Instant::now()));
        self.toast_truncated = false;
        self.toast_room = None;
    }
}

#[cfg(test)]
mod tests;
