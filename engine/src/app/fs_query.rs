//! Cancellable background filesystem queries issued by [`App`] so slow or hung mounts
//! (NFS, SSHFS, FUSE) never freeze the terminal UI event loop (`A4-9`, `S-8`).
//!
//! When [`App::set_async_fs_queries`] is enabled (live terminal shell), queries are queued
//! via [`App::take_fs_queries`] and executed on dedicated detached `std::thread`s capped
//! globally by [`crate::shell::terminal::fs_runner::FsRunner`] (never on Tokio's blocking
//! pool, so a stale NFS mount cannot starve SQLite, `$EDITOR`, or runtime shutdown).
//! Replies return through [`App::on_fs_reply`], where stale ID/generation/snapshot replies
//! are dropped silently; pending queries expire after [`FS_QUERY_TIMEOUT`] with a visible
//! busy state beforehand and a truthful error on timeout.
//!
//! When async mode is disabled (headless unit tests and the browser), [`App::dispatch_fs_query`]
//! runs the exact same [`FsQuery::run`] + [`App::on_fs_reply`] pipeline inline so every test
//! exercises the identical reply path.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use super::App;
use crate::action::Pane;
use crate::devices::KeysStage;
use crate::format::Outgoing;
use crate::manage::SettingSubview;
use crate::modal::Modal;
use crate::model::Attachment;
use crate::time::Instant;
use crate::upload::{self, Chosen, Completion};

/// Maximum time the UI waits for a quick filesystem check (stat, directory completion,
/// dropped-path check) before abandoning the pending slot and showing a truthful error.
pub const FS_QUERY_TIMEOUT: Duration = Duration::from_secs(2);

/// Longer bound for [`FsQueryKind::AvatarPrepare`] once the file is open: reading the
/// picture's start (`upload::AVATAR_SNIFF_BYTES`, 64 KiB). That is the rate the Matrix
/// worker asks of the same share when it reads the whole picture to send it (one 64 KiB
/// chunk every 30 s), so a share slow enough to fail here would fail there too. A slow
/// read on a file that opened marks nothing as hung: the share answers.
pub const AVATAR_PREPARE_TIMEOUT: Duration = Duration::from_secs(30);

/// Scope key identifying a room or thread's attachment list (`(room_id, thread_root)`).
pub(super) type AttachScope = (String, Option<String>);

/// Coalescing lane for [`FsQuery`] in the terminal shell's detached-thread runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(
    target_family = "wasm",
    expect(
        dead_code,
        reason = "the browser runs FsQuery inline without the terminal thread runner"
    )
)]
pub enum FsKindKey {
    UploadComplete,
    UploadCommand,
    SendAttachmentsCheck,
    DefaultExportPath,
    ExportStat,
    ImportStat,
    PathFieldComplete,
    AvatarPrepare,
    DropSingleFile,
    PastePaths,
    CheckSavedFile,
}

impl FsKindKey {
    /// Initial time after which a running thread on this lane is considered hung
    /// (for `AvatarPrepare`, covers open/stat; once the file is open and its start is
    /// read, the runner switches the lane to [`AVATAR_PREPARE_TIMEOUT`]).
    #[cfg(not(target_family = "wasm"))]
    pub const fn timeout(self) -> Duration {
        let _ = self;
        FS_QUERY_TIMEOUT
    }
}

/// Which modal single-file path input requested Tab completion or avatar validation (`S-8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PathFieldTarget {
    OwnAvatar,
    RoomPicture,
}

/// Which modal field received a terminal paste that looks like a file path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DropFileTarget {
    OwnProfile,
    RoomPicture,
    KeysImport,
}

/// Result of stating an import key file path on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    target_family = "wasm",
    expect(dead_code, reason = "the browser has no local key files to stat")
)]
pub(super) enum ImportStatOutcome {
    File,
    Dir,
    NotFile,
    Missing,
}

/// One filesystem query queued for off-thread execution.
pub struct FsQuery {
    pub id: u64,
    pub(super) kind: FsQueryKind,
}

/// Hand-written: never expose file paths, directories, or typed arguments in `Debug`.
impl fmt::Debug for FsQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FsQuery")
            .field("id", &self.id)
            .field("kind", &self.kind.label())
            .finish()
    }
}

pub(super) enum FsQueryKind {
    UploadComplete {
        command: String,
        argument: String,
        composer_snapshot: String,
    },
    UploadCommand {
        argument: String,
        composer_snapshot: String,
        scope: AttachScope,
    },
    SendAttachmentsCheck {
        paths: Vec<PathBuf>,
    },
    DefaultExportPath {
        download_dir: PathBuf,
        date: String,
    },
    ExportStat {
        path: PathBuf,
    },
    ImportStat {
        path: PathBuf,
    },
    PathFieldComplete {
        target: PathFieldTarget,
        current: String,
    },
    AvatarPrepare {
        target: PathFieldTarget,
        raw: String,
        limit: Option<u64>,
    },
    DropSingleFile {
        target: DropFileTarget,
        full_text: String,
        first_line: String,
    },
    PastePaths {
        text: String,
        first_line: String,
    },
    CheckSavedFile {
        path: PathBuf,
    },
}

