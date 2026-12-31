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
//! between, it is done once more, which costs nothing. While a list is on its way that is not to be
//! taken, the room is not done either ([`super::on_its_way`]).
//!
//! When it is looked at: before the sync begins ([`LateMembers::begin`]), with every sync answer
//! ([`LateMembers::see_who_is_encrypted`]), when a room is opened, before something goes into a send queue
//! (`Turn::write`) or out past it ([`LateMembers::see_to`]), and as soon as the user has turned encryption
//! on (`Door::turned_encryption_on`). While it is not known whether a room is encrypted, nothing is
//! done: who comes and goes is looked at there as in an encrypted one. Reactions need none of it: the
//! SDK does not encrypt them.
//!
//! What stays: what lies in a send queue already as the SDK takes in that the room is encrypted, and goes
//! out before that answer is looked at here, goes by the old list. A room that was left and joined
//! again within answers that were missed here counts as done.

use std::collections::HashSet;

use matrix_sdk::ruma::OwnedRoomId;
use matrix_sdk::sync::RoomUpdates;
use matrix_sdk::{Client, Room, RoomState, StateChanges};

use super::{LateMembers, give_up};
use crate::logsafe;

/// Where the rooms that are done are kept in the store of the session, as a JSON list of their ids.
pub(super) const DONE: &[u8] = b"matrix-rat.members-since-encrypted";

/// The most rooms that are kept. The list of any beyond them is given up once in each session.
const MOST: usize = 5000;

/// The most that is read: [`MOST`] ids of 255 bytes, with what JSON puts around them.
const MAX_BYTES: usize = MOST * 258 + 2;

#[derive(Default)]
pub(super) struct SinceEncrypted {
    /// The rooms that are done. `None` where there is no session ([`LateMembers::begin`]): nothing is
    /// looked at then. No more than the SDK knows.
    done: Option<HashSet<OwnedRoomId>>,
    /// The store has others as done.
    changed: bool,
    /// Some rooms could not be seen to: the next look is at all of them.
    unfinished: bool,
}

impl SinceEncrypted {
    /// `room` is done. (If the store has as many as it is to keep, nothing changes there.)
    fn add(&mut self, room: OwnedRoomId) {
        if let Some(done) = &mut self.done {
            self.changed |= done.len() < MOST;
            done.insert(room);
        }
    }

    /// Only those that `stay` are done: if the user comes back to a room, it is one like any other.
    fn keep(&mut self, stay: impl Fn(&OwnedRoomId) -> bool) {
        if let Some(done) = &mut self.done {
            let before = done.len();
            done.retain(stay);
            self.changed |= done.len() < before;
        }
    }

    /// Those of `rooms` that are encrypted and not done.
    fn new_ones(&self, rooms: Vec<Room>) -> Vec<Room> {
        let Some(done) = &self.done else {
            return Vec::new();
        };
        let is_new = |room: &Room| {
            room.encryption_state().is_encrypted()
                && is_joined(room)
                && !done.contains(room.room_id())
        };
        rooms.into_iter().filter(is_new).collect()
    }
}

impl LateMembers {
    /// Reads which rooms are done, and sees to all the others. Before the sync begins and before
    /// anything goes out.
    pub(in crate::matrix) async fn begin(&self, client: &Client) {
        let mut since = self.since_encrypted.lock().await;
        let (done, damaged) = read(client).await;
        *since = SinceEncrypted {
            done: Some(done),
            changed: damaged,
            unfinished: false,
        };
        since.keep(|room| is_in(client, room));
        self.see_to_new_ones(&mut since, client, client.joined_rooms(), true)
            .await;
    }

    /// Sees to the rooms that `news`, a sync answer, is about, and forgets those that the user is not
    /// in any more.
    pub(super) async fn see_who_is_encrypted(&self, client: &Client, news: &RoomUpdates) {
        let mut since = self.since_encrypted.lock().await;
        since.keep(|room| {
            !(news.left.contains_key(room)
                || news.invited.contains_key(room)
                || news.knocked.contains_key(room))
        });
        let rooms = news.joined.keys();
        let rooms = rooms.filter_map(|room| client.get_room(room)).collect();
        self.see_to_new_ones(&mut since, client, rooms, false).await;
    }

    /// Sees to all rooms, and forgets those that the user is not in: answers were missed.
    pub(super) async fn see_to_all_encrypted(&self, client: &Client) {
        let mut since = self.since_encrypted.lock().await;
        since.keep(|room| is_in(client, room));
        // Before the look: a room that is noted now is done, whatever list comes after that.
        self.nobody_looked();
        self.see_to_new_ones(&mut since, client, client.joined_rooms(), false)
            .await;
    }

