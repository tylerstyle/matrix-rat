//! A list of members that is on its way while nobody looks who comes and goes.
//!
//! In a room that is known not to be encrypted nobody does ([`LateMembers::heard`]). A list that was
//! asked for there may lack whoever came since, and it counts as whole when it is there. If the
//! room becomes encrypted meanwhile, it is not to be taken for the keys. So it is known here that
//! it is on its way: as long as it is, its room is not done ([`super::since_encrypted`]), also if the
//! app ends, and once it came it is given up.
//!
//! So whatever has the SDK load a list goes through [`LateMembers::while_a_list_comes`]: that is asked
//! for (`Door::load_members`, the names in an open room), or comes with something else (an invitation
//! to a direct chat that is accepted, a person who is asked to verify). The SDK also loads one
//! right before it encrypts a message, but by then it knows the room as encrypted.
//!
//! What stays: a message that waits for just such a list goes by it. The next one does not.

use std::future::Future;

use matrix_sdk::Room;
use matrix_sdk::ruma::{OwnedRoomId, RoomId};

use super::{LateMembers, may_be_encrypted};

#[derive(Default)]
pub(super) struct OnItsWay {
    /// How many wait for it.
    pub(super) waiting: usize,
    /// Somebody may have come or gone since it was asked for, and nobody looked.
    pub(super) unheard: bool,
}

impl LateMembers {
    /// Does `work`, in the course of which the SDK may load the list of `room`.
    ///
    /// The work is on the heap: an `async fn` that takes a future and waits for it holds it twice, so a
    /// few of them one in the other hold many times the work, and all of that lies on the worker's
    /// stack as a command begins.
    pub(in crate::matrix) fn while_a_list_comes<T>(
        &self,
        room: &Room,
        work: impl Future<Output = T>,
    ) -> impl Future<Output = T> {
        let work = Box::pin(work);
        async move {
            let waits = Waits::begin(self, room);
            let done = work.await;
            let unheard = self.comes_unheard(room.room_id());
            drop(waits);
            if unheard && may_be_encrypted(room) {
                self.give_up_since_encrypted(room).await;
            }
            done
        }
    }

    /// Whether a list of `room` is on its way that may lack somebody nobody heard of.
    pub(super) fn comes_unheard(&self, room: &RoomId) -> bool {
        let known = self.known();
        known.on_its_way.get(room).is_some_and(|list| list.unheard)
    }

    /// An answer tells of `room`, and nobody looks who came or went by it.
    pub(super) fn nobody_looks(&self, room: &RoomId) {
        if let Some(list) = self.known().on_its_way.get_mut(room) {
            list.unheard = true;
        }
    }

    /// Answers were missed, so nobody looked in any room.
    pub(super) fn nobody_looked(&self) {
        for list in self.known().on_its_way.values_mut() {
            list.unheard = true;
        }
    }
}

/// Somebody who waits for a list, until this is dropped.
struct Waits {
    late_members: LateMembers,
    room: OwnedRoomId,
}

impl Waits {
    fn begin(late_members: &LateMembers, room: &Room) -> Self {
        let id = room.room_id().to_owned();
        let mut known = late_members.known();
        let list = known.on_its_way.entry(id.clone()).or_default();
        list.waiting += 1;
        list.unheard |= !may_be_encrypted(room);
        drop(known);
        Self {
            late_members: late_members.clone(),
            room: id,
        }
    }
}

impl Drop for Waits {
    fn drop(&mut self) {
        let mut known = self.late_members.known();
        if let Some(list) = known.on_its_way.get_mut(&self.room) {
            list.waiting -= 1;
            if list.waiting == 0 {
                known.on_its_way.remove(&self.room);
            }
        }
    }
}
