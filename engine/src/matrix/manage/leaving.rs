//! Which rooms go when one is left, and leaving one of them.
//!
//! An invitation is declined, and a request to join taken back, for that one room. A room
//! that the user is in is left together with the older rooms it replaced, as far as the
//! user is in them: the room list shows only the newest. For that both rooms have to say
//! so, the newer one in its creation and the older one in its tombstone, just as for the
//! list (see [`crate::replaced`]).
//!
//! Each room is left by a request of its own, and nothing else is left with it.

use std::collections::HashSet;

use matrix_sdk::ruma::api::client::membership::leave_room;
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use matrix_sdk::{Room, RoomState};

use super::{Failed, STEPS, failed};
use crate::matrix::crypto_handle::CryptoHandle;
use crate::matrix::left::LeftRooms;
use crate::matrix::requests;
use crate::replaced::CHAIN_MAX;
use crate::rt;
use crate::way_out::WayOut;

#[cfg(all(test, not(target_family = "wasm")))]
mod tests;

/// The rooms that go along when `room` is left, the newest first.
pub(super) fn older_rooms(room: &Room) -> Vec<Room> {
    let client = room.client();
    let older = back_from(room.room_id(), |newer| {
        replaced_by_it(&client.get_room(newer)?)
    });
    let older = older.iter().filter_map(|older| client.get_room(older));
    older.collect()
}

/// The room that `newer` replaced, if both say so and we are in both.
fn replaced_by_it(newer: &Room) -> Option<OwnedRoomId> {
    let older = newer.predecessor_room()?.room_id;
    let older = newer.client().get_room(&older)?;
    let goes_on_in = older.successor_room()?.room_id;
    let in_both = [newer, &older]
        .iter()
        .all(|room| room.state() == RoomState::Joined);
    (in_both && goes_on_in == newer.room_id()).then(|| older.room_id().to_owned())
}

/// Goes back from the room `newest` to the one `before` it, and so on: to each room once, and
/// not to more than [`CHAIN_MAX`]: those are the ones that the room list leaves out.
fn back_from(newest: &RoomId, before: impl Fn(&RoomId) -> Option<OwnedRoomId>) -> Vec<OwnedRoomId> {
    let mut seen = HashSet::from([newest.to_owned()]);
    let mut older: Vec<OwnedRoomId> = Vec::new();
    while older.len() < CHAIN_MAX {
        let at = older.last().map_or(newest, |last| last);
        match before(at) {
            Some(next) if seen.insert(next.clone()) => older.push(next),
            Some(_) | None => break,
        }
    }
    older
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