impl FsQueryKind {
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
            Self::DropSingleFile { .. } => "DropSingleFile",
            Self::PastePaths { .. } => "PastePaths",
            Self::CheckSavedFile { .. } => "CheckSavedFile",
        }
    }

    #[cfg_attr(
        target_family = "wasm",
        expect(dead_code, reason = "only used by the native detached-thread runner")
    )]
    const fn kind_key(&self) -> FsKindKey {
        match self {
            Self::UploadComplete { .. } => FsKindKey::UploadComplete,
            Self::UploadCommand { .. } => FsKindKey::UploadCommand,
            Self::SendAttachmentsCheck { .. } => FsKindKey::SendAttachmentsCheck,
            Self::DefaultExportPath { .. } => FsKindKey::DefaultExportPath,
            Self::ExportStat { .. } => FsKindKey::ExportStat,
            Self::ImportStat { .. } => FsKindKey::ImportStat,
            Self::PathFieldComplete { .. } => FsKindKey::PathFieldComplete,
            Self::AvatarPrepare { .. } => FsKindKey::AvatarPrepare,
            Self::DropSingleFile { .. } => FsKindKey::DropSingleFile,
            Self::PastePaths { .. } => FsKindKey::PastePaths,
            Self::CheckSavedFile { .. } => FsKindKey::CheckSavedFile,
        }
    }
}

/// Result returned from a background filesystem thread to [`App::on_fs_reply`].
pub struct FsReply {
    pub id: u64,
    pub(super) kind: FsReplyKind,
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

pub(super) enum FsReplyKind {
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

impl FsQuery {
    /// A Tab completion of `/upload`'s `argument`, for the runner's tests.
    #[cfg(all(test, not(target_family = "wasm")))]
    pub(crate) fn upload_complete_for_test(id: u64, argument: &str) -> Self {
        Self {
            id,
            kind: FsQueryKind::UploadComplete {
                command: "/upload".to_owned(),
                argument: argument.to_owned(),
                composer_snapshot: String::new(),
            },
        }
    }

    /// Coalescing lane key for the terminal shell's detached-thread runner.
    #[cfg(not(target_family = "wasm"))]
    pub fn kind_key(&self) -> FsKindKey {
        self.kind.kind_key()
    }

    /// Pure syntactic extraction of the disk paths this query will touch, without issuing
    /// any filesystem calls (used by `FsRunner` to key hung mounts/folders across kinds).
    #[cfg(not(target_family = "wasm"))]
    pub fn target_paths(&self) -> Vec<PathBuf> {
        match &self.kind {
            FsQueryKind::UploadComplete { argument, .. } => {
                vec![upload::candidate_complete_dir(argument)]
            }
            FsQueryKind::UploadCommand { argument, .. } => {
                upload::candidate_command_paths(argument)
            }
            FsQueryKind::SendAttachmentsCheck { paths } => paths.clone(),
            FsQueryKind::DefaultExportPath { download_dir, .. } => vec![download_dir.clone()],
            FsQueryKind::ExportStat { path }
            | FsQueryKind::ImportStat { path }
            | FsQueryKind::CheckSavedFile { path } => vec![path.clone()],
            FsQueryKind::PathFieldComplete { current, .. } => {
                vec![upload::candidate_complete_dir(current)]
            }
            FsQueryKind::AvatarPrepare { raw, .. } => upload::candidate_command_paths(raw),
            FsQueryKind::DropSingleFile { full_text, .. } => {
                upload::candidate_dropped_paths(full_text)
            }
            FsQueryKind::PastePaths { text, .. } => upload::candidate_dropped_paths(text),
        }
    }

    /// Executes the filesystem query synchronously. Called on a detached OS thread by the
    /// terminal shell, or inline in headless unit tests and the browser.
    pub fn run(self) -> FsReply {
        self.run_with_progress(|| {})
    }

    /// Executes the filesystem query synchronously, invoking `on_avatar_decoding` once an
    /// `AvatarPrepare` query has finished open/stat and entered image decoding.
    pub fn run_with_progress(self, on_avatar_decoding: impl FnOnce()) -> FsReply {
        self.run_with_hooks(|_| on_avatar_decoding(), &|_| {}, &|_| true)
    }

