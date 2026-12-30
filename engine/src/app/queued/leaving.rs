//! What is lost with a room that the user leaves, for the question before it: all that is written
//! there and not sent, in the room and in the older versions of it that are left, too.

use super::{App, Rooms};
use crate::matrix::Queued;
use crate::modal::Modal;

impl App {
    /// The rooms that are left when the user leaves the one whose Room info is open. None where
    /// that declines an invitation or takes back a request to join: nothing was written there.
    pub(super) fn rooms_to_leave(&self) -> Option<Rooms> {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return None;
        };
        if info.invited() || info.knocked() {
            return None;
        }
        let mut rooms = vec![info.room_id.clone()];
        rooms.extend(self.older_versions(&info.room_id));
        Some(Rooms::These(rooms))
    }

    /// As Room info opens, and as the user comes to be in its room, so that the answer is there
    /// before anybody asks to leave.
    pub(in crate::app) fn ask_what_leaving_loses(&mut self) {
        match self.rooms_to_leave() {
            Some(rooms) => self.ask_queued_anew(rooms.asked()),
            // (The user may have been in that room a moment ago. What was said of it then does not
            // hold once they are in it again.)
            None => self.nothing_was_said(None),
        }
    }

    /// What the question before leaving says of it, between its keys and what else is left. (Where
    /// nobody knows, it does not keep silent about that.)
    pub(crate) fn leaving_loses(&self) -> Option<String> {
        let rooms = self.rooms_to_leave()?;
        let waits = self.not_sent_in(&rooms);
        let Some((all, is_one)) = waits.listed() else {
            let maybe = waits.messages == Queued::Unknown;
            return maybe.then(|| "messages not sent yet may be lost".to_owned());
        };
        let is = if is_one { "is" } else { "are" };
        Some(match waits.are_drafts() {
            true => format!("{all} {is} lost"),
            false => format!("{all} not sent yet {is} lost"),
        })
    }

    /// The same in few words, for a window with little room.
    pub(crate) fn leaving_loses_in_short(&self) -> Option<String> {
        let waits = self.not_sent_in(&self.rooms_to_leave()?);
        waits.in_short().map(|all| format!("lost: {all}"))
    }
}

#[cfg(test)]
mod tests;
