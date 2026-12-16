//! Cancellable background filesystem queries issued by [`App`] so slow or hung mounts
//! (NFS, SSHFS, FUSE) never freeze the terminal UI event loop (`A4-9`, `S-8`).
//!
//! When [`App::set_async_fs_queries`] is enabled (live terminal shell), queries are queued
//! via [`App::take_fs_queries`] and executed on `tokio::task::spawn_blocking`, returning
//! replies through [`App::on_fs_reply`] where stale generation/ID replies are dropped
//! silently. When disabled (headless unit tests), [`App::dispatch_fs_query`] runs the exact
//! same [`FsQuery::run`] + [`App::on_fs_reply`] pipeline inline so every test exercises the
//! identical reply path.

use std::fmt;
use std::path::PathBuf;

use super::App;
use crate::format::Outgoing;
use crate::upload::{self, Chosen, Completion};

/// Scope key identifying a room or thread's attachment list (`(room_id, thread_root)`).
pub(super) type AttachScope = (String, Option<String>);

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

/// One filesystem query queued for off-thread execution on `spawn_blocking`.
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
        }
    }
}

/// Result returned from `spawn_blocking` to [`App::on_fs_reply`].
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
    /// Blocking worker panicked before producing a result; clears any matching pending slot.
    #[cfg_attr(
        target_family = "wasm",
        expect(
            dead_code,
            reason = "only constructed by native spawn_blocking panic fallback"
        )
    )]
    Failed,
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
            Self::Failed => "Failed",
        }
    }
}

impl FsReply {
    /// Fallback reply sent by the shell if the `spawn_blocking` task panics.
    #[cfg(not(target_family = "wasm"))]
    pub fn failed(id: u64) -> Self {
        Self {
            id,
            kind: FsReplyKind::Failed,
        }
    }
}

impl FsQuery {
    /// Executes the filesystem query synchronously. Called inside `spawn_blocking` by the
    /// terminal shell, or inline in headless unit tests.
    pub fn run(self) -> FsReply {
        let id = self.id;
        let kind = match self.kind {
            FsQueryKind::UploadComplete {
                command,
                argument,
                composer_snapshot,
            } => FsReplyKind::UploadComplete {
                command,
                composer_snapshot,
                completion: upload::complete(&argument),
            },
            FsQueryKind::UploadCommand {
                argument,
                composer_snapshot,
                scope,
            } => FsReplyKind::UploadCommand {
                composer_snapshot,
                scope,
                result: upload::command_files(&argument),
            },
            FsQueryKind::SendAttachmentsCheck { paths } => FsReplyKind::SendAttachmentsCheck {
                results: paths.iter().map(|path| upload::check(path)).collect(),
            },
            FsQueryKind::DefaultExportPath { download_dir, date } => {
                #[cfg(not(target_family = "wasm"))]
                let taken = |path: &std::path::Path| std::fs::symlink_metadata(path).is_ok();
                #[cfg(target_family = "wasm")]
                let taken = |_: &std::path::Path| false;
                let path = crate::devices::default_export_path(&download_dir, &date, taken);
                FsReplyKind::DefaultExportPath { path }
            }
            FsQueryKind::ExportStat { path } => {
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
        };
        FsReply { id, kind }
    }
}

/// Pending attachment-send state held while `Source::Path` files are re-statted off-thread.
pub(super) struct PendingSendAttachments {
    pub id: u64,
    pub room_id: String,
    pub scope: AttachScope,
    pub files: Vec<Chosen>,
    pub text: String,
    pub caption: Option<Outgoing>,
    pub reply_to: Option<String>,
}

/// In-flight query IDs and outbox owned by [`App`].
#[derive(Default)]
pub(super) struct FsQueryState {
    async_mode: bool,
    next_id: u64,
    outbox: Vec<FsQuery>,
    pub upload_complete_id: Option<u64>,
    pub upload_command_id: Option<u64>,
    pub pending_send: Option<PendingSendAttachments>,
    pub default_export_id: Option<u64>,
    pub export_stat: Option<(u64, PathBuf)>,
    pub import_stat: Option<(u64, PathBuf)>,
}

/// Hand-written: never print paths, room IDs, or captions in `Debug`.
impl fmt::Debug for FsQueryState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FsQueryState")
            .field("async_mode", &self.async_mode)
            .field("outbox", &self.outbox.len())
            .field("upload_complete", &self.upload_complete_id.is_some())
            .field("upload_command", &self.upload_command_id.is_some())
            .field("pending_send", &self.pending_send.is_some())
            .field("default_export", &self.default_export_id.is_some())
            .field("export_stat", &self.export_stat.is_some())
            .field("import_stat", &self.import_stat.is_some())
            .finish()
    }
}

impl FsQueryState {
    pub fn alloc_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn clear_keys(&mut self) {
        self.default_export_id = None;
        self.export_stat = None;
        self.import_stat = None;
    }

