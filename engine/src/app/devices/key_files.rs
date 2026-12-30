//! Writing the keys of encrypted messages to a file, and reading such a file in: what was typed is
//! checked, the disk is asked off the UI thread (`app/fs_query.rs`), and then the worker does it.

use crate::app::App;
use crate::devices::{ExportForm, KeysStage, check_passphrase, key_file_path};
use crate::matrix::{DevicesCmd, MatrixCmd};
use crate::modal::Modal;
use crate::ui::hit::InputTarget;

impl App {
    pub(in crate::app) fn finish_default_export_path(&mut self, id: u64, path: &std::path::Path) {
        if self
            .fs_queries
            .default_export
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return;
        }
        let Some(pending) = self.fs_queries.default_export.take() else {
            return;
        };
        if self.modal_gen != pending.modal_gen {
            return;
        }
        if let Some(Modal::Keys(popup)) = &mut self.modal
            && matches!(popup.stage, KeysStage::Status)
        {
            popup.stage = KeysStage::Export(ExportForm::new(path));
            self.dirty = true;
        }
    }

    /// Checks what was typed and has the worker write the key file. The passphrase
    /// leaves the form as it is sent.
    pub(super) fn submit_export(&mut self) {
        if self.fs_queries.export_stat.is_some() {
            return;
        }
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let download_dir = self.download_dir();
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let KeysStage::Export(form) = &mut popup.stage else {
            return;
        };
        if form.request.is_some() {
            return;
        }
        if !connected {
            form.error = Some(offline_reason.to_owned());
            return;
        }
        let Some(path) = key_file_path(form.path.as_str(), &download_dir) else {
            form.error = Some("Enter the name of the file to write.".to_owned());
            form.focus = 0;
            return;
        };
        form.error = None;
        let id = self.fs_queries.alloc_id();
        self.fs_queries.export_stat = Some(crate::app::fs_query::PendingKeysStat {
            id,
            started_at: crate::time::Instant::now(),
            modal_gen: self.modal_gen,
            path: path.clone(),
        });
        self.dispatch_fs_query(crate::app::fs_query::FsQuery {
            id,
            kind: crate::app::fs_query::FsQueryKind::ExportStat { path },
        });
    }

    pub(in crate::app) fn finish_export_stat(&mut self, id: u64, is_dir: bool, exists: bool) {
        if self
            .fs_queries
            .export_stat
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return;
        }
        let Some(pending) = self.fs_queries.export_stat.take() else {
            return;
        };
        if self.modal_gen != pending.modal_gen {
            return;
        }
        let expected_path = pending.path;
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let download_dir = self.download_dir();
        let request = self.devices.next_request + 1;
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let KeysStage::Export(form) = &mut popup.stage else {
            return;
        };
        if form.request.is_some() {
            return;
        }
        let Some(path) = key_file_path(form.path.as_str(), &download_dir) else {
            return;
        };
        if path != expected_path {
            return;
        }
        if is_dir {
            form.error = Some("That is a folder. Add the name of the file to write.".to_owned());
            form.focus = 0;
            self.dirty = true;
            return;
        }
        if let Err(problem) = check_passphrase(form.passphrase.as_str(), form.again.as_str()) {
            form.error = Some(problem.to_owned());
            // Back to the field that is wrong: the first one, unless only the
            // repetition differs.
            form.focus =
                if check_passphrase(form.passphrase.as_str(), form.passphrase.as_str()).is_err() {
                    1
                } else {
                    2
                };
            self.dirty = true;
            return;
        }
        // The worker refuses too; this saves typing the passphrase for nothing.
        if exists {
            form.error = Some(
                "A file with that name exists already. Nothing is overwritten: choose \
                 another name."
                    .to_owned(),
            );
            form.focus = 0;
            self.dirty = true;
            return;
        }
        if !connected {
            form.error = Some(offline_reason.to_owned());
            self.dirty = true;
            return;
        }
        let passphrase = form.passphrase.take_secret();
        drop(form.again.take_secret());
        form.request = Some(request);
        form.error = None;
        self.devices.next_request = request;
        self.send_matrix(MatrixCmd::Devices(DevicesCmd::ExportKeys {
            request,
            path,
            passphrase,
        }));
        self.dirty = true;
    }

    pub(super) fn submit_import(&mut self) {
        if self.fs_queries.import_stat.is_some() {
            return;
        }
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let download_dir = self.download_dir();
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let KeysStage::Import(form) = &mut popup.stage else {
            return;
        };
        if form.request.is_some() {
            return;
        }
        if !connected {
            form.error = Some(offline_reason.to_owned());
            return;
        }
        let Some(path) = key_file_path(form.path.as_str(), &download_dir) else {
            form.error = Some("Enter the key file to read (or drop it here).".to_owned());
            form.focus = 0;
            return;
        };
        form.error = None;
        let id = self.fs_queries.alloc_id();
        self.fs_queries.import_stat = Some(crate::app::fs_query::PendingKeysStat {
            id,
            started_at: crate::time::Instant::now(),
            modal_gen: self.modal_gen,
            path: path.clone(),
        });
        self.dispatch_fs_query(crate::app::fs_query::FsQuery {
            id,
            kind: crate::app::fs_query::FsQueryKind::ImportStat { path },
        });
    }

    pub(in crate::app) fn finish_import_stat(
        &mut self,
        id: u64,
        outcome: crate::app::fs_query::ImportStatOutcome,
    ) {
        if self
            .fs_queries
            .import_stat
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return;
        }
        let Some(pending) = self.fs_queries.import_stat.take() else {
            return;
        };
        if self.modal_gen != pending.modal_gen {
            return;
        }
        let expected_path = pending.path;
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let download_dir = self.download_dir();
        let request = self.devices.next_request + 1;
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let KeysStage::Import(form) = &mut popup.stage else {
            return;
        };
        if form.request.is_some() {
            return;
        }
        let Some(path) = key_file_path(form.path.as_str(), &download_dir) else {
            return;
        };
        if path != expected_path {
            return;
        }
        match outcome {
            crate::app::fs_query::ImportStatOutcome::File => {}
            crate::app::fs_query::ImportStatOutcome::Dir => {
                form.error = Some("That is a folder. Name the key file in it.".to_owned());
                form.focus = 0;
                self.dirty = true;
                return;
            }
            crate::app::fs_query::ImportStatOutcome::NotFile => {
                form.error = Some("That is not a file.".to_owned());
                form.focus = 0;
                self.dirty = true;
                return;
            }
            crate::app::fs_query::ImportStatOutcome::Missing => {
                form.error = Some("There is no such file.".to_owned());
                form.focus = 0;
                self.dirty = true;
                return;
            }
        }
        if form.passphrase.is_empty() {
            form.error = Some("Enter the passphrase the file was exported with.".to_owned());
            form.focus = 1;
            self.dirty = true;
            return;
        }
        if !connected {
            form.error = Some(offline_reason.to_owned());
            self.dirty = true;
            return;
        }
        let passphrase = form.passphrase.take_secret();
        form.request = Some(request);
        form.error = None;
        self.devices.next_request = request;
        self.send_matrix(MatrixCmd::Devices(DevicesCmd::ImportKeys {
            request,
            path,
            passphrase,
        }));
        self.dirty = true;
    }

    pub(in crate::app) fn finish_keys_import_drop(
        &mut self,
        focus: usize,
        field_snapshot: &str,
        first_line: &str,
        result: Result<Option<std::path::PathBuf>, &'static str>,
    ) {
        if self.fs_queries.import_stat.is_some() {
            return;
        }
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let KeysStage::Import(form) = &mut popup.stage else {
            return;
        };
        if form.request.is_some() || form.focus != focus || form.path.as_str() != field_snapshot {
            return;
        }
        match result {
            Ok(Some(file)) => {
                form.path.set(crate::files::display(&file));
                form.focus = 1;
                form.error = None;
            }
            Ok(None) | Err(_) => {
                self.edit_line(InputTarget::Devices(0), |field| field.paste(first_line));
            }
        }
    }
}

#[cfg(test)]
mod tests;
