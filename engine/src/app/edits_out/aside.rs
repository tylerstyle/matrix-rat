//! The changes of a message that the user has just deleted. There is nothing left to change, so they count
//! for nothing: the message box is free, and no question before a logout is asked for them. But a deletion
//! can fail, as the server refuses it, say. Then the message is still there, and they are, too
//! ([`EditsOut::is_not_deleted`]).
//!
//! That a deletion is done is nowhere said. So the last ones are here until the session ends, and what
//! becomes of them meanwhile is noted.

use std::collections::VecDeque;

use super::{Change, EditsOut};
use crate::matrix::NotedEdit;
use crate::model::ItemRef;

/// How many are here at most.
const MOST: usize = 20;

/// Where a change was in [`EditsOut`], or would be by now.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    Out,
    Noted,
    Kept,
}

/// (No `Debug`: what somebody wrote is theirs.)
#[derive(PartialEq)]
struct Aside {
    /// The number it was sent with.
    send: u64,
    place: Place,
    change: Change,
}

/// The first one deleted first.
#[derive(Default, PartialEq)]
pub(super) struct AllAside(VecDeque<Aside>);

impl AllAside {
    fn add(&mut self, send: u64, place: Place, change: Change) {
        if self.0.len() == MOST {
            self.0.pop_front();
        }
        self.0.push_back(Aside {
            send,
            place,
            change,
        });
    }

    fn get(&mut self, send: u64) -> Option<&mut Aside> {
        self.0.iter_mut().find(|it| it.send == send)
    }

    /// Number `send` is in the send queue: nothing is left to come back. (One that was not sent is not
    /// taken back by that, as in [`EditsOut::queued`].)
    pub(super) fn queued(&mut self, send: u64) {
        self.in_store(send);
        self.0
            .retain(|it| it.send != send || it.place == Place::Kept);
    }

    pub(super) fn is_noted(&mut self, noted: &NotedEdit) {
        self.in_store(noted.send);
        if let Some(it) = self.get(noted.send)
            && it.place == Place::Noted
        {
            it.change.noted = Some(noted.clone());
        }
    }

    /// Number `send`, which was with the worker, is in the store: an earlier change of the same message
    /// must not undo it.
    fn in_store(&mut self, send: u64) {
        if let Some(it) = self.get(send)
            && it.place == Place::Out
        {
            it.place = Place::Noted;
            let item = it.change.item.clone();
            self.0
                .retain(|it| it.send >= send || it.change.item != item);
        }
    }

    /// The user throws away what of `item` is in the store: see [`EditsOut::thrown_away`].
    pub(super) fn thrown_away(&mut self, item: &ItemRef) {
        self.0
            .retain(|it| it.place != Place::Noted || it.change.item != *item);
    }

    /// Number `send` was not sent, or may not have been.
    pub(super) fn not_sent(&mut self, send: u64) {
        if let Some(it) = self.get(send) {
            it.place = Place::Kept;
        }
    }

    /// The worker that had them is gone.
    pub(super) fn none_is_out(&mut self) {
        for it in self.0.iter_mut().filter(|it| it.place == Place::Out) {
            it.place = Place::Kept;
        }
    }

    /// The message that was `waited` is `sent` now, and what had that `number` in the send queue is out.
    pub(super) fn follow(&mut self, number: &str, waited: &ItemRef, sent: &ItemRef) {
        self.0.retain(|it| !it.change.is_noted_as(number));
        for it in self.0.iter_mut().filter(|it| it.change.item == *waited) {
            it.change.item = sent.clone();
        }
    }

    pub(super) fn forget_room(&mut self, room_id: &str) {
        self.0.retain(|it| it.change.scope.0 != room_id);
    }
}

impl EditsOut {
    /// Our message `item` was deleted here, or is not to be sent: nothing is left to change.
    pub(in crate::app) fn is_deleted(&mut self, item: &ItemRef) {
        let item = self.by_its_id(item.clone());
        let all = [
            (Place::Out, &mut self.out),
            (Place::Noted, &mut self.noted),
            (Place::Kept, &mut self.kept),
        ];
        let mut its = Vec::new();
        for (place, all) in all {
            let of_it = all.extract_if(.., |_, change| change.item == item);
            its.extend(of_it.map(|(send, change)| (send, place, change)));
        }
        // Where there are too many, the oldest goes first, also of one message.
        its.sort_by_key(|(send, ..)| *send);
        for (send, place, change) in its {
            self.aside.add(send, place, change);
        }
    }

    /// But it was not, or the user keeps it after all: its changes are where they were. Says which of
    /// them are only noted: somebody has to look what became of those.
    pub(in crate::app) fn is_not_deleted(&mut self, item: &ItemRef) -> Vec<NotedEdit> {
        let item = self.by_its_id(item.clone());
        let (back, stay) = std::mem::take(&mut self.aside.0)
            .into_iter()
            .partition(|it| it.change.item == item);
        self.aside.0 = stay;
        let mut are_noted = Vec::new();
        for Aside {
            send,
            place,
            change,
        } in back
        {
            // The user may have changed the message again since.
            if self.is_later_here(send, &change.item) {
                continue;
            }
            match place {
                Place::Out => {
                    self.out.insert(send, change);
                }
                Place::Noted => {
                    are_noted.extend(change.noted.clone());
                    self.noted.insert(send, change);
                }
                Place::Kept => {
                    self.keep(send, change);
                }
            }
        }
        are_noted
    }
}