    /// Executes the filesystem query synchronously, invoking `on_touch_path` right before
    /// touching each path on disk (so a detached-thread runner knows which exact folder or
    /// mount a multi-path query hung on) and `on_avatar_decoding` with the file that
    /// opened once `AvatarPrepare` finishes open/stat and begins image decoding. Tab
    /// completion asks `may_follow` before it follows a link instead, and lists a link it
    /// may not follow as a plain name. `on_touch_path` may unwind (a runner ends a query
    /// that would go where a look already hangs that way), so it is called with no lock
    /// held, outside any `catch_unwind`, on the query's own thread, never a scoped one.
    pub fn run_with_hooks(
        self,
        on_avatar_decoding: impl FnOnce(&std::path::Path),
        on_touch_path: &dyn Fn(&std::path::Path),
        may_follow: &dyn Fn(&std::path::Path) -> bool,
    ) -> FsReply {
        let id = self.id;
        let kind = match self.kind {
            FsQueryKind::UploadComplete {
                command,
                argument,
                composer_snapshot,
            } => {
                #[cfg(not(target_family = "wasm"))]
                on_touch_path(&upload::candidate_complete_dir(&argument));
                FsReplyKind::UploadComplete {
                    command,
                    composer_snapshot,
                    completion: upload::complete(&argument, may_follow),
                }
            }
            FsQueryKind::UploadCommand {
                argument,
                composer_snapshot,
                scope,
            } => FsReplyKind::UploadCommand {
                composer_snapshot,
                scope,
                result: upload::command_files_with_hook(&argument, on_touch_path),
            },
            FsQueryKind::SendAttachmentsCheck { paths } => FsReplyKind::SendAttachmentsCheck {
                results: paths
                    .iter()
                    .map(|path| {
                        on_touch_path(path);
                        upload::check(path)
                    })
                    .collect(),
            },
            FsQueryKind::DefaultExportPath { download_dir, date } => {
                on_touch_path(&download_dir);
                #[cfg(not(target_family = "wasm"))]
                let taken = |path: &std::path::Path| std::fs::symlink_metadata(path).is_ok();
                #[cfg(target_family = "wasm")]
                let taken = |_: &std::path::Path| false;
                let path = crate::devices::default_export_path(&download_dir, &date, taken);
                FsReplyKind::DefaultExportPath { path }
            }
            FsQueryKind::ExportStat { path } => {
                on_touch_path(&path);
                #[cfg(not(target_family = "wasm"))]
                let (is_dir, exists) = (path.is_dir(), std::fs::symlink_metadata(&path).is_ok());
                #[cfg(target_family = "wasm")]
                let (is_dir, exists) = {
                    let _ = &path;
                    (false, false)
                };
                FsReplyKind::ExportStat { is_dir, exists }
            }
            FsQueryKind::ImportStat { path } => {
                on_touch_path(&path);
                #[cfg(not(target_family = "wasm"))]
                let outcome = match std::fs::metadata(&path) {
                    Ok(meta) if meta.is_file() => ImportStatOutcome::File,
                    Ok(meta) if meta.is_dir() => ImportStatOutcome::Dir,
                    Ok(_) => ImportStatOutcome::NotFile,
                    Err(_) => ImportStatOutcome::Missing,
                };
                #[cfg(target_family = "wasm")]
                let outcome = {
                    let _ = &path;
                    ImportStatOutcome::File
                };
                FsReplyKind::ImportStat { outcome }
            }
            FsQueryKind::PathFieldComplete { target, current } => {
                #[cfg(not(target_family = "wasm"))]
                on_touch_path(&upload::candidate_complete_dir(&current));
                let completion = upload::complete(&current, may_follow);
                FsReplyKind::PathFieldComplete {
                    target,
                    current,
                    completion,
                }
            }
            FsQueryKind::AvatarPrepare { target, raw, limit } => FsReplyKind::AvatarPrepare {
                target,
                result: super::validate_avatar_path_with_hooks(
                    &raw,
                    limit,
                    on_avatar_decoding,
                    on_touch_path,
                ),
                raw,
            },
            FsQueryKind::DropSingleFile {
                target,
                full_text,
                first_line,
            } => {
                let result = match upload::dropped_files_with_hook(&full_text, on_touch_path) {
                    None => Ok(None),
                    Some(paths) if paths.len() > 1 => Err("Drop one image file."),
                    Some(mut paths) => Ok(paths.pop()),
                };
                FsReplyKind::DropSingleFile {
                    target,
                    first_line,
                    result,
                }
            }
            FsQueryKind::PastePaths { text, first_line } => {
                let dropped = upload::dropped_files_with_hook(&text, on_touch_path).map(|paths| {
                    paths
                        .iter()
                        .map(|path| {
                            on_touch_path(path);
                            upload::check(path)
                        })
                        .collect()
                });
                FsReplyKind::PastePaths {
                    text,
                    first_line,
                    dropped,
                }
            }
            FsQueryKind::CheckSavedFile { path } => {
                on_touch_path(&path);
                #[cfg(not(target_family = "wasm"))]
                let exists = path.exists();
                #[cfg(target_family = "wasm")]
                let exists = {
                    let _ = &path;
                    false
                };
                FsReplyKind::CheckSavedFile { exists }
            }
        };
        FsReply { id, kind }
    }
}

pub(super) struct PendingUploadComplete {
    pub id: u64,
    pub started_at: Instant,
    pub snapshot: String,
}

pub(super) struct PendingUploadCommand {
    pub id: u64,
    pub started_at: Instant,
    pub composer_snapshot: String,
    pub scope: AttachScope,
}

/// Pending attachment-send state held while `Source::Path` files are re-statted off-thread.
pub(super) struct PendingSendAttachments {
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

pub(super) struct PendingDefaultExport {
    pub id: u64,
    pub started_at: Instant,
    pub modal_gen: u64,
}

pub(super) struct PendingKeysStat {
    pub id: u64,
    pub started_at: Instant,
    pub modal_gen: u64,
    pub path: PathBuf,
}

pub(super) struct PendingPathComplete {
    pub id: u64,
    pub started_at: Instant,
    pub modal_gen: u64,
    pub target: PathFieldTarget,
    pub current: String,
}

pub(super) struct PendingAvatarPrepare {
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
    fn deadline(&self) -> Instant {
        match self.decoding_since {
            Some(since) => since + AVATAR_PREPARE_TIMEOUT,
            None => self.started_at + FS_QUERY_TIMEOUT,
        }
    }
}

pub(super) struct PendingDropFile {
    pub id: u64,
    pub started_at: Instant,
    pub modal_gen: u64,
    pub target: DropFileTarget,
    pub focus: usize,
    pub field_snapshot: String,
}

pub(super) struct PendingPastePaths {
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

pub(super) struct PendingSavedFile {
    pub id: u64,
    pub started_at: Instant,
    pub path: PathBuf,
    pub file: Attachment,
    pub again: String,
}

/// In-flight query IDs and outbox owned by [`App`].
#[derive(Default)]
pub(super) struct FsQueryState {
    async_mode: bool,
    next_id: u64,
    outbox: Vec<FsQuery>,
    pub upload_complete: Option<PendingUploadComplete>,
    pub upload_command: Option<PendingUploadCommand>,
    pub pending_send: Option<PendingSendAttachments>,
    pub default_export: Option<PendingDefaultExport>,
    pub export_stat: Option<PendingKeysStat>,
    pub import_stat: Option<PendingKeysStat>,
    pub path_complete: Option<PendingPathComplete>,
    pub avatar_prepare: Option<PendingAvatarPrepare>,
    pub drop_single_file: Option<PendingDropFile>,
    pub paste_paths: Option<PendingPastePaths>,
    pub saved_file: Option<PendingSavedFile>,
}

/// Hand-written: never print paths, room IDs, or captions in `Debug`.
impl fmt::Debug for FsQueryState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FsQueryState")
            .field("async_mode", &self.async_mode)
            .field("outbox", &self.outbox.len())
            .field("upload_complete", &self.upload_complete.is_some())
            .field("upload_command", &self.upload_command.is_some())
            .field("pending_send", &self.pending_send.is_some())
            .field("default_export", &self.default_export.is_some())
            .field("export_stat", &self.export_stat.is_some())
            .field("import_stat", &self.import_stat.is_some())
            .field("path_complete", &self.path_complete.is_some())
            .field("avatar_prepare", &self.avatar_prepare.is_some())
            .field("drop_single_file", &self.drop_single_file.is_some())
            .field("paste_paths", &self.paste_paths.is_some())
            .field("saved_file", &self.saved_file.is_some())
            .finish()
    }
}

impl FsQueryState {
    pub fn alloc_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn drop_single_file_is(&self, target: DropFileTarget) -> bool {
        self.drop_single_file
            .as_ref()
            .is_some_and(|pending| pending.target == target)
    }

