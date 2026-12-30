//! What goes out without a turn in the lane of its room: a reaction and a deletion, until the send
//! queue or the server has them, and what goes to the server past the queue, the end of a poll and a
//! message that is forwarded (whose file may be on its way for minutes). The app has nothing of them
//! that it could show as not sent, so the question before a logout, or before a room is left, hears
//! of them from here.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use matrix_sdk::ruma::RoomId;

use crate::locks::lock_or_recover;
use crate::matrix::waited::Which;

/// How many are on their way, by room.
#[derive(Clone, Default)]
pub(super) struct Beside(Arc<Mutex<HashMap<String, usize>>>);

/// One is on its way as long as this is kept: whoever sends it takes it along, and however that
/// ends it is over then.
pub(super) struct OnItsWay {
    beside: Beside,
    room_id: String,
}

impl Beside {
    /// One goes out in the room `room_id`.
    pub(super) fn goes(&self, room_id: &str) -> OnItsWay {
        let room_id = room_id.to_owned();
        let mut rooms = lock_or_recover(&self.0);
        *rooms.entry(room_id.clone()).or_default() += 1;
        let beside = self.clone();
        OnItsWay { beside, room_id }
    }

    /// Whether one is on its way in `which` rooms.
    pub(super) fn waits(&self, which: &Which) -> bool {
        let rooms = lock_or_recover(&self.0);
        let mut rooms = rooms.keys().filter_map(|room| RoomId::parse(room).ok());
        rooms.any(|room| which.has(&room))
    }
}

impl Drop for OnItsWay {
    fn drop(&mut self) {
        let mut rooms = lock_or_recover(&self.beside.0);
        match rooms.get_mut(&self.room_id) {
            Some(n) if *n > 1 => *n -= 1,
            _ => {
                rooms.remove(&self.room_id);
            }
        }
    }
}
