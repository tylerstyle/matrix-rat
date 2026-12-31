//! Archiving a room as Markdown and catching up on what is unread (or on the last messages,
//! `/catchup N`), on `App`: the popup of each, what is asked of the worker, the summary command
//! that is started, and what comes back.
//!
//! Both are about the room that room-level commands are about (the open one, or in the room list
//! the one under the cursor). The worker collects the messages (`crate::matrix::collect`); for an
//! archive it also writes the file (in the browser it hands over what goes into it), for a summary
//! the text comes here and is handed to the user's command (`crate::catchup`).
//!
//! Here is what the two share: the state ([`CollectState`]), the popup ([`Popup`]) with its keys
//! and clicks, and the worker's news. As the worker does one collection at a time, the walk of the
//! gallery through a room is counted here too. `collect/archive.rs` holds the archive,
//! `collect/catch_up.rs` the summary.

mod archive;
mod catch_up;

pub use archive::{ArchivePlace, ArchivePopup, ArchiveStage};
pub use catch_up::{CatchUpPopup, CatchUpStage, Of};

use tokio::sync::oneshot;

use super::{App, NOT_CONNECTED_NOTICE};
use crate::catchup::{self, NoCommand};
use crate::collect::Cut;
use crate::files;
use crate::input::{KeyCode, KeyModifiers};
use crate::matrix::{ARCHIVE_EVENTS, CollectCmd, CollectEvent, MatrixCmd};
use crate::modal::Modal;
use crate::probes::Probes;

/// What a click in the popup is on (see `HitId::Collect`): a row of the "how far
/// back" list by its place, or one of these.
pub const CLICK_GO: u8 = 10;
pub const CLICK_CLOSE: u8 = 11;
pub const CLICK_COPY: u8 = 12;

/// What the app keeps for both features between events.
pub struct CollectState {
    /// Counts what is asked of the worker and of the summary command.
    requests: u64,
    /// The `summary_command` setting as written.
    summary_setting: String,
    /// What that setting comes to here. Looked up when it is set and when a summary
    /// is asked for, not on every draw: it means looking through `PATH`.
    pub(super) command: Result<catchup::Command, NoCommand>,
    /// A summary command to start, for the event loop to take.
    pub(super) start: Option<catchup::Request>,
    /// The way to stop the summary command that runs, and its number.
    running: Option<(u64, oneshot::Sender<()>)>,
    /// The archive the worker is at, by its request: also when its popup is gone.
    archive: Option<u64>,
    /// The gallery's walk the worker is at, by its request (see `app::gallery`).
    pub(super) gallery: Option<u64>,
}

impl Default for CollectState {
    fn default() -> Self {
        Self {
            requests: 0,
            summary_setting: String::new(),
            command: Err(NoCommand::NotSet),
            start: None,
            running: None,
            archive: None,
            gallery: None,
        }
    }
}

/// Hand-written: the setting is a command line of the user's.
impl std::fmt::Debug for CollectState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CollectState")
            .field("requests", &self.requests)
            .field("summary_set", &!self.summary_setting.is_empty())
            .field("command", &self.command.is_ok())
            .field("start", &self.start.is_some())
            .field("running", &self.running.is_some())
            .field("archive", &self.archive.is_some())
            .field("gallery", &self.gallery.is_some())
            .finish()
    }
}

impl CollectState {
    /// The setting as written, for the settings to edit.
    pub(super) fn summary_setting(&self) -> &str {
        &self.summary_setting
    }

    /// Takes the setting and looks its program up.
    pub(super) fn set_summary_setting(&mut self, setting: &str, probes: &dyn Probes) {
        self.summary_setting = setting.trim().to_owned();
        self.look_up(probes);
    }

    fn look_up(&mut self, probes: &dyn Probes) {
        self.command = probes.summary(&self.summary_setting);
    }

    #[cfg(test)]
    pub(super) fn has_archive(&self) -> bool {
        self.archive.is_some()
    }
}

/// The popup of either feature.
#[derive(Clone)]
pub enum Popup {
    Archive(ArchivePopup),
    CatchUp(CatchUpPopup),
}

impl Popup {
    /// Whether it asks something that Enter answers.
    pub fn asks(&self) -> bool {
        match self {
            Self::Archive(popup) => popup.stage == ArchiveStage::Asking,
            Self::CatchUp(popup) => matches!(popup.stage, CatchUpStage::Asking { .. }),
        }
    }
}

