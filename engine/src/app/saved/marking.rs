//! Saving the selected message for later, or taking it off the list again, and the mark that a
//! saved message has in the chat ([`flag`]). A message is known by its event id; in the demo, which
//! has none, by an id of its own or by its place. One whose reminder still waits is asked about
//! before it goes.

use std::collections::HashSet;
use std::time::Duration;

use crate::action::Action;
use crate::app::App;
use crate::model::{Message, MsgKind, SendState};
use crate::saved::{Reminder, SavedItem};
use crate::time::Instant;

/// How long the question about removing a message whose reminder waits stands.
const CONFIRM_WAIT: Duration = Duration::from_secs(10);

/// Marks the messages that are saved. `by_index`: the demo's messages have no ids and
/// are known by their place (`demo:3`). True if a mark changed.
pub(in crate::app) fn flag(
    messages: &mut [Message],
    saved: &HashSet<&str>,
    by_index: bool,
) -> bool {
    let mut changed = false;
    for (index, message) in messages.iter_mut().enumerate() {
        let is_saved = match message.event_id() {
            Some(id) => saved.contains(id),
            None if !message.id.is_empty() => saved.contains(message.id.as_str()),
            None => by_index && saved.contains(demo_key(index).as_str()),
        };
        changed |= message.saved != is_saved;
        message.saved = is_saved;
    }
    changed
}

fn demo_key(index: usize) -> String {
    format!("demo:{index}")
}

impl App {
    /// Under what the message at `index` of the open conversation is saved: its event
    /// id; in the demo, its id or its place in the room. `None` for what cannot be
    /// saved: a line that is no message, one that is not sent yet, a deleted one
    /// (unless it is saved, so that it can be unsaved).
    pub(in crate::app) fn saved_key(&self, index: usize) -> Option<String> {
        let message = self.messages().get(index)?;
        if message.is_system_or_marker()
            || message.state != SendState::Sent
            || (message.kind == MsgKind::Redacted && !message.saved)
            || self.room()?.is_pending()
        {
            return None;
        }
        if let Some(id) = message.event_id() {
            return Some(id.to_owned());
        }
        if !self.is_demo() {
            return None;
        }
        if !message.id.is_empty() {
            return Some(message.id.clone());
        }
        // The demo's thread view counts its messages differently.
        (!self.thread_open()).then(|| demo_key(index))
    }

    /// The selected message as an entry for the list.
    pub(super) fn selected_as_saved(&mut self) -> Option<SavedItem> {
        let Some(index) = self.timeline.selected else {
            self.show_toast("No message is selected");
            return None;
        };
        let (Some(event_id), Some(room_id)) = (self.saved_key(index), self.room_id()) else {
            self.show_toast("This message cannot be saved");
            return None;
        };
        Some(SavedItem {
            room_id,
            event_id,
            thread: self.threads.open_root().map(str::to_owned),
            saved_at: self.bookmarks.clock.now_secs(),
            remind_at: None,
            done: false,
        })
    }

    /// Saves the selected message for later, or takes it off the list.
    pub(in crate::app) fn toggle_saved(&mut self) {
        let Some(item) = self.selected_as_saved() else {
            return;
        };
        let room_id = item.room_id.clone();
        if self.bookmarks.store.contains(&room_id, &item.event_id) {
            if !self.may_remove_saved(&room_id, &item.event_id) {
                return;
            }
            self.bookmarks.store.remove(&room_id, &item.event_id);
            self.show_toast("Removed from the saved messages");
        } else if let Err(why) = self.bookmarks.store.add(item) {
            self.show_toast(why.message());
            return;
        } else {
            let hint = match self.keymap.label_for(Action::OpenSaved) {
                Some(key) => format!("Saved for later ({key} shows the list)"),
                None => "Saved for later".to_owned(),
            };
            self.show_toast(hint);
        }
        self.persist_saved();
        self.sync_saved_flags(&room_id);
    }

    /// Whether the message may be taken off the list now. One whose reminder still
    /// waits is asked about once: the reminder goes with it. The second try within a
    /// few seconds is the answer.
    pub(super) fn may_remove_saved(&mut self, room_id: &str, event_id: &str) -> bool {
        let now = self.bookmarks.clock.now_secs();
        let waits = self
            .bookmarks
            .store
            .get(room_id, event_id)
            .is_some_and(|item| matches!(item.reminder(now), Reminder::Waiting(_)));
        let asked = self.bookmarks.confirm.take().is_some_and(|(key, since)| {
            key.0 == room_id && key.1 == event_id && since.elapsed() < CONFIRM_WAIT
        });
        if waits && !asked {
            self.bookmarks.confirm =
                Some(((room_id.to_owned(), event_id.to_owned()), Instant::now()));
            // (Short enough for the status line of a phone.)
            self.show_toast("Again removes it and its reminder");
            self.notice_asks_again();
            return false;
        }
        true
    }

    /// Marks the saved messages among those loaded of a room, and among those put
    /// aside while a thread of it is open. Called when the room's messages arrive and
    /// when the list changes.
    pub(in crate::app) fn sync_saved_flags(&mut self, room_id: &str) {
        let ids: Vec<String> = self
            .bookmarks
            .store
            .in_room(room_id)
            .map(str::to_owned)
            .collect();
        let saved: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let demo = self.is_demo();
        let open_here = self.room_id().as_deref() == Some(room_id);
        let thread_here = open_here && self.threads.open.is_some();
        let mut changed = false;
        if let Some(room) = self.rooms.iter_mut().find(|room| room.id == room_id) {
            // With a thread open, the room's list holds the thread's messages.
            changed = flag(&mut room.messages, &saved, demo && !thread_here);
        }
        if thread_here && let Some(thread) = &mut self.threads.open {
            thread.apply_saved(&saved, demo);
        }
        if changed && open_here {
            self.timeline_rev += 1;
        }
    }
}

#[cfg(test)]
mod tests;
