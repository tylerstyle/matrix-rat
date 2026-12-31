//! A question about the user's disk got no answer: none came in time ([`App::tick_fs_queries`]), or
//! the terminal's runner sent it back ([`FsFailureKind`]). Each kind of question is given up here.
//! Who still waits for it is told so: in the window if it was asked there, else in a toast. Who has
//! typed on or closed the window since then is mostly told nothing; each kind decides that for
//! itself, as it matters for some and not for others.

use super::FS_QUERY_TIMEOUT;
use super::question::{DropFileTarget, PathFieldTarget};
use crate::app::App;
use crate::devices::KeysStage;
use crate::manage::SettingSubview;
use crate::modal::Modal;
use crate::time::Instant;

impl App {
    /// Expires any background filesystem query that has outlived [`FS_QUERY_TIMEOUT`] and
    /// surfaces a truthful error so hung network mounts never leave a frozen-looking UI.
    pub fn tick_fs_queries(&mut self) {
        self.tick_fs_queries_at(Instant::now());
    }

    pub(in crate::app) fn tick_fs_queries_at(&mut self, now: Instant) {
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

    pub(super) fn handle_failed_fs_query(&mut self, id: u64, kind: FsFailureKind) {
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
pub(super) enum FsFailureKind {
    Failed,
    Hung,
    Busy,
    StillReading,
}

#[cfg(test)]
mod tests;
