//! The list of members of every encrypted room is given up once since the room is encrypted.
//!
//! In a room that is known not to be encrypted nobody is given a key, and who comes and goes there is
//! not looked at (see [`LateMembers::heard`]). Its list stays as it was fetched, and counts as whole.
//! When encryption is turned on the SDK takes that list as it is: the key of the next message goes to
//! whoever is in it. The server's counts do not always tell ([`LateMembers::compare`]): where one came
//! and another went they are the same as before.
//!
//! So there is one rule: an encrypted room whose list was not given up since it is encrypted gets it
//! given up. It is fetched then before the next message, and nobody asks before that. For which
//! rooms this was done is kept in the store ([`DONE`]). A room whose encryption was turned on while the app
//! was closed, one that was encrypted before the app kept this, and one where the app ended half way
//! are not among them, so all of these are the same case.
//!
//! First the list is given up and that is saved, then the room is noted as done. If the app ends in
//! between, it is done once more, which costs nothing.
//!
//! When it is looked at: before the sync begins ([`LateMembers::begin`]), with every sync answer
//! ([`LateMembers::see_who_is_encrypted`]), when a room is opened or something goes out past the send queues
//! ([`LateMembers::compare`]), and as soon as the user has turned encryption on
//! (`Door::turned_encryption_on`). While it is not known whether a room is encrypted, nothing is done:
//! who comes and goes is looked at there as in an encrypted one.

use std::collections::HashSet;

use matrix_sdk::ruma::OwnedRoomId;
use matrix_sdk::sync::RoomUpdates;
use matrix_sdk::{Client, Room, RoomState};

use super::{LateMembers, give_up};
use crate::logsafe;

/// Where the rooms that are done are kept in the store of the session, as a JSON list of their ids.
pub(super) const DONE: &[u8] = b"matrix-rat.members-since-encrypted";

/// The most rooms that are kept. The list of any beyond them is given up once in each session.
const MOST: usize = 10_000;

/// The most that is read: [`MOST`] ids of 255 bytes, with what JSON puts around them.
const MAX_BYTES: usize = MOST * 258 + 2;

#[derive(Default)]
pub(super) struct SinceEncrypted {
    /// The rooms that are done. `None` where there is no session ([`LateMembers::begin`]): nothing is
    /// looked at then. No more than the SDK knows.
    done: Option<HashSet<OwnedRoomId>>,
    /// Some rooms could not be seen to: the next look is at all of them.
    unfinished: bool,
}

impl LateMembers {
    /// Reads which rooms are done, and sees to all the others. Before the sync begins and before
    /// anything goes out.
    pub(in crate::matrix) async fn begin(&self, client: &Client) {
        let mut done = read(client).await;
        // (One that the user left is forgotten: if they come back, it is a room like any other.)
        done.retain(|room| client.get_room(room).is_some_and(|room| is_joined(&room)));
        self.since_encrypted.lock().await.done = Some(done);
        self.see_to_encrypted(client, client.joined_rooms()).await;
    }

    /// Sees to the rooms that `news`, a sync answer, is about, and forgets those that the user is not
    /// in any more.
    pub(super) async fn see_who_is_encrypted(&self, client: &Client, news: &RoomUpdates) {
        let gone = news.left.keys().chain(news.invited.keys());
        let gone: Vec<_> = gone.chain(news.knocked.keys()).collect();
        if !gone.is_empty()
            && let Some(done) = &mut self.since_encrypted.lock().await.done
        {
            let before = done.len();
            for room in gone {
                done.remove(room);
            }
            if done.len() < before && !self.is_fenced() {
                write(client, done).await;
            }
        }
        let rooms = news.joined.keys();
        let rooms = rooms.filter_map(|room| client.get_room(room)).collect();
        self.see_to_encrypted(client, rooms).await;
    }

    /// Gives up the list of `room` if it is encrypted and not done yet.
    pub(in crate::matrix) async fn see_to_if_encrypted(&self, room: &Room) {
        self.see_to_encrypted(&room.client(), vec![room.clone()])
            .await;
    }

    /// The same for each of `rooms`.
    pub(super) async fn see_to_encrypted(&self, client: &Client, rooms: Vec<Room>) {
        let mut since = self.since_encrypted.lock().await;
        let SinceEncrypted {
            done: Some(done),
            unfinished,
        } = &mut *since
        else {
            return;
        };
        let rooms = if *unfinished {
            client.joined_rooms()
        } else {
            rooms
        };
        let is_new = |room: &Room| {
            room.encryption_state().is_encrypted()
                && is_joined(room)
                && !done.contains(room.room_id())
        };
        let new: Vec<Room> = rooms.into_iter().filter(is_new).collect();
        if new.is_empty() {
            *unfinished = false;
            return;
        }
        // Nothing is saved now. (Whoever has the stores by then may have seen to them.)
        if self.is_fenced() {
            *unfinished = true;
            return;
        }
        // One that could not be saved is given up already, and is to be saved all the same.
        let again = std::mem::take(unfinished);
        for room in new {
            if (give_up(&room) || again) && !self.save_given_up(&room).await {
                *unfinished = true;
            } else {
                done.insert(room.room_id().to_owned());
            }
        }
        if !self.is_fenced() {
            write(client, done).await;
        }
    }
}

fn is_joined(room: &Room) -> bool {
    room.state() == RoomState::Joined
}

/// The rooms that are done. If that cannot be read, none is: that costs a fetch for each room that is
/// written in.
async fn read(client: &Client) -> HashSet<OwnedRoomId> {
    let bytes = match client.state_store().get_custom_value(DONE).await {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return HashSet::new(),
        Err(err) => {
            tracing::warn!(
                why = %logsafe::kind(&err),
                "could not read whose members were looked at since they are encrypted"
            );
            return HashSet::new();
        }
    };
    let rooms = (bytes.len() <= MAX_BYTES).then(|| serde_json::from_slice(&bytes).ok());
    rooms.flatten().unwrap_or_else(|| {
        tracing::warn!("the note of the encrypted rooms is damaged: it is made anew");
        HashSet::new()
    })
}

async fn write(client: &Client, done: &HashSet<OwnedRoomId>) {
    let rooms: Vec<_> = done.iter().take(MOST).collect();
    let Ok(bytes) = serde_json::to_vec(&rooms) else {
        return;
    };
    let store = client.state_store();
    if let Err(err) = store.set_custom_value_no_read(DONE, bytes).await {
        tracing::warn!(
            why = %logsafe::kind(&err),
            "could not note whose members were looked at since they are encrypted"
        );
    }
}