    pub fn clear_all(&mut self) {
        self.outbox.clear();
        self.upload_complete_id = None;
        self.upload_command_id = None;
        self.pending_send = None;
        self.clear_keys();
    }
}

impl App {
    /// Enables non-blocking filesystem queries (set by the native terminal shell so a hung
    /// NFS/SSHFS mount never freezes the UI thread).
    pub fn set_async_fs_queries(&mut self, enabled: bool) {
        self.fs_queries.async_mode = enabled;
    }

    /// Drains pending filesystem queries to execute on `tokio::task::spawn_blocking`.
    pub fn take_fs_queries(&mut self) -> Vec<FsQuery> {
        std::mem::take(&mut self.fs_queries.outbox)
    }

    pub(super) fn dispatch_fs_query(&mut self, query: FsQuery) {
        if self.fs_queries.async_mode {
            self.fs_queries.outbox.push(query);
        } else {
            let reply = query.run();
            self.on_fs_reply(reply);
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
            FsReplyKind::Failed => self.handle_failed_fs_query(reply.id),
        }
    }

    fn handle_failed_fs_query(&mut self, id: u64) {
        if self.fs_queries.upload_complete_id == Some(id) {
            self.fs_queries.upload_complete_id = None;
        }
        if self.fs_queries.upload_command_id == Some(id) {
            self.fs_queries.upload_command_id = None;
            self.show_toast("Could not inspect that file");
        }
        if self
            .fs_queries
            .pending_send
            .as_ref()
            .is_some_and(|pending| pending.id == id)
        {
            self.fs_queries.pending_send = None;
            self.show_toast("Could not check the attached files");
        }
        if self.fs_queries.default_export_id == Some(id) {
            self.fs_queries.default_export_id = None;
            self.show_toast("Could not check the download folder");
        }
        if self
            .fs_queries
            .export_stat
            .as_ref()
            .is_some_and(|(qid, _)| *qid == id)
        {
            self.fs_queries.export_stat = None;
            self.show_toast("Could not check the export path");
        }
        if self
            .fs_queries
            .import_stat
            .as_ref()
            .is_some_and(|(qid, _)| *qid == id)
        {
            self.fs_queries.import_stat = None;
            self.show_toast("Could not check the import file");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::devices::KeysStage;
    use crate::input::{KeyCode, KeyModifiers};
    use crate::matrix::{
        DevicesCmd, MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary,
    };
    use crate::modal::Modal;

    fn live_app() -> (App, tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) {
        let (handle, cmds) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.set_async_fs_queries(true);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
            id: "!a:x".to_owned(),
            name: "Room A".to_owned(),
            category: RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: true,
            call_participants: 0,
            lineage: Default::default(),
        }]));
        (app, cmds)
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-fs-query-{label}-{}-{}",
            std::process::id(),
            crate::time::Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// With `async_fs_queries` enabled, `/upload` Tab completion, `/upload <file>` Enter,
    /// and `send_attachments` queue `FsQuery` work off the UI thread and drop stale replies
    /// if the user keeps typing before a reply returns (`A4-9`, `S-8`).
    #[tokio::test]
    async fn upload_completion_command_and_send_run_off_ui_thread_and_drop_stale_replies() {
        let dir = temp_dir("upload");
        let file_path = dir.join("notes.txt");
        std::fs::write(&file_path, b"hello attachment").unwrap();

        let (mut app, mut cmds) = live_app();
        while cmds.try_recv().is_ok() {}

        // 1. Tab completion emits FsQuery without mutating composer synchronously.
        let prefix = format!("/upload {}/not", dir.display());
        app.composer.set_text(&prefix);
        assert!(app.attach_key(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(
            app.composer.text(),
            prefix,
            "must not complete synchronously"
        );
        let queries = app.take_fs_queries();
        assert_eq!(queries.len(), 1);
        let stale_query = queries.into_iter().next().unwrap();

        // User keeps typing before the completion returns -> stale reply is dropped!
        let edited = format!("/upload {}/other", dir.display());
        app.composer.set_text(&edited);
        let stale_reply = tokio::task::spawn_blocking(move || stale_query.run())
            .await
            .unwrap();
        app.on_fs_reply(stale_reply);
        assert_eq!(
            app.composer.text(),
            edited,
            "stale completion reply must be dropped after user kept typing"
        );

        // Fresh Tab completion on unmodified composer applies cleanly.
        app.composer.set_text(&prefix);
        assert!(app.attach_key(KeyCode::Tab, KeyModifiers::NONE));
        let query = app.take_fs_queries().into_iter().next().unwrap();
        let reply = tokio::task::spawn_blocking(move || query.run())
            .await
            .unwrap();
        app.on_fs_reply(reply);
        assert!(
            app.composer.text().ends_with("notes.txt"),
            "fresh completion reply must complete path, got {:?}",
            app.composer.text()
        );

        // 2. Enter on `/upload <path>` queues UploadCommand off-thread and attaches on reply.
        assert!(app.upload_command());
        assert!(
            app.attachments().is_empty(),
            "upload_command must not stat synchronously when async_fs_queries is on"
        );
        let query = app.take_fs_queries().into_iter().next().unwrap();
        let reply = tokio::task::spawn_blocking(move || query.run())
            .await
            .unwrap();
        app.on_fs_reply(reply);
        assert_eq!(app.attachments().len(), 1);

        // 3. Sending attached path file queues SendAttachmentsCheck off-thread and sends on reply.
        assert!(app.send_attachments());
        assert!(
            cmds.try_recv().is_err(),
            "send_attachments must wait for off-thread stat reply before sending"
        );
        let query = app.take_fs_queries().into_iter().next().unwrap();
        let reply = tokio::task::spawn_blocking(move || query.run())
            .await
            .unwrap();
        app.on_fs_reply(reply);
        let mut sent = false;
        while let Ok(cmd) = cmds.try_recv() {
            if matches!(cmd, MatrixCmd::SendFiles { .. }) {
                sent = true;
            }
        }
        assert!(
            sent,
            "SendFiles must fire once SendAttachmentsCheck succeeds"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Key export/import filesystem stat checks queue `FsQuery` work off-thread and drop
    /// stale replies if the user closes or edits the Keys modal before the stat returns.
    #[tokio::test]
    async fn keys_export_and_import_stat_checks_run_off_ui_thread_and_drop_stale_replies() {
        let dir = temp_dir("keys");
        let existing_file = dir.join("backup.txt");
        std::fs::write(&existing_file, b"key data").unwrap();

        let (mut app, mut cmds) = live_app();
        app.download_dir = dir.to_string_lossy().into_owned();
        app.open_modal(Modal::Keys(Box::default()));
        while cmds.try_recv().is_ok() {}

        // 1. Entering Export stage queues DefaultExportPath off-thread.
        app.keys_click(crate::devices::Click::Export);
        assert!(
            matches!(
                &app.modal,
                Some(Modal::Keys(p)) if matches!(p.stage, KeysStage::Status)
            ),
            "Keys modal must stay in Status until DefaultExportPath reply arrives"
        );
        let q1 = app.take_fs_queries().into_iter().next().unwrap();
        let r1 = tokio::task::spawn_blocking(move || q1.run()).await.unwrap();
        app.on_fs_reply(r1);
        assert!(matches!(
            &app.modal,
            Some(Modal::Keys(p)) if matches!(p.stage, KeysStage::Export(_))
        ));

        // 2. Submitting export queues ExportStat; cancelling before reply drops stale reply.
        if let Some(Modal::Keys(p)) = &mut app.modal
            && let KeysStage::Export(form) = &mut p.stage
        {
            form.path = crate::lineedit::LineEdit::from(
                dir.join("new-export.txt").to_string_lossy().into_owned(),
            );
            form.passphrase.insert("correct-horse-battery");
            form.again.insert("correct-horse-battery");
        }
        app.keys_click(crate::devices::Click::Confirm);
        assert!(cmds.try_recv().is_err());
        let stale_export = app.take_fs_queries().into_iter().next().unwrap();
        app.keys_click(crate::devices::Click::Cancel);
        let stale_reply = tokio::task::spawn_blocking(move || stale_export.run())
            .await
            .unwrap();
        app.on_fs_reply(stale_reply);
        assert!(
            cmds.try_recv().is_err(),
            "stale ExportStat reply after Cancel must not dispatch ExportKeys"
        );

        // 3. Submitting import on an existing file runs ImportStat off-thread then sends ImportKeys.
        app.keys_click(crate::devices::Click::Import);
        if let Some(Modal::Keys(p)) = &mut app.modal
            && let KeysStage::Import(form) = &mut p.stage
        {
            form.path =
                crate::lineedit::LineEdit::from(existing_file.to_string_lossy().into_owned());
            form.passphrase.insert("passphrase");
        }
        app.keys_click(crate::devices::Click::Confirm);
        assert!(cmds.try_recv().is_err());
        let q_import = app.take_fs_queries().into_iter().next().unwrap();
        let r_import = tokio::task::spawn_blocking(move || q_import.run())
            .await
            .unwrap();
        app.on_fs_reply(r_import);
        let mut imported = false;
        while let Ok(cmd) = cmds.try_recv() {
            if matches!(cmd, MatrixCmd::Devices(DevicesCmd::ImportKeys { .. })) {
                imported = true;
            }
        }
        assert!(
            imported,
            "ImportKeys must fire after ImportStat confirms regular file"
        );

        // 4. Privacy check: Debug output of FsQueryState never prints paths or room IDs.
        let dbg = format!("{:?}", app.fs_queries);
        assert!(
            !dbg.contains("backup.txt"),
            "FsQueryState Debug leaked filename: {dbg}"
        );
        assert!(
            !dbg.contains("!a:x"),
            "FsQueryState Debug leaked room ID: {dbg}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