    pub fn clear_keys(&mut self) {
        self.default_export = None;
        self.export_stat = None;
        self.import_stat = None;
        if self.drop_single_file_is(DropFileTarget::KeysImport) {
            self.drop_single_file = None;
        }
    }

    pub fn clear_avatar_and_drops(&mut self) {
        self.path_complete = None;
        self.avatar_prepare = None;
        if self
            .drop_single_file
            .as_ref()
            .is_some_and(|p| p.target != DropFileTarget::KeysImport)
        {
            self.drop_single_file = None;
        }
    }

    pub fn clear_modal(&mut self) {
        self.clear_keys();
        self.clear_avatar_and_drops();
        self.drop_single_file = None;
    }

    pub fn clear_all(&mut self) {
        let Self {
            outbox,
            upload_complete,
            upload_command,
            pending_send,
            default_export,
            export_stat,
            import_stat,
            path_complete,
            avatar_prepare,
            drop_single_file,
            paste_paths,
            saved_file,
            // How the shell answers, and the count, which goes on.
            async_mode: _,
            next_id: _,
        } = self;
        outbox.clear();
        *upload_complete = None;
        *upload_command = None;
        *pending_send = None;
        *default_export = None;
        *export_stat = None;
        *import_stat = None;
        *path_complete = None;
        *avatar_prepare = None;
        *drop_single_file = None;
        *paste_paths = None;
        *saved_file = None;
    }

    pub fn earliest_deadline(&self) -> Option<Instant> {
        let deadlines = [
            self.upload_complete
                .as_ref()
                .map(|p| p.started_at + FS_QUERY_TIMEOUT),
            self.upload_command
                .as_ref()
                .map(|p| p.started_at + FS_QUERY_TIMEOUT),
            self.pending_send
                .as_ref()
                .map(|p| p.started_at + FS_QUERY_TIMEOUT),
            self.default_export
                .as_ref()
                .map(|p| p.started_at + FS_QUERY_TIMEOUT),
            self.export_stat
                .as_ref()
                .map(|p| p.started_at + FS_QUERY_TIMEOUT),
            self.import_stat
                .as_ref()
                .map(|p| p.started_at + FS_QUERY_TIMEOUT),
            self.path_complete
                .as_ref()
                .map(|p| p.started_at + FS_QUERY_TIMEOUT),
            self.avatar_prepare
                .as_ref()
                .map(PendingAvatarPrepare::deadline),
            self.drop_single_file
                .as_ref()
                .map(|p| p.started_at + FS_QUERY_TIMEOUT),
            self.paste_paths
                .as_ref()
                .map(|p| p.started_at + FS_QUERY_TIMEOUT),
            self.saved_file
                .as_ref()
                .map(|p| p.started_at + FS_QUERY_TIMEOUT),
        ];
        deadlines.into_iter().flatten().min()
    }
}

impl App {
    /// Enables non-blocking filesystem queries (set by the native terminal shell so a hung
    /// NFS/SSHFS mount never freezes the UI thread).
    pub fn set_async_fs_queries(&mut self, enabled: bool) {
        self.fs_queries.async_mode = enabled;
    }

