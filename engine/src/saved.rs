//! Saved messages and reminders: what the user marked to come back to. What they see and do of it
//! is in `app/saved.rs`, and how it is drawn in `ui/saved.rs`.
//!
//! An entry says where a message is (room, event, thread), when it was saved, and when to remind of
//! it. Nothing a message says is written there: the list asks the worker for the text when it is
//! shown, so message text stays in the session's encrypted store.
//!
//! | File | Holds |
//! |---|---|
//! | `saved/store.rs` | the list, the file it is kept in, and which reminders are due |
//! | `saved/when.rs` | the times a reminder can be set to, and the clock |
//! | `saved/popup.rs` | the state of the popup with the list and of its form for a reminder |
//!
//! In here is one saved message ([`SavedItem`]), and all that the app holds about them
//! ([`SavedState`]).
//!
//! Nothing here asks what time it is but the [`Clock`]: "now" is passed in.

mod popup;
mod store;
mod when;

pub use popup::{RemindForm, RoomLabel, SavedDetails, SavedPopup, SavedText, Stage};
#[cfg(test)]
pub use store::LoadProblem;
pub use store::SavedStore;
pub use when::{Clock, Preset, WHEN_FORMS, WhenError, parse_when, when_label};

use serde::{Deserialize, Serialize};

/// The most messages that can be saved. The list is the user's own, but its file is
/// read at every start and its rows are asked from the worker.
pub const MAX_SAVED: usize = 500;

/// A file larger than this is not ours.
#[cfg(any(not(target_family = "wasm"), test))]
pub(crate) const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// Matrix ids are at most 255 bytes.
const MAX_ID_BYTES: usize = 255;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedItem {
    #[serde(rename = "room")]
    pub room_id: String,
    #[serde(rename = "event")]
    pub event_id: String,
    /// The thread it was saved in (its first message's event id), to open it there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    /// Seconds since 1970.
    pub saved_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remind_at: Option<i64>,
    /// The reminder came due and the user went to the message.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
}

/// Hand-written: which room and which message stay out of logs.
impl std::fmt::Debug for SavedItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedItem")
            .field("reminder", &self.remind_at.is_some())
            .field("done", &self.done)
            .finish_non_exhaustive()
    }
}

/// Where a saved message's reminder stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reminder {
    None,
    /// Set, and not due yet.
    Waiting(i64),
    /// Due, and the user has not gone to the message since.
    Due(i64),
    /// Was due; the user went to the message.
    Done(i64),
}

impl SavedItem {
    pub fn reminder(&self, now: i64) -> Reminder {
        match self.remind_at {
            None => Reminder::None,
            Some(at) if self.done => Reminder::Done(at),
            Some(at) if at <= now => Reminder::Due(at),
            Some(at) => Reminder::Waiting(at),
        }
    }

    pub fn is(&self, room_id: &str, event_id: &str) -> bool {
        self.room_id == room_id && self.event_id == event_id
    }

    /// Whether what was read from the file can be an entry of ours.
    fn plausible(&self) -> bool {
        let id = |id: &str| !id.is_empty() && id.len() <= MAX_ID_BYTES;
        id(&self.room_id)
            && id(&self.event_id)
            && self.thread.as_deref().is_none_or(id)
            && self.saved_at >= 0
            && self.remind_at.is_none_or(|at| at >= 0)
    }
}

/// Reminders that came due together and wait for what the worker says about their
/// messages, to show it in their notifications.
pub struct Waiting {
    pub request: u64,
    /// Those the worker has not answered for yet.
    pub items: Vec<SavedItem>,
    pub since: crate::time::Instant,
}

/// What the app keeps about saved messages.
#[derive(Default)]
pub struct SavedState {
    pub store: SavedStore,
    pub clock: Clock,
    /// The list is kept in the storage. Read when a session is up and its account
    /// known; not for the demo and in tests, which keep the list in memory.
    pub stored: bool,
    /// At the login form, how many the account has there that is to log in again.
    pub at_login: usize,
    /// Numbers the questions to the worker.
    pub next_request: u64,
    pub waiting: Vec<Waiting>,
    /// Reminder notifications on their way out; the event loop shows them.
    pub notices: Vec<crate::notify::DueReminder>,
    /// The message whose removal was asked about (its reminder still waits), and
    /// when: `(room, event)`.
    pub confirm: Option<((String, String), crate::time::Instant)>,
}

impl SavedState {
    /// The session ended. No reminder comes due over the login form, and what is saved there
    /// belongs to the account that left: the list is read again when a session is up.
    pub fn reset_session(&mut self) {
        let Self {
            store,
            waiting,
            notices,
            confirm,
            at_login,
            // Where the time comes from, and whether the list is kept at all.
            clock: _,
            stored: _,
            // Counts on: a late answer is not the next session's.
            next_request: _,
        } = self;
        *store = SavedStore::default();
        waiting.clear();
        notices.clear();
        *confirm = None;
        *at_login = 0;
    }

    /// How many a logout deletes: they are nowhere but in this list.
    pub fn go_with_a_logout(&self) -> usize {
        self.store.len() + self.at_login
    }
}

/// Hand-written: only counts.
impl std::fmt::Debug for SavedState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedState")
            .field("store", &self.store)
            .field("stored", &self.stored)
            .field("waiting", &self.waiting.len())
            .field("notices", &self.notices.len())
            .field("confirm", &self.confirm.is_some())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
pub mod tests;
