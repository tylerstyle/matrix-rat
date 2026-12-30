//! A finger means the room it came down on.
//!
//! In the browser a tap is one only as the finger leaves, and a long press only half a second after
//! it came. Until then the room list may have been drawn anew several times with its rooms at other
//! places, and what lies under the finger by now is a room that nobody aimed at. So the page asks
//! what is there as the finger comes down ([`App::touched_at`]), and says it with the click it makes
//! of the touch ([`App::on_touch`]): that goes to the same room, wherever it stands by then. (A
//! mouse, a pen and a terminal click as the button goes down. What changes between a frame and that
//! moment is followed in [`super::drawn`].)

use std::fmt;

use super::App;
use crate::input::{InputEvent, MouseEvent};
use crate::ui::hit::HitId;

/// What a finger came down on.
#[derive(Clone, PartialEq, Eq)]
pub enum Touched {
    /// A room of the room list, by its id.
    Room(String),
    /// A room of the rooms bar, by its id.
    BarRoom(String),
    /// Anything else, or nothing.
    NoRoom,
}

/// Never prints which room it is.
impl fmt::Debug for Touched {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Room(_) => "Room",
            Self::BarRoom(_) => "BarRoom",
            Self::NoRoom => "NoRoom",
        })
    }
}

impl App {
    /// What a finger comes down on at this place.
    pub fn touched_at(&self, column: u16, row: u16) -> Touched {
        let id = |at: usize| self.rooms.get(at).map(|room| room.id.clone());
        let hit = self.hits.at(column, row);
        let touched = if let Some(HitId::Room(at)) = hit {
            id(at).map(Touched::Room)
        } else if let Some(HitId::BarRoom(at)) = hit {
            id(at).map(Touched::BarRoom)
        } else {
            None
        };
        touched.unwrap_or(Touched::NoRoom)
    }

    /// A click that a touch became, which had begun on `touched`.
    pub fn on_touch(&mut self, mouse: MouseEvent, touched: Touched) {
        self.touched = Some(touched);
        self.on_event(InputEvent::Mouse(mouse));
        self.touched = None;
    }

    /// What `mouse` is for, with `hit` at its place now. A finger that came down on a room means
    /// that one: nothing at all if it is gone from the list, or if a window has come over it. And one
    /// that came down elsewhere means no room that has come under it since.
    pub(super) fn is_meant_for(&self, mouse: &MouseEvent, hit: Option<HitId>) -> Option<HitId> {
        let at = |id: &str| self.rooms.iter().position(|room| room.id == id);
        let now = match self.touched.as_ref() {
            None => return hit,
            Some(Touched::NoRoom) => {
                return hit.filter(|hit| !matches!(hit, HitId::Room(_) | HitId::BarRoom(_)));
            }
            Some(Touched::Room(id)) => at(id).map(HitId::Room),
            Some(Touched::BarRoom(id)) => at(id).map(HitId::BarRoom),
        };
        now.filter(|_| !self.hits.is_covered(mouse.column, mouse.row))
    }
}

#[cfg(test)]
mod tests;