    /// Drains pending filesystem queries to run on the terminal shell's detached threads.
    pub fn take_fs_queries(&mut self) -> Vec<FsQuery> {
        std::mem::take(&mut self.fs_queries.outbox)
    }

    /// Earliest timeout deadline among all pending background filesystem queries.
    pub fn fs_query_deadline(&self) -> Option<Instant> {
        self.fs_queries.earliest_deadline()
    }

    /// Visible status-bar hint while a non-modal background filesystem query is pending.
    pub(crate) fn fs_busy_hint(&self) -> Option<&'static str> {
        if self.fs_queries.pending_send.is_some() {
            Some("Checking attached files…")
        } else if self.fs_queries.upload_command.is_some() {
            Some("Checking file…")
        } else if self.fs_queries.upload_complete.is_some() {
            Some("Looking…")
        } else if self.fs_queries.paste_paths.is_some() {
            Some("Checking pasted path…")
        } else if self.fs_queries.saved_file.is_some() {
            Some("Checking saved file…")
        } else {
            None
        }
    }

    /// Whether the Keys popup is currently waiting on a background filesystem check.
    pub(crate) fn keys_fs_checking_default_export(&self) -> bool {
        self.fs_queries.default_export.is_some()
    }

    /// Whether the Keys Export form is waiting on a background path stat check.
    pub(crate) fn keys_fs_checking_export(&self) -> bool {
        self.fs_queries.export_stat.is_some()
    }

    /// Whether the Keys Import form is waiting on a background file stat check.
    pub(crate) fn keys_fs_checking_import(&self) -> bool {
        self.fs_queries.import_stat.is_some()
    }

    /// Whether the Keys Import form is waiting on a dropped-path lookup.
    pub(crate) fn keys_fs_checking_import_drop(&self) -> bool {
        self.fs_queries
            .drop_single_file_is(DropFileTarget::KeysImport)
    }

    pub(super) fn dispatch_fs_query(&mut self, query: FsQuery) {
        if self.fs_queries.async_mode {
            self.fs_queries.outbox.push(query);
            self.dirty = true;
        } else {
            let reply = query.run();
            self.on_fs_reply(reply);
        }
    }

    /// Expires any background filesystem query that has outlived [`FS_QUERY_TIMEOUT`] and
    /// surfaces a truthful error so hung network mounts never leave a frozen-looking UI.
    pub fn tick_fs_queries(&mut self) {
        self.tick_fs_queries_at(Instant::now());
    }

    pub(super) fn tick_fs_queries_at(&mut self, now: Instant) {
        let expired = |started: Instant| now.saturating_duration_since(started) >= FS_QUERY_TIMEOUT;

        if self
            .fs_queries
            .upload_complete
            .as_ref()
            .is_some_and(|p| expired(p.started_at))
            && let Some(pending) = self.fs_queries.upload_complete.take()
        {
            if self.composer.text() == pending.snapshot {
                self.show_toast("That folder does not answer (a network mount?)");
            }
            self.dirty = true;
        }
        if self
            .fs_queries
            .upload_command
            .as_ref()
            .is_some_and(|p| expired(p.started_at))
            && let Some(pending) = self.fs_queries.upload_command.take()
        {
            if self.composer.text() == pending.composer_snapshot
                && self.attach_scope().as_ref() == Some(&pending.scope)
            {
                self.show_toast("That folder does not answer (a network mount?)");
            }
            self.dirty = true;
        }
        if self
            .fs_queries
            .pending_send
            .as_ref()
            .is_some_and(|p| expired(p.started_at))
            && self.fs_queries.pending_send.take().is_some()
        {
            self.show_toast("The disk with these files does not answer");
            self.dirty = true;
        }
        if self
            .fs_queries
            .default_export
            .as_ref()
            .is_some_and(|p| expired(p.started_at))
            && let Some(pending) = self.fs_queries.default_export.take()
        {
            if self.modal_gen == pending.modal_gen && matches!(self.modal, Some(Modal::Keys(_))) {
                self.show_toast("The download folder does not answer (a network mount?)");
            }
            self.dirty = true;
        }
        if self
            .fs_queries
            .export_stat
            .as_ref()
            .is_some_and(|p| expired(p.started_at))
            && let Some(pending) = self.fs_queries.export_stat.take()
        {
            if self.modal_gen == pending.modal_gen
                && let Some(Modal::Keys(popup)) = &mut self.modal
                && let KeysStage::Export(form) = &mut popup.stage
            {
                form.error = Some("That folder does not answer (a network mount?).".to_owned());
            }
            self.dirty = true;
        }
        if self
            .fs_queries
            .import_stat
            .as_ref()
            .is_some_and(|p| expired(p.started_at))
            && let Some(pending) = self.fs_queries.import_stat.take()
        {
            if self.modal_gen == pending.modal_gen
                && let Some(Modal::Keys(popup)) = &mut self.modal
                && let KeysStage::Import(form) = &mut popup.stage
            {
                form.error =
                    Some("The disk with that file does not answer (a network mount?).".to_owned());
            }
            self.dirty = true;
        }
        if self
            .fs_queries
            .path_complete
            .as_ref()
            .is_some_and(|p| expired(p.started_at))
            && let Some(pending) = self.fs_queries.path_complete.take()
        {
            self.report_path_field_error(
                pending.modal_gen,
                pending.target,
                "That folder does not answer (a network mount?).",
            );
            self.dirty = true;
        }
        if self
            .fs_queries
            .avatar_prepare
            .as_ref()
            .is_some_and(|p| now >= p.deadline())
            && let Some(pending) = self.fs_queries.avatar_prepare.take()
        {
            let msg = if pending.decoding_since.is_some() {
                "Reading that picture is too slow."
            } else {
                "That folder does not answer (a network mount?)."
            };
            self.report_avatar_prepare_error(pending.modal_gen, pending.target, msg);
            self.dirty = true;
        }
        if self
            .fs_queries
            .drop_single_file
            .as_ref()
            .is_some_and(|p| expired(p.started_at))
            && let Some(pending) = self.fs_queries.drop_single_file.take()
        {
            self.report_drop_file_error(
                pending.modal_gen,
                pending.target,
                "That path did not answer (a network mount?).",
            );
            self.dirty = true;
        }
        if self
            .fs_queries
            .paste_paths
            .as_ref()
            .is_some_and(|p| expired(p.started_at))
            && self.fs_queries.paste_paths.take().is_some()
        {
            // Keep the pasted text that was inserted immediately and explain why it stayed text.
            self.show_toast("Could not check the dropped file; kept as text");
            self.dirty = true;
        }
        if self
            .fs_queries
            .saved_file
            .as_ref()
            .is_some_and(|p| expired(p.started_at))
            && self.fs_queries.saved_file.take().is_some()
        {
            self.show_toast("The download folder does not answer (a network mount?)");
            self.dirty = true;
        }
    }

