//! What is lost with a room that the user leaves, for the question before it: all that is written
//! there and not sent, in the room and in the older versions of it that are left, too.

use super::{App, Rooms, drafts_words};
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

    /// As Room info opens, so that the answer is there before anybody asks to leave.
    pub(in crate::app) fn ask_what_leaving_loses(&mut self) {
        if let Some(rooms) = self.rooms_to_leave() {
            self.ask_queued_anew(rooms.asked());
        }
    }

    /// What the question before leaving says of it, between its keys and what else is left. (Where
    /// nobody knows, it does not keep silent about that.)
    pub(crate) fn leaving_loses(&self) -> Option<String> {
        let rooms = self.rooms_to_leave()?;
        let so_many = self.drafts_unsent(&rooms);
        let drafts = drafts_words(so_many);
        let (messages, one) = match self.unsent_in(&rooms) {
            Queued::Nothing => {
                let is = if so_many == 1 { "is" } else { "are" };
                return Some(format!("{} {is} lost", drafts?));
            }
            Queued::Unknown => {
                return Some(match drafts {
                    Some(drafts) => format!("{drafts} and maybe messages not sent yet are lost"),
                    None => "messages not sent yet may be lost".to_owned(),
                });
            }
            Queued::Something(0) => ("some messages".to_owned(), false),
            Queued::Something(1) => ("1 message".to_owned(), true),
            Queued::Something(n) => (format!("{n} messages"), false),
        };
        Some(match drafts {
            Some(drafts) => format!("{messages} not sent yet and {drafts} are lost"),
            None if one => format!("{messages} not sent yet is lost"),
            None => format!("{messages} not sent yet are lost"),
        })
    }
}

#[cfg(test)]
mod tests;
