//! What the app can ask about the user's disk ([`FsQuery`]), one kind for each place that asks, and
//! how it is answered ([`FsQuery::run_with_hooks`]). This is the only part of all this that touches
//! the disk; the terminal runs it on a thread of its own.
//!
//! The terminal's runner has to know two things before it starts: of which kind a question is
//! ([`FsKindKey`]), because of one kind only the newest counts, and which paths it will touch
//! ([`FsQuery::target_paths`]), because one on a share that hangs is not even begun.

use std::fmt;
use std::path::PathBuf;
#[cfg(not(target_family = "wasm"))]
use std::time::Duration;

use super::AttachScope;
#[cfg(not(target_family = "wasm"))]
use super::FS_QUERY_TIMEOUT;
use super::answer::{FsReply, FsReplyKind, ImportStatOutcome};
use crate::upload;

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
    ///
    /// [`AVATAR_PREPARE_TIMEOUT`]: super::AVATAR_PREPARE_TIMEOUT
    #[cfg(not(target_family = "wasm"))]
    pub const fn timeout(self) -> Duration {
        let _ = self;
        FS_QUERY_TIMEOUT
    }
}

/// Which modal single-file path input requested Tab completion or avatar validation (`S-8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum PathFieldTarget {
    OwnAvatar,
    RoomPicture,
}

/// Which modal field received a terminal paste that looks like a file path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum DropFileTarget {
    OwnProfile,
    RoomPicture,
    KeysImport,
}

/// One filesystem query queued for off-thread execution.
pub struct FsQuery {
    pub id: u64,
    pub(in crate::app) kind: FsQueryKind,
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

pub(in crate::app) enum FsQueryKind {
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
                result: crate::app::validate_avatar_path_with_hooks(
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The avatar field's check of a large picture on disk reads its start only (the
    /// worker reads and decodes the whole when it is sent): a picture whose type shows in
    /// its first bytes passes although the rest would not decode, and this thread reads
    /// little more than its first 64 KiB.
    #[test]
    fn the_avatar_field_checks_a_large_picture_by_its_start() {
        // `upload::AVATAR_SNIFF_BYTES`, private to its disk module.
        const SNIFF: u64 = 64 * 1024;
        // How many bytes this thread has read so far; Linux tells it per thread.
        fn read_so_far() -> Option<u64> {
            let io = std::fs::read_to_string("/proc/thread-self/io").ok()?;
            io.lines()
                .find_map(|line| line.strip_prefix("rchar:"))?
                .trim()
                .parse()
                .ok()
        }
        let dir =
            std::env::temp_dir().join(format!("matrix-rat-avatar-by-start-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A picture's start (the PNG signature and its header chunk), then 4 MiB that no
        // decoder reads as its pixels.
        let mut picture = crate::upload::tests::png(64, 48);
        picture.truncate(33);
        picture.resize(4 * 1024 * 1024, 0);
        let path = dir.join("me.png");
        std::fs::write(&path, &picture).unwrap();

        let opened = std::cell::Cell::new(false);
        let before = read_so_far();
        let reply = FsQuery {
            id: 7,
            kind: FsQueryKind::AvatarPrepare {
                target: PathFieldTarget::OwnAvatar,
                raw: path.display().to_string(),
                limit: Some(16 * 1024 * 1024),
            },
        }
        .run_with_hooks(|_| opened.set(true), &|_| {}, &|_| true);
        let after = read_so_far();

        assert!(opened.get());
        match reply.kind {
            FsReplyKind::AvatarPrepare { result, .. } => {
                assert_eq!(result, Ok(path.clone()));
            }
            _ => panic!("expected the avatar check's answer"),
        }
        match before.zip(after) {
            Some((before, after)) => assert!(
                after - before <= SNIFF + 16 * 1024,
                "the check read {} bytes",
                after - before
            ),
            None => eprintln!("skipped the count: without /proc this thread's reads are not told"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
