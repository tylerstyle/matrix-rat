//! Where a link leads: a web page to the browser, a Matrix link to its room, person or message in
//! here. So do the quote above a reply, and the link or room that the app was started with.
//! Drawing links is the subject of `rich.rs` and `ui/`.

use super::{App, global_search};
use crate::matrix::SyncStatus;
use crate::modal::Modal;
use crate::time::Instant;

impl App {
    pub(super) fn open_link(&mut self, message: usize, n: usize) -> bool {
        let link = self.messages().get(message).and_then(|m| {
            crate::rich::Rich::of(m.html.as_deref(), &m.body)
                .links
                .into_iter()
                .nth(n)
        });
        let Some(url) = link else {
            return false;
        };
        if !self.try_open_matrix_link(&url) {
            if !self.is_demo() {
                self.open_externally(url.clone());
            }
            self.show_toast(format!("Opening {url}"));
        }
        true
    }

    pub(super) fn try_open_matrix_link(&mut self, url: &str) -> bool {
        if !crate::manage::is_matrix_link(url) {
            return false;
        }
        if matches!(self.modal, Some(Modal::Search(_))) {
            self.close_search();
        }
        match crate::manage::parse_address(url) {
            Ok(crate::manage::Address::Event { room, event, .. }) => {
                if let Some(index) = self
                    .find_joined_room(&room)
                    .or_else(|| self.reveal_replaced(&room))
                {
                    let room_id = self.rooms[index].id.clone();
                    self.jump_to_event(room_id, event, None);
                } else {
                    self.show_toast("Join this room before jumping to a message in it");
                }
            }
            Ok(crate::manage::Address::Room { target, via }) => {
                if let Some(index) = self
                    .find_joined_room(&target)
                    .or_else(|| self.reveal_replaced(&target))
                {
                    self.show_room(index);
                } else {
                    self.open_room_preview(&target, via);
                }
            }
            Ok(crate::manage::Address::User(user_id)) => {
                let room_id = self.room_id();
                self.open_user_info(user_id, room_id, None);
            }
            Err(reason) => self.show_toast(reason),
        }
        true
    }

    pub(super) fn jump_to_reply(&mut self, index: usize) {
        let Some(message) = self.messages().get(index) else {
            return;
        };
        let Some(event_id) = message.reply_event.clone() else {
            let reason = if message.reply_to.is_some() {
                "Original message is not available"
            } else {
                "That message is not a reply"
            };
            self.show_toast(reason);
            return;
        };
        let Some(room_id) = self.room_id() else {
            return;
        };
        let thread_root = if self.thread_open()
            && global_search::find_target_message(self.messages(), &event_id, self.is_demo(), true)
                .is_some()
        {
            self.thread_key().map(str::to_owned)
        } else {
            None
        };
        self.jump_to_event(room_id, event_id, thread_root);
    }

    /// Whether the room of the start-up target can be taken as one the account is not
    /// in: at once without a server, else when it stayed missing for a while after the
    /// lists counted as synced (the tick asks again).
    fn startup_room_is_missing(&mut self) -> bool {
        if self.is_demo() {
            return true;
        }
        if self.sync != Some(SyncStatus::Synced) {
            self.startup_missing_since = None;
            return false;
        }
        let since = *self.startup_missing_since.get_or_insert_with(Instant::now);
        since.elapsed() >= self.startup_room_wait
    }

    /// Opens `startup_target` (or `startup_room`) once login/rooms/sync conditions
    /// allow it.
    pub fn maybe_open_startup_target(&mut self) {
        if self.startup_target.is_none() && self.startup_room.is_none() {
            return;
        }
        if !self.is_demo()
            && (self.logged_out
                || self.user_id.is_none()
                || !self.rooms_received
                || self.modal.is_some()
                || self.recovery_due && (self.verify.typing() || !self.something_typed()))
        {
            // The wait for a missing room does not run behind a login or another
            // popup (nor before the recovery key popup that waits for a pause in the
            // typing; one that waits for a draft to be sent would hold it up too long): it
            // starts again when the way is clear.
            self.startup_missing_since = None;
            return;
        }
        if let Some(matches) = &self.startup_room {
            if let Some(index) = self.rooms.iter().position(|room| matches(&room.id)) {
                self.startup_room = None;
                self.show_room(index);
            } else if self.startup_room_is_missing() {
                // Left since, or of an account that was here before: nothing to open.
                self.startup_room = None;
                self.show_toast("The room of that notification is not in your list");
            }
            return;
        }
        let Some(raw) = self.startup_target.as_deref() else {
            return;
        };
        let parsed = crate::manage::parse_address(raw);
        match parsed {
            Err(reason) => {
                self.startup_target = None;
                self.show_toast(reason);
            }
            Ok(crate::manage::Address::Event { room, event, .. }) => {
                if let Some(index) = self
                    .find_joined_room(&room)
                    .or_else(|| self.reveal_replaced(&room))
                {
                    self.startup_target = None;
                    let room_id = self.rooms[index].id.clone();
                    self.jump_to_event(room_id, event, None);
                } else if self.startup_room_is_missing() {
                    self.startup_target = None;
                    self.show_toast("Join this room before jumping to a message in it");
                }
            }
            Ok(crate::manage::Address::Room { target, via }) => {
                if let Some(index) = self
                    .find_joined_room(&target)
                    .or_else(|| self.reveal_replaced(&target))
                {
                    self.startup_target = None;
                    self.show_room(index);
                } else if self.startup_room_is_missing() {
                    self.startup_target = None;
                    self.open_room_preview(&target, via);
                }
            }
            Ok(crate::manage::Address::User(user_id)) => {
                self.startup_target = None;
                self.open_user_info(user_id, None, None);
            }
        }
    }
}

#[cfg(test)]
mod tests;