    /// Delivers a completed background filesystem query reply, dropping stale replies
    /// whose generation/ID no longer matches the active composer or modal state.
    pub fn on_fs_reply(&mut self, reply: FsReply) {
        match reply.kind {
            FsReplyKind::UploadComplete {
                command,
                composer_snapshot,
                completion,
            } => self.finish_upload_complete(reply.id, &command, &composer_snapshot, completion),
            FsReplyKind::UploadCommand {
                composer_snapshot,
                scope,
                result,
            } => self.finish_upload_command(reply.id, &composer_snapshot, &scope, result),
            FsReplyKind::SendAttachmentsCheck { results } => {
                self.finish_send_attachments_check(reply.id, results);
            }
            FsReplyKind::DefaultExportPath { path } => {
                self.finish_default_export_path(reply.id, &path);
            }
            FsReplyKind::ExportStat { is_dir, exists } => {
                self.finish_export_stat(reply.id, is_dir, exists);
            }
            FsReplyKind::ImportStat { outcome } => {
                self.finish_import_stat(reply.id, outcome);
            }
            FsReplyKind::PathFieldComplete {
                target,
                current,
                completion,
            } => self.finish_path_field_complete(reply.id, target, &current, completion),
            FsReplyKind::AvatarPrepare {
                target,
                raw,
                result,
            } => self.finish_avatar_prepare(reply.id, target, &raw, result),
            FsReplyKind::AvatarDecoding => self.on_avatar_decoding(reply.id),
            FsReplyKind::DropSingleFile {
                target,
                first_line,
                result,
            } => self.finish_drop_single_file(reply.id, target, &first_line, result),
            FsReplyKind::PastePaths {
                text,
                first_line,
                dropped,
            } => self.finish_paste_paths(reply.id, &text, &first_line, dropped),
            FsReplyKind::CheckSavedFile { exists } => {
                self.finish_check_saved_file(reply.id, exists);
            }
            FsReplyKind::Failed => self.handle_failed_fs_query(reply.id, FsFailureKind::Failed),
            FsReplyKind::Hung => self.handle_failed_fs_query(reply.id, FsFailureKind::Hung),
            FsReplyKind::Busy => self.handle_failed_fs_query(reply.id, FsFailureKind::Busy),
            FsReplyKind::StillReading => {
                self.handle_failed_fs_query(reply.id, FsFailureKind::StillReading);
            }
        }
    }

    fn finish_path_field_complete(
        &mut self,
        id: u64,
        target: PathFieldTarget,
        current: &str,
        completion: Option<Completion>,
    ) {
        let Some(pending) = self.fs_queries.path_complete.as_ref() else {
            return;
        };
        if pending.id != id || pending.target != target || pending.current != current {
            return;
        }
        let Some(pending) = self.fs_queries.path_complete.take() else {
            return;
        };
        if self.modal_gen != pending.modal_gen {
            return;
        }
        match target {
            PathFieldTarget::OwnAvatar => {
                self.finish_own_avatar_complete(current, completion);
            }
            PathFieldTarget::RoomPicture => {
                self.finish_room_avatar_complete(current, completion);
            }
        }
        self.dirty = true;
    }

