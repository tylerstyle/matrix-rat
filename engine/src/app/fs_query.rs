//! What the app asks about the user's disk: is this path a file, how does it go on, is it still
//! there.
//!
//! The app never waits for the disk itself, as a path may lie on a network share that is gone, and
//! the whole window would stand still. Where something has to be known, the app remembers what it
//! is for (one of the `Pending..` in [`FsQueryState`]) and hands over a question
//! ([`App::dispatch_fs_query`]). The answer comes back through [`App::on_fs_reply`]. By then the
//! user may have typed on or closed the window: an answer that nobody waits for any more is
//! dropped. If none comes within [`FS_QUERY_TIMEOUT`], the question is given up, and the user is
//! told so where they still wait for it. (A picture for a profile or a room has longer, once its
//! file is open and being read.)
//!
//! In the terminal the shell takes the questions ([`App::take_fs_queries`]) and answers them on
//! threads of their own (`shell/terminal/fs_runner.rs`; why not on Tokio's, and in which order to
//! read all this, is said in `user_fs.rs`). It asks for this with [`App::set_async_fs_queries`].
//! Without that, in the browser and in most tests, a question is answered at once, on the spot, and
//! its answer goes the same way.
//!
//! | File | Holds |
//! |---|---|
//! | `fs_query/question.rs` | what can be asked ([`FsQuery`]), and how it is answered; read it next |
//! | `fs_query/answer.rs` | what can come back (`FsReply`) |
//! | `fs_query/pending.rs` | what is remembered of each question until its answer is there |
//! | `fs_query/answered.rs` | an answer came: whether it is still wanted, and who gets it |
//! | `fs_query/unanswered.rs` | none came in time, or the question was refused: what the user is told |
//!
//! The windows and fields that ask have their own part in this: they put the question, and finish
//! what they began once they are given the answer (`finish_..`, in the files of the attachments,
//! the keys, the profile, the room, and the files that were saved).

mod answer;
mod answered;
mod pending;
mod question;
mod unanswered;

use std::fmt;
use std::time::Duration;

use super::App;
use crate::time::Instant;

#[cfg(not(target_family = "wasm"))]
pub use answer::FsReply;
pub(super) use answer::ImportStatOutcome;
pub(super) use pending::{
    PendingAvatarPrepare, PendingDefaultExport, PendingDropFile, PendingKeysStat,
    PendingPastePaths, PendingPathComplete, PendingSavedFile, PendingSendAttachments,
    PendingUploadCommand, PendingUploadComplete,
};
#[cfg(not(target_family = "wasm"))]
pub use question::FsKindKey;
pub use question::FsQuery;
pub(super) use question::{DropFileTarget, FsQueryKind, PathFieldTarget};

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
