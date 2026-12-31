//! An answer about the user's disk has come ([`App::on_fs_reply`]). It goes to the one who asked,
//! if it is still wanted. For the picture of a profile or a room, and for a file that was dropped
//! on a window, that is found out here; the others look themselves.

use std::path::PathBuf;

use super::answer::{FsReply, FsReplyKind};
use super::question::{DropFileTarget, PathFieldTarget};
use super::unanswered::FsFailureKind;
use crate::app::App;
use crate::modal::Modal;
use crate::time::Instant;
use crate::upload::Completion;

impl App {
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
}

#[cfg(test)]
mod tests;
