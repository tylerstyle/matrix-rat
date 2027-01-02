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
//! Everything else that can be tapped stays where it is: a finger that came down on a button means that
//! one, if it is still there, and not the one that has taken its place. The buttons of a call look the
//! same for the next one: they mean the call of that room, and the user is told if it is another. And no
//! finger means anything in a window that has come meanwhile, or beside one: a tap there would close it
//! unread.
//!
//! A swipe is for no message and no room: it scrolls the pane it began on.
//!
//! The keys of the key bar and Send the page presses itself: only for a finger that came down on them.

mod message;

use std::fmt;

use super::App;
use super::calls::CALL_CHANGED;
use super::meant::Refused;
use super::rows_seen::{CHAT_CHANGED, Seen};
use crate::action::{Action, Pane};
use crate::input::{InputEvent, MouseButton, MouseEvent, MouseEventKind};
use crate::ui::hit::HitId;
use message::TouchedMessage;

/// How a touch began.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Touch {
    /// What the finger came down on.
    pub on: Touched,
    /// The window that was open then, by [`App::modal_gen`].
    window: Option<u64>,
}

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
    Chat {
        /// `false`: something else stood there until a moment ago, and may be what was meant.
        is_seen: bool,
    },
    /// A key of the key bar.
    Key,
    /// Send beside the message box.
    Send,
    /// Anything else, or nothing.
    Else(Option<Seen>),
}

impl Touched {
    /// Whether a field that is at its place by now was not aimed at: what the finger came down on is
    /// followed to where it is.
    pub fn is_followed(&self) -> bool {
        matches!(
            self,
            Self::Room(_) | Self::BarRoom(_) | Self::Message(_) | Self::Chat { .. }
        )
    }

    /// Whether it is a message or the chat, and not for what is seen at its place by now.
    pub(super) fn is_followed_in_chat(&self) -> bool {
        matches!(self, Self::Message(_) | Self::Chat { .. })
    }
}

/// Never prints which room or message it is.
impl fmt::Debug for Touched {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Room(_) => "Room",
            Self::BarRoom(_) => "BarRoom",
            Self::Message(_) => "Message",
            Self::Chat { .. } => "Chat",
            Self::Key => "Key",
            Self::Send => "Send",
            Self::Else(_) => "Else",
        })
    }
}

impl App {
    /// A finger comes down at this place.
    pub fn touched_at(&self, column: u16, row: u16) -> Touch {
        Touch {
            on: self.what_is_touched(column, row),
            window: self.window_now(),
        }
    }

    /// The window that is open.
    fn window_now(&self) -> Option<u64> {
        self.modal.is_some().then_some(self.modal_gen)
    }

    fn what_is_touched(&self, column: u16, row: u16) -> Touched {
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
            let is_seen = self.is_what_is_seen(column, row);
            Some(Touched::Chat { is_seen })
        } else {
            self.touched_message(column, row).map(Touched::Message)
        };
        touched.unwrap_or_else(|| Touched::Else(self.seen_at(column, row)))
    }

    /// A click that a touch became, which had begun as `touch`. Where that is not known, the
    /// click is for what is at its place now, as every other one.
    pub fn on_touch(&mut self, mouse: MouseEvent, touch: Option<Touch>) {
        self.touched = touch;
        self.on_event(InputEvent::Mouse(mouse));
        self.touched = None;
    }

    /// What `mouse` is for, which began as `touch`, with `hit` at its place now. A finger that came down
    /// on a room means that one, as long as the room list or the rooms bar is still what lies there: not
    /// if a window has come over it or a chat has taken its place, nor if the room is gone. So it is with
    /// a message and its chat. One that came down beside the messages means the chat, and no message: a tap
    /// is told if it may have been for an answer or a reaction that had just gone from there. One that came
    /// down on Send or on a key of the bar means nothing else. And one that came down elsewhere means what
    /// it came down on, if that is still what is seen there. None of them means anything where another
    /// window is open than as it came down.
    pub(super) fn find_meant(
        &self,
        mouse: &MouseEvent,
        hit: Option<HitId>,
        touch: Option<&Touch>,
    ) -> Result<Option<HitId>, Refused> {
        let Some(touch) = touch else {
            return Ok(hit);
        };
        if touch.window != self.window_now() {
            return Err(Refused::NotMeant);
        }
        let at = |id: &str| self.rooms.iter().position(|room| room.id == id);
        let now = match &touch.on {
            Touched::Room(id) => {
                let is_list = matches!(hit, Some(HitId::Room(_) | HitId::Pane(Pane::Sidebar)));
                at(id).filter(|_| is_list).map(HitId::Room)
            }
            Touched::BarRoom(id) => {
                let is_bar = self.is_rooms_bar(mouse.row, hit);
                at(id).filter(|_| is_bar).map(HitId::BarRoom)
            }
            Touched::Message(touched) => return self.find_touched(mouse, touched).map(Some),
            Touched::Chat { is_seen } => {
                let is_tap = mouse.kind == MouseEventKind::Down(MouseButton::Left);
                let is_there = self.is_chat_at(mouse);
                if is_there && is_tap && !is_seen {
                    return Err(Refused::Told(CHAT_CHANGED));
                }
                is_there.then_some(HitId::Pane(Pane::Timeline))
            }
            // (Those the page presses itself, if they are still there.)
            Touched::Key | Touched::Send => None,
            Touched::Else(seen) => {
                let now = self.seen_at(mouse.column, mouse.row);
                let is_a_call = |seen: &Option<Seen>| seen.is_some_and(|seen| seen.is_of_a_call());
                return if now == *seen {
                    Ok(hit)
                } else if is_a_call(seen) && is_a_call(&now) {
                    // (The buttons of one call look like those of the next.)
                    Err(Refused::Told(CALL_CHANGED))
                } else {
                    Err(Refused::NotMeant)
                };
            }
        };
        now.map(Some).ok_or(Refused::NotMeant)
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
