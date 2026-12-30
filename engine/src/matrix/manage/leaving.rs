//! Which rooms go when one is left, and leaving one of them.
//!
//! An invitation is declined, and a request to join taken back, for that one room. A room
//! that the user is in is left together with the older rooms it replaced, as far as the
//! user is in them: the room list shows only the newest. For that both rooms have to say
//! so, the newer one in its creation and the older one in its tombstone, just as for the
//! list (see [`crate::replaced`]).
//!
//! Each room is left by a request of its own, and nothing else is left with it.

use matrix_sdk::ruma::OwnedRoomId;
use matrix_sdk::ruma::api::client::membership::leave_room;
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::{Room, RoomState};

use super::{Failed, STEPS, failed};
use crate::matrix::crypto_handle::CryptoHandle;
use crate::matrix::left::LeftRooms;
use crate::matrix::requests;
use crate::replaced::{Links, older_versions};
use crate::rt;
use crate::way_out::WayOut;

#[cfg(all(test, not(target_family = "wasm")))]
mod tests;

/// The rooms that go along when `room` is left, the newest first.
pub(in crate::matrix) fn older_rooms(room: &Room) -> Vec<Room> {
    let client = room.client();
    let joined = |id: &OwnedRoomId| {
        let room = client.get_room(id);
        room.filter(|room| room.state() == RoomState::Joined)
    };
    let older = older_versions(&room.room_id().to_owned(), |id| {
        let room = joined(id)?;
        Some(Links {
            replaced: room.predecessor_room().map(|older| older.room_id),
            goes_on_in: room.successor_room().map(|newer| newer.room_id),
        })
    });
    older.iter().filter_map(joined).collect()
}

/// What leaving a room needs of the session.
pub(super) struct Leaving {
    /// The way to the SDK's own note of the rooms.
    pub crypto: CryptoHandle,
    pub left: LeftRooms,
}

impl Leaving {
    /// Leaves `room`, declines the invitation to it, or takes back the request to join it: this
    /// one alone. From then on it counts as left here, before the sync says so. `way` is only
    /// for the words when that does not work.
    pub async fn leave(&self, room: &Room, way: WayOut) -> Result<(), Failed> {
        let is_out = || matches!(room.state(), RoomState::Left | RoomState::Banned);
        if !is_out() {
            let mut let_go = false;
            let leave = async {
                let request = leave_room::v3::Request::new(room.room_id().to_owned());
                if let Err(err) = room.client().send(request).await
                    // Refused is who is not in the room.
                    && err.client_api_error_kind() != Some(&ErrorKind::Forbidden)
                {
                    return Err(matrix_sdk::Error::from(err));
                }
                let_go = true;
                self.crypto.room_left(room.room_id()).await;
                Ok(())
            };
            match rt::timeout(STEPS, leave).await {
                Ok(Ok(())) => {}
                // Out all the same: only the note of it got stuck, or the sync has told of it.
                Ok(Err(_)) | Err(_) if let_go || is_out() => {}
                Ok(Err(err)) => return Err(failed(way.refused(), &err)),
                Err(_) => return Err(requests::unsure(way.unsure()).into()),
            }
        }
        // Remembered, so that a sync answer that was on its way cannot bring the room back as
        // one the user is in.
        self.left.mark(room.room_id());
        Ok(())
    }
}