    /// Gives up the list of `room` if it is encrypted and not done yet.
    pub(in crate::matrix) async fn see_to_if_encrypted(&self, room: &Room) {
        let mut since = self.since_encrypted.lock().await;
        let client = room.client();
        // On the heap: whatever sends something waits for this, and for more than a look only once.
        Box::pin(self.see_to_new_ones(&mut since, &client, vec![room.clone()], false)).await;
    }

    /// Gives up the list of `room`, which is encrypted by now, whether the store knows that or not.
    pub(in crate::matrix) async fn give_up_since_encrypted(&self, room: &Room) {
        self.see_to_if_encrypted(room).await;
        // (If the store does not know it yet: there was nothing to see to.)
        self.give_up_list(room).await;
    }

    async fn see_to_new_ones(
        &self,
        since: &mut SinceEncrypted,
        client: &Client,
        rooms: Vec<Room>,
        at_the_start: bool,
    ) {
        let rooms = if since.unfinished {
            client.joined_rooms()
        } else {
            rooms
        };
        let new = since.new_ones(rooms);
        // Until they are seen to. (So it stays if whoever asked is stopped before the end.)
        since.unfinished = !new.is_empty();
        // Nothing is saved now. (Whoever has the stores by then may have seen to them.)
        if self.is_fenced() {
            return;
        }
        // Saved also where the list counts as missing already: that may be known here alone.
        if at_the_start {
            since.unfinished = !self.save_all_given_up(client, &new).await;
            if !since.unfinished {
                for room in new {
                    since.add(room.room_id().to_owned());
                }
            }
        } else {
            let mut all_saved = true;
            for room in new {
                // Asked first: what is asked for after that is of a time after the encryption.
                let another_comes = self.comes_unheard(room.room_id());
                give_up(&room);
                if !another_comes && self.save_given_up(&room).await {
                    since.add(room.room_id().to_owned());
                } else {
                    all_saved = false;
                }
            }
            since.unfinished = !all_saved;
        }
        if since.changed
            && !self.is_fenced()
            && let Some(done) = &since.done
        {
            since.changed = !write(client, done).await;
        }
    }

    /// Gives up the lists of all `rooms` and saves that in one go: after an update these may be
    /// hundreds. Only before the sync begins, as nobody else changes what is known of a room then.
    async fn save_all_given_up(&self, client: &Client, rooms: &[Room]) -> bool {
        if rooms.is_empty() {
            return true;
        }
        let mut changes = StateChanges::default();
        for room in rooms {
            give_up(room);
            changes.add_room(room.clone_info());
        }
        let saved = client.state_store().save_changes(&changes).await;
        if let Err(err) = &saved {
            tracing::warn!(
                why = %logsafe::kind(err),
                "could not save that the members of encrypted rooms are to be fetched"
            );
        }
        saved.is_ok()
    }
}

fn is_joined(room: &Room) -> bool {
    room.state() == RoomState::Joined
}

fn is_in(client: &Client, room: &OwnedRoomId) -> bool {
    client.get_room(room).is_some_and(|room| is_joined(&room))
}

/// The rooms that are done, and whether the note of them is damaged. If it cannot be read, none is:
/// that costs a fetch for each room that is written in.
async fn read(client: &Client) -> (HashSet<OwnedRoomId>, bool) {
    let bytes = match client.state_store().get_custom_value(DONE).await {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Default::default(),
        Err(err) => {
            tracing::warn!(
                why = %logsafe::kind(&err),
                "could not read whose members were looked at since they are encrypted"
            );
            return Default::default();
        }
    };
    let rooms = (bytes.len() <= MAX_BYTES).then(|| serde_json::from_slice(&bytes).ok());
    if let Some(rooms) = rooms.flatten() {
        return (rooms, false);
    }
    tracing::warn!("the note of the encrypted rooms is damaged: it is made anew");
    (HashSet::new(), true)
}

/// Whether that could be done.
async fn write(client: &Client, done: &HashSet<OwnedRoomId>) -> bool {
    let rooms: Vec<_> = done.iter().take(MOST).collect();
    let Ok(bytes) = serde_json::to_vec(&rooms) else {
        return false;
    };
    let store = client.state_store();
    let written = store.set_custom_value_no_read(DONE, bytes).await;
    if let Err(err) = &written {
        tracing::warn!(
            why = %logsafe::kind(err),
            "could not note whose members were looked at since they are encrypted"
        );
    }
    written.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_note_is_not_written_again_for_every_new_room() {
        let room = |n: usize| OwnedRoomId::try_from(format!("!{n}:localhost")).unwrap();
        let mut since = SinceEncrypted {
            done: Some((1..MOST).map(room).collect()),
            ..Default::default()
        };
        since.add(room(MOST));
        assert!(std::mem::take(&mut since.changed));
        since.add(room(MOST + 1));
        assert!(!since.changed);
        assert_eq!(since.done.as_ref().map(HashSet::len), Some(MOST + 1));
        since.keep(|it| *it != room(1));
        assert!(since.changed);
    }
}