    fn on_avatar_decoding(&mut self, id: u64) {
        let Some(pending) = self.fs_queries.avatar_prepare.as_mut() else {
            return;
        };
        if pending.id != id {
            return;
        }
        let modal_gen = pending.modal_gen;
        let target = pending.target;
        pending.decoding_since = Some(Instant::now());
        if self.modal_gen != modal_gen {
            return;
        }
        match target {
            PathFieldTarget::OwnAvatar => {
                if let Some(Modal::OwnProfile(form)) = &mut self.modal {
                    form.busy = Some("Reading picture…");
                }
            }
            PathFieldTarget::RoomPicture => {
                if let Some(Modal::RoomInfo(info)) = &mut self.modal {
                    info.busy = Some("Reading picture…");
                }
            }
        }
        self.dirty = true;
    }

    fn finish_avatar_prepare(
        &mut self,
        id: u64,
        target: PathFieldTarget,
        raw: &str,
        result: Result<PathBuf, String>,
    ) {
        let Some(pending) = self.fs_queries.avatar_prepare.as_ref() else {
            return;
        };
        if pending.id != id || pending.target != target || pending.raw != raw {
            return;
        }
        let Some(pending) = self.fs_queries.avatar_prepare.take() else {
            return;
        };
        if self.modal_gen != pending.modal_gen {
            return;
        }
        match target {
            PathFieldTarget::OwnAvatar => self.finish_own_avatar_prepare(result),
            PathFieldTarget::RoomPicture => {
                if let Some(room_id) = pending.room_id {
                    self.finish_room_avatar_prepare(room_id, result);
                }
            }
        }
        self.dirty = true;
    }

    fn finish_drop_single_file(
        &mut self,
        id: u64,
        target: DropFileTarget,
        first_line: &str,
        result: Result<Option<PathBuf>, &'static str>,
    ) {
        let Some(pending) = self.fs_queries.drop_single_file.as_ref() else {
            return;
        };
        if pending.id != id || pending.target != target {
            return;
        }
        let Some(pending) = self.fs_queries.drop_single_file.take() else {
            return;
        };
        if self.modal_gen != pending.modal_gen {
            return;
        }
        match target {
            DropFileTarget::OwnProfile => self.finish_own_profile_drop(
                pending.focus,
                &pending.field_snapshot,
                first_line,
                result,
            ),
            DropFileTarget::RoomPicture => self.finish_room_picture_drop(
                pending.focus,
                &pending.field_snapshot,
                first_line,
                result,
            ),
            DropFileTarget::KeysImport => self.finish_keys_import_drop(
                pending.focus,
                &pending.field_snapshot,
                first_line,
                result,
            ),
        }
        self.dirty = true;
    }

    fn report_path_field_error(&mut self, modal_gen: u64, target: PathFieldTarget, message: &str) {
        if self.modal_gen != modal_gen {
            return;
        }
        match target {
            PathFieldTarget::OwnAvatar => {
                if let Some(Modal::OwnProfile(form)) = &mut self.modal {
                    form.notice = None;
                    form.error = Some(message.to_owned());
                }
            }
            PathFieldTarget::RoomPicture => {
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && let Some(SettingSubview::Picture { error, notice, .. }) =
                        info.on_top.page_mut()
                {
                    *notice = None;
                    *error = Some(message.to_owned());
                }
            }
        }
    }

    fn report_avatar_prepare_error(
        &mut self,
        modal_gen: u64,
        target: PathFieldTarget,
        message: &str,
    ) {
        if self.modal_gen != modal_gen {
            return;
        }
        match target {
            PathFieldTarget::OwnAvatar => {
                if let Some(Modal::OwnProfile(form)) = &mut self.modal
                    && form.pending.is_none()
                {
                    form.busy = None;
                    form.error = Some(message.to_owned());
                }
            }
            PathFieldTarget::RoomPicture => {
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.pending.is_none()
                {
                    info.busy = None;
                    if let Some(SettingSubview::Picture { error, notice, .. }) =
                        info.on_top.page_mut()
                    {
                        *notice = None;
                        *error = Some(message.to_owned());
                    }
                }
            }
        }
    }

    fn report_drop_file_error(&mut self, modal_gen: u64, target: DropFileTarget, message: &str) {
        if self.modal_gen != modal_gen {
            return;
        }
        match target {
            DropFileTarget::OwnProfile => {
                if let Some(Modal::OwnProfile(form)) = &mut self.modal {
                    form.notice = None;
                    form.error = Some(message.to_owned());
                }
            }
            DropFileTarget::RoomPicture => {
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && let Some(SettingSubview::Picture { error, notice, .. }) =
                        info.on_top.page_mut()
                {
                    *notice = None;
                    *error = Some(message.to_owned());
                }
            }
            DropFileTarget::KeysImport => {
                if let Some(Modal::Keys(popup)) = &mut self.modal
                    && let KeysStage::Import(form) = &mut popup.stage
                {
                    form.error = Some(message.to_owned());
                }
            }
        }
    }

