//! The rooms that a question about what waits is asked for: all of them before a logout, and
//! before a room is left that one, with the older versions of it that are left, too.

use matrix_sdk::Client;
use matrix_sdk::ruma::{OwnedRoomId, RoomId};

use crate::matrix::manage::older_rooms;

pub(in crate::matrix) enum Which {
    All,
    These(Vec<OwnedRoomId>),
}

impl Which {
    /// What goes when `room` is left; without one, all.
    pub(in crate::matrix) fn go_with(client: &Client, room: Option<&str>) -> Self {
        let Some(room) = room else {
            return Self::All;
        };
        // (What is no id is no room, and nothing waits there.)
        let mut rooms: Vec<OwnedRoomId> = RoomId::parse(room).into_iter().collect();
        let left = rooms.first().and_then(|room| client.get_room(room));
        let older = left.iter().flat_map(older_rooms);
        rooms.extend(older.map(|older| older.room_id().to_owned()));
        Self::These(rooms)
    }

    pub(in crate::matrix) fn has(&self, room: &RoomId) -> bool {
        match self {
            Self::All => true,
            Self::These(rooms) => rooms.iter().any(|this| this == room),
        }
    }
}