/// Hand-written: the popups hold a room's name, a folder, what was said in the room
/// and a summary of it. Only what they are at is shown.
impl std::fmt::Debug for Popup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (name, stage) = match self {
            Popup::Archive(popup) => (
                "Archive",
                match popup.stage {
                    ArchiveStage::Asking => "Asking",
                    ArchiveStage::Running { .. } => "Running",
                    ArchiveStage::Done { .. } => "Done",
                    ArchiveStage::Failed(_) => "Failed",
                },
            ),
            Popup::CatchUp(popup) => (
                "CatchUp",
                match popup.stage {
                    CatchUpStage::Collecting { .. } => "Collecting",
                    CatchUpStage::Asking { .. } => "Asking",
                    CatchUpStage::Summarising { .. } => "Summarising",
                    CatchUpStage::Done { .. } => "Done",
                    CatchUpStage::Nothing => "Nothing",
                    CatchUpStage::NothingInNewest => "NothingInNewest",
                    CatchUpStage::Failed { .. } => "Failed",
                },
            ),
        };
        write!(f, "{name}({stage})")
    }
}

/// "1 message", "3 messages", "5,000 messages"; with `what` between ("3 unread
/// messages").
pub fn count(messages: usize, what: &str) -> String {
    let number = thousands(messages);
    let gap = if what.is_empty() { "" } else { " " };
    if messages == 1 {
        format!("1{gap}{what} message")
    } else {
        format!("{number}{gap}{what} messages")
    }
}

