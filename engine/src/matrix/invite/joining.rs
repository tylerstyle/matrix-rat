//! The other side: the user accepts an invitation, and joins the room.
//!
//! The SDK does more than that in one go, and returns an error if any of it fails. [`went_in`]
//! says whether the account is in the room all the same.

use matrix_sdk::{Room, RoomState};

use crate::matrix::invited;
use crate::matrix::own_lists::{DirectChats, NotChanged};

/// Joins `room` (accepts its invitation). `Err` if it was not even tried.
pub(in crate::matrix) async fn join(
    room: &Room,
    direct: &DirectChats,
) -> Result<matrix_sdk::Result<()>, NotChanged> {
    invited::readable(room, invited::PATIENCE).await;
    let before = room.state();
    let join = async {
        match room.join().await {
            Err(err) if went_in(before, room, &err) => Ok(()),
            joined => joined,
        }
    };
    direct.joining(&room.client(), room.room_id(), join).await
}

/// Whether a join that failed with `err` put the account into `room` all the same;
/// `before` is the room's state before it (one that was joined already tells nothing).
///
/// Once in, the SDK marks the room as a direct chat if it is one, and takes the keys to
/// past messages that came with the invitation. When one of these fails it returns that
/// error in place of the room it joined.
pub(in crate::matrix) fn went_in(before: RoomState, room: &Room, err: &matrix_sdk::Error) -> bool {
    let joined = before != RoomState::Joined && room.state() == RoomState::Joined;
    if joined {
        tracing::warn!(why = %crate::logsafe::kind(err), "joined a room, but not all that follows was done");
    }
    joined
}

#[cfg(test)]
mod tests;
