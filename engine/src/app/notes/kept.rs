//! The file that notes are kept in while `keep_notes` is on, and when notes have to go.
//!
//! The file belongs to one account: it is read once that account is logged in, and another
//! account's is thrown away. Notes go with their account (a logout), with their message (it was
//! deleted), and out of the file as soon as the setting is turned off.

use std::path::PathBuf;

use super::NotesState;
use crate::app::App;
use crate::model::{Message, MsgKind};
use crate::notes::NoteKind;
use crate::storage::{Key, Removal, Storage};

impl NotesState {
    fn save(&self, storage: &dyn Storage) -> anyhow::Result<()> {
        match (self.stored, &self.owner, self.keep) {
            (true, Some(owner), true) => self.notes.save(storage, owner),
            _ => Ok(()),
        }
    }
}

impl App {
    /// Where the copies of sounds go, and that notes are kept in the storage across
    /// restarts. Notes are read only once `LoggedIn` names the account (see
    /// [`Self::load_notes`]); what was kept while `keep_notes` was on is removed if
    /// the setting is off.
    pub fn keep_notes_stored(&mut self, dir: PathBuf) {
        self.notes.dir = Some(dir);
        if !self.notes.keep {
            let _ = self.storage.remove(&Key::Notes, Removal::Value);
        }
        self.notes.stored = true;
    }

    /// For tests: notes are kept in the file `file`, the copies of sounds go to `dir`.
    #[cfg(test)]
    pub(in crate::app) fn set_note_paths(&mut self, dir: PathBuf, file: PathBuf) {
        let files = self.storage.files().expect("the app's storage is files");
        *files = std::mem::take(files).with_notes(file);
        self.keep_notes_stored(dir);
    }

    /// Reads the kept notes for `owner` once the session is up. A file with no owner,
    /// or another account's, is discarded.
    pub(in crate::app) fn load_notes(&mut self, owner: &str) {
        self.notes.notes.clear();
        self.notes.owner = Some(owner.to_owned());
        if self.notes.stored {
            if self.notes.keep {
                if let Some(problem) = self.notes.notes.load(self.storage.as_ref(), owner) {
                    tracing::warn!("the file of kept notes could not be taken in");
                    self.show_toast(problem);
                }
            } else {
                let _ = self.storage.remove(&Key::Notes, Removal::Value);
            }
        }
    }

    /// The file of kept notes follows a change, where they are kept.
    pub(super) fn note_kept(&mut self) {
        if let Err(err) = self.notes.save(self.storage.as_ref()) {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), "could not keep the notes");
            self.show_toast("The notes could not be written to their file");
        }
    }

    /// The `keep_notes` switch: on writes what there is, off removes the file.
    pub(in crate::app) fn toggle_keep_notes(&mut self) {
        self.notes.keep = !self.notes.keep;
        self.save_setting("keep_notes", self.notes.keep);
        let done = match (self.notes.stored, self.notes.keep) {
            (true, true) => self.notes.save(self.storage.as_ref()),
            (true, false) => {
                let removed = self.storage.remove(&Key::Notes, Removal::Value);
                if removed.is_ok() {
                    self.notes.notes.file_is_gone();
                }
                removed
            }
            (false, _) => Ok(()),
        };
        if let Err(err) = done {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), "could not write or remove the notes");
            self.show_toast("The file of notes could not be written or removed");
        }
    }

    /// The session goes (soft logout, logout, or reset): nothing of its messages stays
    /// in memory. What runs is stopped (a sound still on its way from the worker would
    /// never come), the in-memory notes are forgotten, and the owner is cleared. The
    /// file on disk stays across a soft logout (`NeedReauth`) and is removed separately
    /// on `NeedLogin` ([`Self::remove_notes_file`]) or a logout ([`Self::remove_all_notes`]).
    pub(in crate::app) fn forget_notes(&mut self) {
        self.stop_notes();
        let NotesState {
            notes,
            owner,
            // Ended with what ran, just now.
            runs: _,
            starts: _,
            wavs: _,
            // The settings, and what they come to on this system.
            transcribe_command: _,
            transcribe_model: _,
            transcriber: _,
            translate_command: _,
            translator: _,
            translate_language: _,
            keep: _,
            stored: _,
            dir: _,
            // Counts on.
            next_id: _,
        } = &mut self.notes;
        notes.clear();
        *owner = None;
    }

    /// Deletes the kept-notes file on disk (when the profile has no session: a login is
    /// needed).
    pub(in crate::app) fn remove_notes_file(&mut self) {
        if self.notes.stored
            && let Err(err) = self.storage.remove(&Key::Notes, Removal::Value)
        {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), "could not remove the notes");
        }
    }

    /// Removes the kept notes with whatever was left half written for them: for a
    /// logout (see `forget_what_the_account_kept`).
    pub(in crate::app) fn remove_all_notes(&mut self) {
        if self.notes.stored
            && let Err(err) = self.storage.remove(&Key::Notes, Removal::All)
        {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), "could not remove the notes");
        }
    }

    /// A deleted message loses its notes, here and in the file of kept ones: what it
    /// said is to be gone. Called when the open room's messages change.
    pub(in crate::app) fn forget_notes_of_deleted(&mut self) {
        if self.notes.notes.is_empty() {
            return;
        }
        let gone: Vec<String> = self
            .messages()
            .iter()
            .filter(|message| message.kind == MsgKind::Redacted)
            .filter_map(Message::event_id)
            .filter(|event| self.notes.notes.of(event).next().is_some())
            .map(str::to_owned)
            .collect();
        if gone.is_empty() {
            return;
        }
        for event in &gone {
            for kind in NoteKind::ALL {
                self.stop_note(event, kind);
                self.notes.notes.remove(event, kind);
            }
        }
        self.note_kept();
    }
}

#[cfg(test)]
mod tests;
