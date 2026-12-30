//! Local crash-note state, popup actions, and tests on `App`.

use super::{App, OsRequest};
use crate::crash::CrashNote;
use crate::input::{KeyCode, KeyModifiers};
use crate::modal::{CrashNotePopup, Modal};

impl App {
    /// Loads a validated local crash note at startup (terminal `last-crash.txt` or browser
    /// `localStorage` `mr.crash_note`). Invalid, oversized, or tampered text is ignored.
    pub fn set_crash_note(&mut self, raw: Option<String>) {
        self.crash_note = raw.as_deref().and_then(CrashNote::parse);
        self.crash_pill_hidden = false;
        self.crash_note_this_run = false;
        self.dirty = true;
    }

    /// Surfaces a newly written crash note from disk (e.g. after a background worker crash
    /// during the current run) without re-showing an identical note the user already hid.
    pub fn reload_crash_note_if_new(&mut self, raw: Option<String>) {
        let Some(parsed) = raw.as_deref().and_then(CrashNote::parse) else {
            return;
        };
        if self.crash_note.as_ref() == Some(&parsed) {
            return;
        }
        self.crash_note = Some(parsed);
        self.crash_pill_hidden = false;
        self.crash_note_this_run = true;
        self.dirty = true;
    }

    /// Whether a validated local crash note from a previous run is currently held.
    pub fn has_crash_note(&self) -> bool {
        self.crash_note.is_some()
    }

    /// Whether the non-blocking crash status pill should be offered in the status line.
    pub(crate) fn show_crash_pill(&self) -> bool {
        self.crash_note.is_some()
            && !self.crash_pill_hidden
            && !matches!(self.modal, Some(Modal::CrashNote(_)))
    }

    /// Opens `Modal::CrashNote` if a local crash note is present and no other modal is open
    /// (never hijacks Login/Recovery or another popup).
    pub(super) fn open_crash_note(&mut self) {
        if self.modal.is_some() {
            return;
        }
        let Some(note) = self.crash_note.clone() else {
            return;
        };
        self.open_modal(Modal::CrashNote(CrashNotePopup::new(note)));
    }

    pub(super) fn on_crash_note_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let Some(Modal::CrashNote(popup)) = &mut self.modal else {
            return;
        };
        if popup.lines.key(code, mods) {
            return;
        }
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Char('c') if plain => self.copy_crash_note(),
            KeyCode::Char('h') if plain => self.hide_crash_pill(),
            KeyCode::Char('d') if plain => self.clear_crash_note(),
            _ => {}
        }
    }

    /// Copies the canonical 8-line local crash note via `pending_copy`.
    pub(super) fn copy_crash_note(&mut self) {
        let Some(Modal::CrashNote(popup)) = &self.modal else {
            return;
        };
        let text = popup.note.format();
        self.pending_copy = Some(text.into());
        self.show_toast("Copied the crash note");
    }

    /// Hides the status-bar crash pill for the remainder of this session while keeping the
    /// local crash note on disk/storage (still accessible via the palette and Doctor).
    pub(super) fn hide_crash_pill(&mut self) {
        self.crash_pill_hidden = true;
        if matches!(self.modal, Some(Modal::CrashNote(_))) {
            self.modal = None;
        }
        self.show_toast("Crash pill hidden for this session");
        self.dirty = true;
    }

    /// Requests that the shell remove `last-crash.txt` (terminal) or `mr.crash_note`
    /// (browser). The shell reports success or failure via [`App::finish_clear_crash_note`].
    pub(super) fn clear_crash_note(&mut self) {
        self.os_requests.push(OsRequest::ClearCrashNote);
        self.dirty = true;
    }

    /// Completes `OsRequest::ClearCrashNote`: clears in-memory state and closes
    /// `Modal::CrashNote` only when removal actually succeeded; otherwise keeps the note
    /// and reports the failure cleanly without leaking paths or raw error strings.
    pub fn finish_clear_crash_note(&mut self, cleared: bool) {
        if cleared {
            self.crash_note = None;
            self.crash_pill_hidden = false;
            self.crash_note_this_run = false;
            if matches!(self.modal, Some(Modal::CrashNote(_))) {
                self.modal = None;
            }
            self.show_toast("Cleared the crash note");
        } else {
            self.show_toast("Could not clear the crash note");
        }
        self.dirty = true;
    }
}

#[cfg(test)]
pub(super) mod tests;
