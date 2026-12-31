//! What comes back for a question about the user's disk ([`FsReply`]). Most kinds of answer belong
//! to one kind of question and bring along what was asked, so that the app can tell whether it
//! still wants to know. The others come from the terminal's runner: a picture's file is open and is
//! being read now, or the question was not answered at all.

use std::fmt;
use std::path::PathBuf;

use super::AttachScope;
use super::question::{DropFileTarget, PathFieldTarget};
use crate::upload::{Chosen, Completion};

/// Result of stating an import key file path on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    target_family = "wasm",
    expect(dead_code, reason = "the browser has no local key files to stat")
)]
pub(in crate::app) enum ImportStatOutcome {
    File,
    Dir,
    NotFile,
    Missing,
}

/// Result returned from a background filesystem thread to [`App::on_fs_reply`].
///
/// [`App::on_fs_reply`]: crate::app::App::on_fs_reply
pub struct FsReply {
    pub id: u64,
    pub(in crate::app) kind: FsReplyKind,
}

/// Hand-written: never expose file paths, filenames, or error details containing paths.
impl fmt::Debug for FsReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FsReply")
            .field("id", &self.id)
            .field("kind", &self.kind.label())
            .finish()
    }
}

pub(in crate::app) enum FsReplyKind {
    UploadComplete {
        command: String,
        composer_snapshot: String,
        completion: Option<Completion>,
    },
    UploadCommand {
        composer_snapshot: String,
        scope: AttachScope,
        result: Result<Vec<Chosen>, String>,
    },
    SendAttachmentsCheck {
        results: Vec<Result<Chosen, String>>,
    },
    DefaultExportPath {
        path: PathBuf,
    },
    ExportStat {
        is_dir: bool,
        exists: bool,
    },
    ImportStat {
        outcome: ImportStatOutcome,
    },
    PathFieldComplete {
        target: PathFieldTarget,
        current: String,
        completion: Option<Completion>,
    },
    AvatarPrepare {
        target: PathFieldTarget,
        raw: String,
        result: Result<PathBuf, String>,
    },
    /// Sent once an `AvatarPrepare` query finished open/stat on disk and began reading the
    /// picture's start, switching the UI from `"Checking picture…"` (2 s) to
    /// `"Reading picture…"` (`AVATAR_PREPARE_TIMEOUT`, 30 s).
    #[cfg_attr(
        target_family = "wasm",
        expect(
            dead_code,
            reason = "only constructed by native detached-thread progress updates"
        )
    )]
    AvatarDecoding,
    DropSingleFile {
        target: DropFileTarget,
        first_line: String,
        result: Result<Option<PathBuf>, &'static str>,
    },
    PastePaths {
        text: String,
        first_line: String,
        dropped: Option<Vec<Result<Chosen, String>>>,
    },
    CheckSavedFile {
        exists: bool,
    },
    /// Background thread panicked or could not be spawned; clears any matching pending slot.
    #[cfg_attr(
        target_family = "wasm",
        expect(
            dead_code,
            reason = "only constructed by native detached-thread panic fallback"
        )
    )]
    Failed,
    /// This query's lane already has an earlier thread hung past its timeout.
    #[cfg_attr(
        target_family = "wasm",
        expect(
            dead_code,
            reason = "only constructed by native detached-thread hung-lane fallback"
        )
    )]
    Hung,
    /// All detached filesystem threads are currently occupied by distinct slow queries.
    #[cfg_attr(
        target_family = "wasm",
        expect(
            dead_code,
            reason = "only constructed by native detached-thread saturation fallback"
        )
    )]
    Busy,
    /// The file is still being read by an earlier query of this kind, whose file opened
    /// (an avatar's): it is not read a second time beside it.
    #[cfg_attr(
        target_family = "wasm",
        expect(
            dead_code,
            reason = "only constructed by the native detached-thread runner"
        )
    )]
    StillReading,
}

impl FsReplyKind {
    const fn label(&self) -> &'static str {
        match self {
            Self::UploadComplete { .. } => "UploadComplete",
            Self::UploadCommand { .. } => "UploadCommand",
            Self::SendAttachmentsCheck { .. } => "SendAttachmentsCheck",
            Self::DefaultExportPath { .. } => "DefaultExportPath",
            Self::ExportStat { .. } => "ExportStat",
            Self::ImportStat { .. } => "ImportStat",
            Self::PathFieldComplete { .. } => "PathFieldComplete",
            Self::AvatarPrepare { .. } => "AvatarPrepare",
            Self::AvatarDecoding => "AvatarDecoding",
            Self::DropSingleFile { .. } => "DropSingleFile",
            Self::PastePaths { .. } => "PastePaths",
            Self::CheckSavedFile { .. } => "CheckSavedFile",
            Self::Failed => "Failed",
            Self::Hung => "Hung",
            Self::Busy => "Busy",
            Self::StillReading => "StillReading",
        }
    }
}

impl FsReply {
    /// Progress reply sent once an avatar file opened/statted cleanly and image decode began.
    #[cfg(not(target_family = "wasm"))]
    pub fn avatar_decoding(id: u64) -> Self {
        Self {
            id,
            kind: FsReplyKind::AvatarDecoding,
        }
    }

    /// Fallback reply sent by the shell if the background thread panics or cannot spawn.
    #[cfg(not(target_family = "wasm"))]
    pub fn failed(id: u64) -> Self {
        Self {
            id,
            kind: FsReplyKind::Failed,
        }
    }

    /// Immediate reply sent by the shell when this kind's single thread is already hung
    /// past its timeout, so one dead folder never claims extra global slots.
    #[cfg(not(target_family = "wasm"))]
    pub fn hung(id: u64) -> Self {
        Self {
            id,
            kind: FsReplyKind::Hung,
        }
    }

    /// Immediate reply sent by the shell when every detached FS thread slot is occupied.
    #[cfg(not(target_family = "wasm"))]
    pub fn busy(id: u64) -> Self {
        Self {
            id,
            kind: FsReplyKind::Busy,
        }
    }

    /// Immediate reply sent by the shell when an earlier query of this kind still reads
    /// the same file after it opened, so a file whose read hangs holds one slot only.
    #[cfg(not(target_family = "wasm"))]
    pub fn still_reading(id: u64) -> Self {
        Self {
            id,
            kind: FsReplyKind::StillReading,
        }
    }

    #[cfg(all(test, not(target_family = "wasm")))]
    pub(crate) fn is_still_reading(&self) -> bool {
        matches!(self.kind, FsReplyKind::StillReading)
    }

    #[cfg(all(test, not(target_family = "wasm")))]
    pub(crate) fn is_hung(&self) -> bool {
        matches!(self.kind, FsReplyKind::Hung)
    }

    #[cfg(all(test, not(target_family = "wasm")))]
    pub(crate) fn is_busy(&self) -> bool {
        matches!(self.kind, FsReplyKind::Busy)
    }

    /// The options of a Tab completion's answer, if it is one that found any.
    #[cfg(all(test, not(target_family = "wasm")))]
    pub(crate) fn completion_options(&self) -> Option<&[String]> {
        match &self.kind {
            FsReplyKind::UploadComplete {
                completion: Some(completion),
                ..
            } => Some(&completion.options),
            _ => None,
        }
    }
}
