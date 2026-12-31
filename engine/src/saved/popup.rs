//! The state of the "Saved messages" popup ([`SavedPopup`]) and of the form in it that sets a
//! reminder ([`RemindForm`]). The rows are those of the store. What the worker tells about a
//! message ([`SavedDetails`]) is kept in the popup, and goes with it.

use std::collections::HashSet;

use super::{MAX_SAVED, Preset, SavedItem};
use crate::lineedit::LineEdit;
use crate::lists::Place;
use crate::rowguard::RowGuard;

/// What can be shown of a saved message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SavedText {
    /// `snippet` is its text.
    Text,
    /// Deleted since.
    Redacted,
    /// Its key is not there.
    Undecryptable,
    /// Could not be loaded (offline, or the server does not give it any more).
    Unavailable,
    /// The account is not in the room any more.
    RoomGone,
}

/// One saved message as the worker found it.
#[derive(Clone, PartialEq, Eq)]
pub struct SavedDetails {
    pub room_id: String,
    pub event_id: String,
    pub sender: String,
    pub sender_id: Option<String>,
    pub snippet: String,
    pub text: SavedText,
}

/// Hand-written: no room, no message, no name, no text.
impl std::fmt::Debug for SavedDetails {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SavedDetails({:?})", self.text)
    }
}

/// What the list shows for the room of a saved message.
pub enum RoomLabel {
    Name(String),
    /// The room list has not arrived yet.
    Unknown,
    /// The account is not in the room any more.
    Gone,
}

/// The form that sets a reminder: the fixed choices, a typed time, and (where there
/// is a reminder) taking it away.
#[derive(Clone)]
pub struct RemindForm {
    pub room_id: String,
    pub event_id: String,
    /// The row the cursor is on: a preset, then the typed time, then "no reminder".
    pub selected: usize,
    pub input: LineEdit,
    pub error: Option<String>,
    /// The message has a reminder, which can be taken away.
    pub has_reminder: bool,
    /// The message is not saved yet: this is saved with the reminder, once a time is
    /// chosen (leaving the form saves nothing).
    pub unsaved: Option<SavedItem>,
}

impl RemindForm {
    /// Bytes the field takes: the longest form is short.
    const INPUT_MAX_BYTES: usize = 64;
    /// The row of the typed time.
    pub const TYPED: usize = Preset::ALL.len();
    /// The row that takes the reminder away.
    pub const CLEAR: usize = Preset::ALL.len() + 1;

    pub fn new(room_id: String, event_id: String, has_reminder: bool) -> Self {
        Self {
            room_id,
            event_id,
            selected: 0,
            input: LineEdit::new().with_max_bytes(Self::INPUT_MAX_BYTES),
            error: None,
            has_reminder,
            unsaved: None,
        }
    }

    pub fn rows(&self) -> usize {
        Self::CLEAR + usize::from(self.has_reminder)
    }

    pub fn step(&mut self, delta: isize) {
        let last = self.rows() as isize - 1;
        self.selected = (self.selected as isize + delta).clamp(0, last) as usize;
        self.error = None;
    }

    pub fn select(&mut self, row: usize) {
        if row < self.rows() {
            self.selected = row;
            self.error = None;
        }
    }
}

#[derive(Clone)]
pub enum Stage {
    List,
    /// Boxed: the form with its text field is much larger than nothing.
    Remind(Box<RemindForm>),
}

/// The "Saved messages" popup. Its rows are the store's entries; what the worker
/// found about them is kept here while the popup is open, and goes with it.
#[derive(Clone)]
pub struct SavedPopup {
    /// Whether its highlighted row counts, `guard` says.
    pub place: Place,
    pub guard: RowGuard,
    pub stage: Stage,
    /// Opened for the reminder form alone (from a message): closing the form closes
    /// the popup instead of showing the list.
    pub form_only: bool,
    pub details: Vec<SavedDetails>,
    /// Entries the worker was asked about and has not answered for: `(room, event)`.
    pub asked: HashSet<(String, String)>,
    /// Entries that could not be loaded while their room was not listed: asked
    /// again once it is.
    pub retry: HashSet<(String, String)>,
}

/// Hand-written: rooms, messages, their text and what is typed stay out of logs.
impl std::fmt::Debug for SavedPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedPopup")
            .field("selected", &self.place.selected)
            .field("form", &matches!(self.stage, Stage::Remind(_)))
            .field("details", &self.details.len())
            .field("asked", &self.asked.len())
            .finish_non_exhaustive()
    }
}

impl SavedPopup {
    pub fn list() -> Self {
        Self {
            place: Place::default(),
            guard: RowGuard::default(),
            stage: Stage::List,
            form_only: false,
            details: Vec::new(),
            asked: HashSet::new(),
            retry: HashSet::new(),
        }
    }

    pub fn form(form: RemindForm) -> Self {
        Self {
            stage: Stage::Remind(Box::new(form)),
            form_only: true,
            ..Self::list()
        }
    }

    pub fn details_of(&self, room_id: &str, event_id: &str) -> Option<&SavedDetails> {
        self.details
            .iter()
            .find(|known| known.room_id == room_id && known.event_id == event_id)
    }

    /// Takes what the worker found; a newer answer about a message replaces an older.
    pub fn put_details(&mut self, details: SavedDetails) {
        self.asked
            .remove(&(details.room_id.clone(), details.event_id.clone()));
        self.details.retain(|known| {
            !(known.room_id == details.room_id && known.event_id == details.event_id)
        });
        // No more than the list can hold.
        if self.details.len() < MAX_SAVED {
            self.details.push(details);
        }
    }

    pub fn select(&mut self, index: usize, len: usize) {
        if index < len {
            self.place.select(index);
            self.guard.chosen(index);
        }
    }

    /// The list was `before` and is `now`, by room and message: the highlight stays with its
    /// message, or goes with it.
    pub fn follow(&mut self, before: &[(String, String)], now: &[(String, String)]) {
        let selected = self.guard.changed(before, now, self.place.selected);
        self.place.select(selected);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_has_a_row_to_take_a_reminder_away_only_where_there_is_one() {
        let mut form = RemindForm::new("!r".into(), "$e".into(), false);
        assert_eq!(form.rows(), Preset::ALL.len() + 1);
        form.step(99);
        assert_eq!(form.selected, RemindForm::TYPED);
        form.select(RemindForm::CLEAR);
        assert_eq!(form.selected, RemindForm::TYPED);
        let mut form = RemindForm::new("!r".into(), "$e".into(), true);
        form.step(99);
        assert_eq!(form.selected, RemindForm::CLEAR);
        form.step(-99);
        assert_eq!(form.selected, 0);
    }
}
