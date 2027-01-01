//! The `/upload` command: a path typed into the composer, with Tab to complete it, while the draft that
//! was there is put aside. In the browser it opens the file picker instead.

use super::Scope;
use crate::action::Pane;
use crate::app::{App, ComposeMode};
use crate::input::{KeyCode, KeyModifiers};
use crate::upload::{self, Chosen};

impl App {
    /// Alt-A and the paperclip: starts an `/upload` command. A draft that is being
    /// written comes back when the file is chosen, as its caption. In the browser: its
    /// file picker, and the draft stays where it is.
    pub(in crate::app) fn begin_attach(&mut self) {
        if !self.can_attach() {
            return;
        }
        let Some(scope) = self.attach_scope() else {
            return;
        };
        self.set_focus(Pane::Composer);
        if self.platform.is_browser() {
            // The system's window for files comes over the page, and a phone's keyboard goes.
            self.writing = false;
            self.pick_files(false, true);
            return;
        }
        if upload::command_argument(self.composer.text()).is_some() {
            return;
        }
        // (Below what waits there already, if anything does.)
        let waits = self.attach.take_stashed(&scope);
        let draft = crate::app::drafts::above(&waits, &self.composer.take());
        if !draft.trim().is_empty() {
            self.attach.stash.insert(scope, draft);
        }
        self.composer.set_text("/upload ");
        // Suggestions for what was put aside are not for this.
        self.complete.close_popup();
    }

    /// The draft that was put aside for an `/upload` command comes back.
    pub(in crate::app) fn restore_draft(&mut self) {
        let draft = self
            .attach_scope()
            .and_then(|scope| self.attach.stash.remove(&scope))
            .unwrap_or_default();
        self.composer.set_text(&draft);
        // Put back, not typed: no typing notice for it.
        self.typing_from = None;
        // As after any other command: a draft may be aside for it too. (Not where it was
        // put aside for the command that is back in the composer.)
        if !crate::app::drafts::starts_with_slash(&draft) {
            self.restore_aside_draft();
        }
    }

    /// Puts back the draft that `/upload` set aside for `scope` (or clears `/upload `),
    /// whether that conversation is still open or waiting in the background.
    pub(in crate::app) fn restore_draft_for(&mut self, scope: &Scope) {
        if self.attach_scope().as_ref() == Some(scope) {
            if upload::command_argument(self.composer.text()).is_some() {
                self.restore_draft();
            }
            return;
        }
        match &scope.1 {
            None => {
                let Some(index) = self.rooms.iter().position(|room| room.id == scope.0) else {
                    return;
                };
                let open = self.open_index();
                let is_upload =
                    upload::command_argument(self.room_draft_mut(index, open)).is_some();
                if is_upload {
                    let restored = self.attach.stash.remove(scope).unwrap_or_default();
                    *self.room_draft_mut(index, open) = restored;
                }
            }
            Some(key) => {
                let stash = &mut self.attach.stash;
                self.threads.replace_draft_if_upload(&scope.0, key, || {
                    stash.remove(scope).unwrap_or_default()
                });
            }
        }
    }

    /// Enter on an `/upload` command: the file joins the waiting ones (nothing is sent
    /// yet) and the draft comes back. False if the composer holds no such command.
    pub(in crate::app) fn upload_command(&mut self) -> bool {
        let text = self.composer.text().to_owned();
        if upload::is_command_with_text_below(&text) {
            self.show_toast("Take the command or the text below it out first");
            return true;
        }
        let Some(argument) = upload::command_argument(&text) else {
            return false;
        };
        if !self.can_attach() {
            return true;
        }
        // No path names a file in the browser: the command asks for its picker.
        if self.platform.is_browser() {
            self.restore_draft();
            self.pick_files(false, true);
            return true;
        }
        let Some(scope) = self.attach_scope() else {
            return true;
        };
        if self
            .fs_queries
            .upload_command
            .as_ref()
            .is_some_and(|pending| pending.composer_snapshot == text && pending.scope == scope)
        {
            return true;
        }
        let id = self.fs_queries.alloc_id();
        self.fs_queries.upload_command = Some(crate::app::fs_query::PendingUploadCommand {
            id,
            started_at: crate::time::Instant::now(),
            composer_snapshot: text.clone(),
            scope: scope.clone(),
        });
        self.dispatch_fs_query(crate::app::fs_query::FsQuery {
            id,
            kind: crate::app::fs_query::FsQueryKind::UploadCommand {
                argument: argument.to_owned(),
                composer_snapshot: text,
                scope,
            },
        });
        true
    }

