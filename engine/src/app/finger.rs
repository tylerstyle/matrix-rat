//! A finger means what it came down on.
//!
//! In the browser a tap is one only as the finger leaves, and a long press only half a second after
//! it came. Until then the room list may have been drawn anew several times with its rooms at other
//! places, or the chat with its messages, and what lies under the finger by now is a room or a message
//! that nobody aimed at. So the page asks what is there as the finger comes down
//! ([`App::touched_at`]), and says it with the click it makes of the touch ([`App::on_touch`]): that
//! goes to the same room or message, wherever it stands by then, as long as the room list or the same
//! chat is what lies there. If it is gone, nothing happens. What tells a message and its parts apart
//! from the others is in [`message`]. (A mouse, a pen and a terminal click as the button goes down.
//! What changes between a frame and that moment is followed in [`super::drawn`].)
//!
//! A swipe is for no message and no room: it scrolls the pane it began on.
//!
//! The keys of the key bar and Send the page presses itself: only for a finger that came down on them.

mod message;

use std::fmt;

use super::App;
use crate::action::{Action, Pane};
use crate::input::{InputEvent, MouseEvent};
use crate::ui::hit::HitId;
use message::TouchedMessage;

/// What a finger came down on.
#[derive(Clone, PartialEq, Eq)]
pub enum Touched {
    /// A room of the room list, by its id.
    Room(String),
    /// A room of the rooms bar, by its id.
    BarRoom(String),
    /// A message of the open chat, or something that hangs on it.
    Message(TouchedMessage),
    /// The chat beside its messages: the free space, or a line between two of them.
    Chat,
    /// A key of the key bar.
    Key,
    /// Send beside the message box.
    Send,
    /// Anything else, or nothing.
    Else,
}

impl Touched {
    /// Whether a field that is at its place by now was not aimed at: what the finger came down on is
    /// followed to where it is.
    pub fn is_followed(&self) -> bool {
        matches!(
            self,
            Self::Room(_) | Self::BarRoom(_) | Self::Message(_) | Self::Chat
        )
    }
}

/// Never prints which room or message it is.
impl fmt::Debug for Touched {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Room(_) => "Room",
            Self::BarRoom(_) => "BarRoom",
            Self::Message(_) => "Message",
            Self::Chat => "Chat",
            Self::Key => "Key",
            Self::Send => "Send",
            Self::Else => "Else",
        })
    }
}

/// The finger came down on something else than what is there now: the touch does nothing.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct NotMeant;

impl App {
    /// What a finger comes down on at this place.
    pub fn touched_at(&self, column: u16, row: u16) -> Touched {
        let id = |at: usize| self.rooms.get(at).map(|room| room.id.clone());
        let hit = self.hits.at(column, row);
        let touched = if let Some(HitId::Room(at)) = hit {
            id(at).map(Touched::Room)
        } else if let Some(HitId::BarRoom(at)) = hit {
            id(at).map(Touched::BarRoom)
        } else if let Some(HitId::KeyBar(_)) = hit {
            Some(Touched::Key)
        } else if hit == Some(HitId::ComposerSend) {
            Some(Touched::Send)
        } else if hit == Some(HitId::Pane(Pane::Timeline)) {
            Some(Touched::Chat)
        } else {
            self.touched_message(column, row).map(Touched::Message)
        };
        touched.unwrap_or(Touched::Else)
    }

    /// A click that a touch became, which had begun on `touched`. Where that is not known, the
    /// click is for what is at its place now, as every other one.
    pub fn on_touch(&mut self, mouse: MouseEvent, touched: Option<Touched>) {
        self.touched = touched;
        self.on_event(InputEvent::Mouse(mouse));
        self.touched = None;
    }

    /// What `mouse` is for, with `hit` at its place now. A finger that came down on a room means
    /// that one, as long as the room list or the rooms bar is still what lies there: not if a window
    /// has come over it or a chat has taken its place, nor if the room is gone. So it is with a message
    /// and its chat. One that came down beside the messages means the chat, and no message. One that
    /// came down on Send or on a key of the bar means nothing else. And one that came down elsewhere
    /// means no room and no message that has come under it since, nor those two.
    pub(super) fn is_meant_for(
        &self,
        mouse: &MouseEvent,
        hit: Option<HitId>,
    ) -> Result<Option<HitId>, NotMeant> {
        let at = |id: &str| self.rooms.iter().position(|room| room.id == id);
        let now = match &self.touched {
            None => return Ok(hit),
            Some(Touched::Room(id)) => {
                let is_list = matches!(hit, Some(HitId::Room(_) | HitId::Pane(Pane::Sidebar)));
                at(id).filter(|_| is_list).map(HitId::Room)
            }
            Some(Touched::BarRoom(id)) => {
                let is_bar = self.is_rooms_bar(mouse.row, hit);
                at(id).filter(|_| is_bar).map(HitId::BarRoom)
            }
            Some(Touched::Message(touched)) => self.find_touched(mouse, touched),
            Some(Touched::Chat) => {
                let chat = HitId::Pane(Pane::Timeline);
                self.is_chat_at(mouse).then_some(chat)
            }
            // (Those the page presses itself, if they are still there.)
            Some(Touched::Key | Touched::Send) => None,
            Some(Touched::Else) => {
                let has_come = matches!(
                    hit,
                    Some(
                        HitId::Room(_) | HitId::BarRoom(_) | HitId::KeyBar(_) | HitId::ComposerSend
                    )
                ) || self.hits.message_at(mouse.column, mouse.row).is_some();
                if !has_come {
                    return Ok(hit);
                }
                None
            }
        };
        now.map(Some).ok_or(NotMeant)
    }

    /// Whether the click that is handled now is for a message or the chat that a finger came down on,
    /// and not for what is seen at its place.
    pub(super) fn is_followed_in_chat(&self) -> bool {
        matches!(self.touched, Some(Touched::Message(_) | Touched::Chat))
    }

    /// Whether the rooms bar is drawn in this row, with nothing over it where `hit` is. (Its way back
    /// to the list is there also without a room, and behind that there may be nothing.)
    fn is_rooms_bar(&self, row: u16, hit: Option<HitId>) -> bool {
        const TO_LIST: HitId = HitId::Do(Action::CloseChat);
        let is_free = matches!(hit, None | Some(HitId::BarRoom(_) | TO_LIST));
        is_free
            && self
                .hits
                .entries()
                .iter()
                .any(|(at, id)| *id == TO_LIST && at.y == row)
    }
}

#[cfg(test)]
mod tests;
