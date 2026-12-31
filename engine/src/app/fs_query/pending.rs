//! What the app remembers of each question about the user's disk until its answer is there: which
//! one it was (`id`), since when it waits, and what the answer is for. The window, the room or the
//! text of that moment is among it: if it is another one by the time the answer comes, the answer
//! is not used.

use std::path::PathBuf;

use super::question::{DropFileTarget, PathFieldTarget};
use super::{AVATAR_PREPARE_TIMEOUT, AttachScope, FS_QUERY_TIMEOUT};
use crate::action::Pane;
use crate::format::Outgoing;
use crate::model::Attachment;
use crate::time::Instant;
use crate::upload::Chosen;

pub(in crate::app) struct PendingUploadComplete {
    pub id: u64,
    pub started_at: Instant,
    pub snapshot: String,
}

pub(in crate::app) struct PendingUploadCommand {
    pub id: u64,
    pub started_at: Instant,
    pub composer_snapshot: String,
    pub scope: AttachScope,
}

/// Pending attachment-send state held while `Source::Path` files are re-statted off-thread.
pub(in crate::app) struct PendingSendAttachments {
    pub id: u64,
    pub started_at: Instant,
    pub scope: AttachScope,
    pub files: Vec<Chosen>,
    pub text: String,
    pub caption: Option<Outgoing>,
    pub reply_to: Option<String>,
    /// Exact composer text at Enter: if edited while the check ran, abort send.
    pub composer_snapshot: String,
    /// Whether the composer was in `ComposeMode::Edit` at Enter.
    pub compose_edit: bool,
    /// Event ID of the reply target at Enter: compared by event ID rather
    /// than `ComposeMode::Reply(index)` so back-pagination shifting indices does not abort
    /// a valid send.
    pub reply_target_event_id: Option<String>,
}

pub(in crate::app) struct PendingDefaultExport {
    pub id: u64,
    pub started_at: Instant,
    pub modal_gen: u64,
}

pub(in crate::app) struct PendingKeysStat {
    pub id: u64,
    pub started_at: Instant,
    pub modal_gen: u64,
    pub path: PathBuf,
}

pub(in crate::app) struct PendingPathComplete {
    pub id: u64,
    pub started_at: Instant,
    pub modal_gen: u64,
    pub target: PathFieldTarget,
    pub current: String,
}

pub(in crate::app) struct PendingAvatarPrepare {
    pub id: u64,
    pub started_at: Instant,
    /// Set once open/stat succeeds and the picture's start is being read (switching the
    /// timeout from 2 s to `AVATAR_PREPARE_TIMEOUT`).
    pub decoding_since: Option<Instant>,
    pub modal_gen: u64,
    pub target: PathFieldTarget,
    pub room_id: Option<String>,
    pub raw: String,
}

impl PendingAvatarPrepare {
    pub(super) fn deadline(&self) -> Instant {
        match self.decoding_since {
            Some(since) => since + AVATAR_PREPARE_TIMEOUT,
            None => self.started_at + FS_QUERY_TIMEOUT,
        }
    }
}

pub(in crate::app) struct PendingDropFile {
    pub id: u64,
    pub started_at: Instant,
    pub modal_gen: u64,
    pub target: DropFileTarget,
    pub focus: usize,
    pub field_snapshot: String,
}

pub(in crate::app) struct PendingPastePaths {
    pub id: u64,
    pub started_at: Instant,
    pub focus: Pane,
    pub scope: Option<AttachScope>,
    /// Composer or sidebar-filter text immediately BEFORE the paste was inserted.
    pub pre_paste_text: String,
    /// Composer or sidebar-filter text immediately AFTER the paste was inserted.
    pub expected_after_paste: String,
    /// Exact text inserted (fallback suffix check if earlier text was edited).
    pub inserted_text: String,
    /// Sidebar cursor before paste, restored if a sidebar-focused drop becomes attachments.
    pub pre_paste_sidebar_cursor: usize,
}

pub(in crate::app) struct PendingSavedFile {
    pub id: u64,
    pub started_at: Instant,
    pub path: PathBuf,
    pub file: Attachment,
    pub again: String,
}