    fn handle_failed_fs_query(&mut self, id: u64, kind: FsFailureKind) {
        const HUNG_TOAST: &str = "Still waiting on that folder (a network mount?)";
        const HUNG_MODAL: &str = "Still waiting on that folder (a network mount?).";
        const BUSY_TOAST: &str = "All disk checks are busy with slow folders; try again or restart";
        const BUSY_MODAL: &str =
            "All disk checks are busy with slow folders; try again or restart.";
        const READING_TOAST: &str = "Still reading that file; try again later or restart";
        const READING_MODAL: &str = "Still reading that file; try again later or restart.";

        let msg_toast = |fallback: &'static str| match kind {
            FsFailureKind::Failed => fallback,
            FsFailureKind::Hung => HUNG_TOAST,
            FsFailureKind::Busy => BUSY_TOAST,
            FsFailureKind::StillReading => READING_TOAST,
        };
        let msg_modal = |fallback: &'static str| match kind {
            FsFailureKind::Failed => fallback,
            FsFailureKind::Hung => HUNG_MODAL,
            FsFailureKind::Busy => BUSY_MODAL,
            FsFailureKind::StillReading => READING_MODAL,
        };

        if self
            .fs_queries
            .upload_complete
            .as_ref()
            .is_some_and(|p| p.id == id)
        {
            self.fs_queries.upload_complete = None;
            if kind != FsFailureKind::Failed {
                self.show_toast(msg_toast("Could not check that folder"));
            }
            self.dirty = true;
        }
        if self
            .fs_queries
            .upload_command
            .as_ref()
            .is_some_and(|p| p.id == id)
        {
            self.fs_queries.upload_command = None;
            self.show_toast(msg_toast("Could not inspect that file"));
            self.dirty = true;
        }
        if self
            .fs_queries
            .pending_send
            .as_ref()
            .is_some_and(|pending| pending.id == id)
        {
            self.fs_queries.pending_send = None;
            self.show_toast(msg_toast("Could not check the attached files"));
            self.dirty = true;
        }
        if self
            .fs_queries
            .default_export
            .as_ref()
            .is_some_and(|p| p.id == id)
        {
            self.fs_queries.default_export = None;
            self.show_toast(msg_toast("Could not check the download folder"));
            self.dirty = true;
        }
        if self
            .fs_queries
            .export_stat
            .as_ref()
            .is_some_and(|p| p.id == id)
            && let Some(pending) = self.fs_queries.export_stat.take()
        {
            if self.modal_gen == pending.modal_gen
                && let Some(Modal::Keys(popup)) = &mut self.modal
                && let KeysStage::Export(form) = &mut popup.stage
            {
                form.error = Some(msg_modal("Could not check the export path.").to_owned());
            } else {
                self.show_toast(msg_toast("Could not check the export path"));
            }
            self.dirty = true;
        }
        if self
            .fs_queries
            .import_stat
            .as_ref()
            .is_some_and(|p| p.id == id)
            && let Some(pending) = self.fs_queries.import_stat.take()
        {
            if self.modal_gen == pending.modal_gen
                && let Some(Modal::Keys(popup)) = &mut self.modal
                && let KeysStage::Import(form) = &mut popup.stage
            {
                form.error = Some(msg_modal("Could not check the import file.").to_owned());
            } else {
                self.show_toast(msg_toast("Could not check the import file"));
            }
            self.dirty = true;
        }
        if self
            .fs_queries
            .path_complete
            .as_ref()
            .is_some_and(|p| p.id == id)
            && let Some(pending) = self.fs_queries.path_complete.take()
        {
            self.report_path_field_error(
                pending.modal_gen,
                pending.target,
                msg_modal("Could not check that folder."),
            );
            self.dirty = true;
        }
        if self
            .fs_queries
            .avatar_prepare
            .as_ref()
            .is_some_and(|p| p.id == id)
            && let Some(pending) = self.fs_queries.avatar_prepare.take()
        {
            self.report_avatar_prepare_error(
                pending.modal_gen,
                pending.target,
                msg_modal("Could not inspect that picture."),
            );
            self.dirty = true;
        }
        if self
            .fs_queries
            .drop_single_file
            .as_ref()
            .is_some_and(|p| p.id == id)
            && let Some(pending) = self.fs_queries.drop_single_file.take()
        {
            self.report_drop_file_error(
                pending.modal_gen,
                pending.target,
                msg_modal("Could not inspect that path."),
            );
            self.dirty = true;
        }
        if self
            .fs_queries
            .paste_paths
            .as_ref()
            .is_some_and(|p| p.id == id)
        {
            // Keep the pasted text that was inserted immediately and explain why it stayed text.
            self.fs_queries.paste_paths = None;
            if kind != FsFailureKind::Failed {
                self.show_toast("Could not check the dropped file; kept as text");
            }
            self.dirty = true;
        }
        if self
            .fs_queries
            .saved_file
            .as_ref()
            .is_some_and(|p| p.id == id)
        {
            self.fs_queries.saved_file = None;
            self.show_toast(msg_toast("Could not check the saved file"));
            self.dirty = true;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FsFailureKind {
    Failed,
    Hung,
    Busy,
    StillReading,
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(FsQueryState {
    async_mode,
    next_id,
    outbox,
    upload_complete,
    upload_command,
    pending_send,
    default_export,
    export_stat,
    import_stat,
    path_complete,
    avatar_prepare,
    drop_single_file,
    paste_paths,
    saved_file,
});

#[cfg(test)]
mod tests;
