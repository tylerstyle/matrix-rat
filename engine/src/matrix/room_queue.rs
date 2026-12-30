//! Rooms that wait for their turn, each of them once ([`RoomQueue`]).
//!
//! What is to be done in many rooms (a name to be read, messages to be counted) is done in a few
//! at a time, and the others wait here. A room that is said again while it waits keeps its place
//! and gets no second one: a server that speaks of one room a hundred times would have the same
//! work done a hundred times, and there would be no bound to how many wait.
//!
//! A room that the user leaves meanwhile stays: whoever takes the next one asks how that is by
//! then. (The user may be in it again.)

use std::collections::{HashMap, VecDeque};

use matrix_sdk::ruma::OwnedRoomId;

pub(super) struct RoomQueue<T> {
    /// Exactly those in [`Self::rooms`], each once.
    order: VecDeque<OwnedRoomId>,
    /// What was said with each of them last.
    rooms: HashMap<OwnedRoomId, T>,
}

impl<T> Default for RoomQueue<T> {
    fn default() -> Self {
        Self {
            order: VecDeque::new(),
            rooms: HashMap::new(),
        }
    }
}

impl<T> RoomQueue<T> {
    /// The room waits from now on behind the others, or goes on waiting where it is. `with` it
    /// takes the place of what was said before.
    pub fn push(&mut self, id: OwnedRoomId, with: T) {
        if self.rooms.insert(id.clone(), with).is_none() {
            self.order.push_back(id);
        }
    }

    pub fn pop(&mut self) -> Option<(OwnedRoomId, T)> {
        let id = self.order.pop_front()?;
        let with = self.rooms.remove(&id)?;
        Some((id, with))
    }

    pub fn clear(&mut self) {
        self.order.clear();
        self.rooms.clear();
    }

    /// Takes them all out, in their order.
    pub fn take(&mut self) -> VecDeque<OwnedRoomId> {
        self.rooms.clear();
        std::mem::take(&mut self.order)
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        assert_eq!(self.order.len(), self.rooms.len());
        self.order.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: usize) -> OwnedRoomId {
        format!("!r{n}:localhost").try_into().unwrap()
    }

    #[test]
    fn a_room_that_is_said_again_keeps_its_place_and_has_one_turn() {
        let mut queue = RoomQueue::default();
        for (n, with) in [(0, "a"), (1, "b"), (0, "c"), (2, "d"), (0, "e")] {
            queue.push(id(n), with);
        }
        assert_eq!(queue.len(), 3);
        assert_eq!(queue.pop(), Some((id(0), "e")));
        // After its turn it waits behind the others.
        queue.push(id(0), "f");
        let rest: Vec<_> = std::iter::from_fn(|| queue.pop()).collect();
        assert_eq!(rest, [(id(1), "b"), (id(2), "d"), (id(0), "f")]);
        assert_eq!(queue.len(), 0);
    }

    #[test]
    fn a_queue_that_was_emptied_takes_the_same_rooms_again() {
        let mut queue = RoomQueue::default();
        queue.push(id(0), ());
        queue.push(id(1), ());
        assert_eq!(queue.take(), [id(0), id(1)]);
        assert_eq!(queue.len(), 0);
        queue.push(id(1), ());
        assert_eq!(queue.len(), 1);
        queue.clear();
        queue.push(id(1), ());
        assert_eq!(queue.pop(), Some((id(1), ())));
        assert_eq!(queue.pop(), None);
    }
}