/// 5000 as "5,000".
pub fn thousands(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// What to say about an archive that is not complete.
pub fn cut_note(cut: Option<Cut>) -> Option<String> {
    match cut? {
        Cut::Limit => Some(format!(
            "Not complete: the room has more. One archive takes the newest {}.",
            count(ARCHIVE_EVENTS, "")
        )),
        Cut::LoadFailed => Some("Not complete: older messages could not be loaded.".to_owned()),
        Cut::Size => Some(format!(
            "Not complete: an archive in the browser holds at most {}; these are the newest.",
            crate::images::human_size(files::LARGE_FILE)
        )),
    }
}

impl App {
    /// The number of a new collection. The worker does one at a time: a gallery's walk
    /// that runs stops for it.
    pub(super) fn next_collect_request(&mut self) -> u64 {
        if self.collect.gallery.take().is_some() {
            self.gallery_walk_stopped();
        }
        self.collect.requests = self.collect.requests.wrapping_add(1);
        self.collect.requests
    }

    /// The room both features would act on now, if it is one whose messages can be
    /// read: its place, or what to say instead.
    fn collect_target(&self) -> Result<usize, String> {
        let index = self.target_room().ok_or("No room is open")?;
        let room = &self.rooms[index];
        if room.is_pending() {
            return Err(room.kind.pending_hint().to_owned());
        }
        if self.is_demo() {
            return Err("Not connected to an account".to_owned());
        }
        if !self.worker_live() {
            return Err(NOT_CONNECTED_NOTICE.to_owned());
        }
        // The worker does one collection at a time, and an archive that runs (its
        // popup may have made way) must not be ended by the next one.
        if self.collect.archive.is_some() {
            return Err("An archive is still being written: wait for it to end".to_owned());
        }
        Ok(index)
    }

    /// Whether the worker writes an archive, which nothing else may end.
    pub(super) fn archive_runs(&self) -> bool {
        self.collect.archive.is_some()
    }

    /// Whether `index` is the room whose messages are on screen (not one of its
    /// threads).
    fn shows_room(&self, index: usize) -> bool {
        self.open_index() == Some(index) && !self.thread_open()
    }

    /// The session ends: nothing of it is waited for any more.
    pub(super) fn forget_collections(&mut self) {
        self.stop_summary();
        let CollectState {
            archive,
            gallery,
            // Ended with the summary, just now.
            start: _,
            running: _,
            // Counts on.
            requests: _,
            // The setting, and what it comes to here.
            summary_setting: _,
            command: _,
        } = &mut self.collect;
        *archive = None;
        *gallery = None;
    }

    pub(super) fn on_collect(&mut self, event: CollectEvent) {
        match event {
            CollectEvent::Progress { request, loaded } => match &mut self.modal {
                Some(Modal::Collect(Popup::Archive(ArchivePopup {
                    stage:
                        ArchiveStage::Running {
                            request: asked,
                            loaded: shown,
                        },
                    ..
                })))
                | Some(Modal::Collect(Popup::CatchUp(CatchUpPopup {
                    stage:
                        CatchUpStage::Collecting {
                            request: asked,
                            loaded: shown,
                        },
                    ..
                }))) if *asked == request => *shown = loaded,
                _ => {}
            },
            CollectEvent::Archived { request, result } => self.on_archived(request, result),
            CollectEvent::Unread { request, result } => self.on_unread_text(request, result),
            CollectEvent::Gallery {
                request,
                found,
                gone,
                looked: _,
            } => self.on_gallery_found(request, found, &gone),
            CollectEvent::GalleryDone {
                request,
                end,
                memory,
            } => self.on_gallery_done(request, end, memory),
        }
    }

    /// Esc, or a click on Cancel or Close: what runs for the popup is given up, and
    /// the popup goes.
    pub(super) fn close_collect(&mut self) {
        let Some(Modal::Collect(popup)) = self.modal.take() else {
            return;
        };
        match popup {
            Popup::Archive(ArchivePopup {
                stage: ArchiveStage::Running { .. },
                ..
            }) => {
                self.send_matrix(MatrixCmd::Collect(CollectCmd::Cancel));
                // Its answer, should it be on its way already, is of no archive
                // that is waited for (a file that was written is still told).
                self.collect.archive = None;
                self.show_toast("The archive was given up");
            }
            Popup::CatchUp(CatchUpPopup {
                stage: CatchUpStage::Collecting { .. },
                ..
            }) => self.send_matrix(MatrixCmd::Collect(CollectCmd::Cancel)),
            Popup::CatchUp(CatchUpPopup {
                stage: CatchUpStage::Summarising { .. },
                ..
            }) => self.stop_summary(),
            Popup::Archive(_) | Popup::CatchUp(_) => {}
        }
    }

    pub(super) fn on_collect_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let Some(Modal::Collect(popup)) = &mut self.modal else {
            return;
        };
        match popup {
            Popup::Archive(popup) => match (&popup.stage, code) {
                (ArchiveStage::Asking, KeyCode::Enter) => self.start_archive(),
                (ArchiveStage::Done { .. } | ArchiveStage::Failed(_), KeyCode::Enter) => {
                    self.close_collect();
                }
                _ => {}
            },
            Popup::CatchUp(popup) => {
                if popup.lines.key(code, mods) {
                    return;
                }
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Enter =>
                    {
                        #[warn(clippy::wildcard_enum_match_arm)]
                        match popup.stage {
                            CatchUpStage::Asking { .. } => self.confirm_catch_up(),
                            CatchUpStage::Collecting { .. } | CatchUpStage::Summarising { .. } => {}
                            CatchUpStage::Done { .. }
                            | CatchUpStage::Nothing
                            | CatchUpStage::NothingInNewest
                            | CatchUpStage::Failed { .. } => self.close_collect(),
                        }
                    }
                    KeyCode::Char('c') if plain => self.copy_summary(),
                    _ => {}
                }
            }
        }
    }

    /// A click in the popup: on a row of the "how far back" list, or on a button.
    pub(super) fn collect_click(&mut self, what: u8) {
        let Some(Modal::Collect(popup)) = &mut self.modal else {
            return;
        };
        match (popup, what) {
            (_, CLICK_CLOSE) => self.close_collect(),
            (Popup::Archive(popup), CLICK_GO) => match popup.stage {
                ArchiveStage::Asking => self.start_archive(),
                ArchiveStage::Running { .. }
                | ArchiveStage::Done { .. }
                | ArchiveStage::Failed(_) => self.close_collect(),
            },
            (Popup::Archive(popup), row)
                if popup.stage == ArchiveStage::Asking
                    && usize::from(row) < popup.spans().len() =>
            {
                popup.selected = usize::from(row);
            }
            (Popup::CatchUp(_), CLICK_GO) => self.confirm_catch_up(),
            (Popup::CatchUp(_), CLICK_COPY) => self.copy_summary(),
            _ => {}
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(CollectState {
    requests,
    summary_setting,
    command,
    start,
    running,
    archive,
    gallery,
});

#[cfg(test)]
mod tests;
