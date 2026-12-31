//! The app's side of saved messages and reminders: saving the selected message, the "Saved
//! messages" popup with its reminder form, and reminders coming due.
//!
//! The list is the store's (`crate::saved`), and holds only which messages are saved, and times.
//! Who wrote one and what it says is asked from the worker while the popup shows it, and for a due
//! reminder's notification only when notifications show text at all.
//!
//! Here the list comes from its file and goes there again.
//!
//! | File | Holds |
//! |---|---|
//! | `saved/marking.rs` | saving the selected message or taking it off, and its mark in the chat; read it next |
//! | `saved/list.rs` | the popup with the list |
//! | `saved/form.rs` | the form in which a reminder gets its time |
//! | `saved/texts.rs` | asking who wrote the messages of the list, and what they say |
//! | `saved/due.rs` | a reminder comes due: telling the user, and going to its message |

mod due;
mod form;
mod list;
mod marking;
mod texts;

pub(super) use due::TEXT_WAIT;
pub(super) use marking::flag;

use super::App;
use crate::saved::{RoomLabel, SavedStore};

impl App {
    /// Reads the saved messages of the account `owner` from the profile's file.
    /// Called when a session is up, not before: whose list the file holds is not
    /// known until then, and nothing of it is shown or comes due. The demo keeps
    /// its list in memory.
    pub(crate) fn load_saved(&mut self, owner: &str) {
        let now = self.bookmarks.clock.now_secs();
        // A small file of the profile, read on the interface thread once per login:
        // a few kilobytes, at most `MAX_FILE_BYTES`.
        let (store, problem) = SavedStore::load(self.storage.as_ref(), owner, now);
        self.bookmarks.store = store;
        self.bookmarks.at_login = 0;
        let missed = self.bookmarks.store.due(now).count();
        if let Some(problem) = problem {
            tracing::warn!("the saved messages file could not be read in full");
            self.show_toast(problem.message());
        } else if missed == 1 {
            self.show_toast("A reminder came due while matrix-rat was not running");
        } else if missed > 1 {
            self.show_toast(format!(
                "{missed} reminders came due while matrix-rat was not running"
            ));
        }
    }

    /// The login of `owner` ended and is to be done again. The form may be answered with a logout
    /// as well, and that deletes the list.
    pub(super) fn count_saved_at_login(&mut self, owner: &str) {
        if self.bookmarks.stored {
            self.bookmarks.at_login = SavedStore::kept_of(self.storage.as_ref(), owner);
        }
    }

    /// Writes the list after a change. On the interface thread, and waited for: the
    /// file is small and bounded (at most 500 short entries), it is written only on
    /// an action of the user's (never on a timer or per message), and the user is
    /// told at once if the change did not reach the disk.
    fn persist_saved(&mut self) {
        if let Err(err) = self.bookmarks.store.write(self.storage.as_ref()) {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), "could not write the saved messages");
            self.show_toast("Could not write the saved messages file");
        }
    }

    /// How many reminders are due and not gone to yet, for the status line.
    pub(crate) fn reminders_due(&self) -> usize {
        self.bookmarks
            .store
            .due(self.bookmarks.clock.now_secs())
            .count()
    }

    pub(crate) fn saved_room_label(&self, room_id: &str) -> RoomLabel {
        match self.rooms.iter().find(|room| room.id == room_id) {
            Some(room) => RoomLabel::Name(room.name.clone()),
            None if !self.is_demo() && !self.rooms_received => RoomLabel::Unknown,
            None => RoomLabel::Gone,
        }
    }
}

#[cfg(test)]
mod tests;