    pub(in crate::app) fn finish_upload_command(
        &mut self,
        id: u64,
        composer_snapshot: &str,
        scope: &Scope,
        result: Result<Vec<Chosen>, String>,
    ) {
        if self
            .fs_queries
            .upload_command
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return;
        }
        self.fs_queries.upload_command = None;
        if self.composer.text() != composer_snapshot
            || self.attach_scope().as_ref() != Some(scope)
            || !self.can_attach()
        {
            return;
        }
        match result {
            Ok(files) => {
                let wanted = files.len();
                // The command stays for fixing if not all of it could be attached.
                if self.attach_files(files) == wanted {
                    self.restore_draft();
                    // The Enter that ran the command does not send the file, too.
                    self.enter_may_be_down();
                }
            }
            Err(reason) => self.show_toast(reason),
        }
        self.dirty = true;
    }

    /// Keys that mean something else while files are being attached. True if used.
    pub(in crate::app) fn attach_key(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        // The text of a message being edited is never a command.
        if matches!(self.compose_mode, ComposeMode::Edit(_)) {
            return false;
        }
        match (code, mods) {
            (KeyCode::Tab, KeyModifiers::NONE) => self.complete_upload_path(),
            // Backspace in an empty message takes the last file off again, of those that the
            // user can have seen.
            (KeyCode::Backspace, _) if self.composer.is_empty() => {
                let back = self.files_back_unseen().unwrap_or_default();
                let last = self
                    .attachments()
                    .iter()
                    .rposition(|file| !back.contains(&file.source));
                let any = !self.attachments().is_empty();
                if let Some(last) = last {
                    self.remove_attachment(last);
                }
                any
            }
            // Esc gives up an `/upload` command and brings the draft back.
            (KeyCode::Esc, KeyModifiers::NONE)
                if upload::command_argument(self.composer.text()).is_some() =>
            {
                self.restore_draft();
                true
            }
            _ => false,
        }
    }

    /// Tab in an `/upload` command completes the path. False anywhere else, and in the
    /// browser, where no path names a file (the command opens its file picker).
    fn complete_upload_path(&mut self) -> bool {
        if self.platform.is_browser() {
            return false;
        }
        let text = self.composer.text().to_owned();
        let Some(argument) = upload::command_argument(&text) else {
            return false;
        };
        let command = text[..text.len() - argument.len()].to_owned();
        if !command.ends_with(char::is_whitespace) {
            // Only the command's name so far.
            self.composer.set_text(&format!("{command} "));
            return true;
        }
        if self
            .fs_queries
            .upload_complete
            .as_ref()
            .is_some_and(|pending| pending.snapshot == text)
        {
            // Keep the existing in-flight query and its 2 s timeout deadline.
            return true;
        }
        let id = self.fs_queries.alloc_id();
        self.fs_queries.upload_complete = Some(crate::app::fs_query::PendingUploadComplete {
            id,
            started_at: crate::time::Instant::now(),
            snapshot: text.clone(),
        });
        self.dispatch_fs_query(crate::app::fs_query::FsQuery {
            id,
            kind: crate::app::fs_query::FsQueryKind::UploadComplete {
                command,
                argument: argument.to_owned(),
                composer_snapshot: text,
            },
        });
        true
    }

    pub(in crate::app) fn finish_upload_complete(
        &mut self,
        id: u64,
        command: &str,
        composer_snapshot: &str,
        completion: Option<upload::Completion>,
    ) {
        if self
            .fs_queries
            .upload_complete
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return;
        }
        self.fs_queries.upload_complete = None;
        if self.composer.text() != composer_snapshot {
            return;
        }
        match completion {
            Some(completion) => {
                if let Some(choices) = crate::app::format_completion_options(&completion.options) {
                    self.show_toast(choices);
                }
                self.composer
                    .set_text(&format!("{command}{}", completion.text));
            }
            None => self.show_toast("No file or folder matches"),
        }
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests;
