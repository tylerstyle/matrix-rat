//! What has left the message box and is not in the send queue yet, where the worker counts: files,
//! which the app counts itself, and texts and changes, of which it only says that there are some.
//!
//! What goes over into the queue is kept here no longer, and the worker has it only the next time it
//! looks. In between nothing must be missing, or whoever leaves then reads that nothing is lost. So
//! the room is remembered ([`Over`]): something waits there, though nobody knows how much, until the
//! worker has looked again, which it is asked for at once.

use std::collections::HashMap;

use super::{App, Rooms};
use crate::app::drafts::Hand;

/// The rooms where something went over into the send queue, and whether the worker was asked since:
/// its next answer knows of it then.
#[derive(Default, PartialEq)]
pub(super) struct Over(HashMap<String, bool>);

impl Over {
    pub(super) fn goes(&mut self, room_id: &str) {
        self.0.insert(room_id.to_owned(), false);
    }

    pub(super) fn is_asked(&mut self) {
        self.0.values_mut().for_each(|asked| *asked = true);
    }

    /// What was asked last is answered.
    pub(super) fn is_answered(&mut self) {
        self.0.retain(|_, asked| !*asked);
    }

    pub(super) fn forget(&mut self) {
        self.0.clear();
    }

    pub(super) fn any_in(&self, rooms: &Rooms) -> bool {
        self.0.keys().any(|room| rooms.has(room))
    }

    /// Whether the worker has not been asked about one yet.
    pub(super) fn is_new_in(&self, rooms: &Rooms) -> bool {
        self.0.iter().any(|(room, asked)| !asked && rooms.has(room))
    }
}

impl App {
    /// How many files of `rooms` are on their way: the voice messages recorded here, and the
    /// others. They are with the worker, wait behind a large one, or are large ones themselves,
    /// also one that failed and can be tried again. One that the user has taken back is none.
    pub(super) fn files_on_their_way(&self, rooms: &Rooms) -> (usize, usize) {
        let all = self.attach.on_their_way().chain(self.big_uploads.behind());
        let all = all.filter(|(scope, _)| rooms.has(&scope.0));
        let (mut voice, mut files) = (0, 0);
        for (_, file) in all {
            match self.attach.voice(file) {
                Some(_) => voice += 1,
                None => files += 1,
            }
        }
        let large = self.big_uploads.rooms_of_large();
        (voice, files + large.filter(|room| rooms.has(room)).count())
    }

    /// Whether a text of `rooms`, or a change of a message there, is on its way. (A caption goes
    /// with its files, and is one thing with them.)
    pub(super) fn texts_on_their_way(&self, rooms: &Rooms) -> bool {
        let mut texts = self.drafts.on_their_way();
        texts.any(|(hand, scope)| rooms.has(&scope.0) && !self.has_files_on_their_way(hand))
            || match rooms {
                Rooms::All => self.edits.any(),
                Rooms::These(rooms) => rooms.iter().any(|room| self.edits.in_room(room)),
            }
    }

    /// (Of a large file that was cancelled, the caption is still here until the worker has said so.)
    fn has_files_on_their_way(&self, hand: Hand) -> bool {
        match hand {
            Hand::Text(_) => false,
            Hand::Files(send) => {
                self.attach.has_on_their_way(send) || self.big_uploads.is_behind(send)
            }
            Hand::Big(upload) => self.big_uploads.is_on_its_way(upload),
        }
    }
}

#[cfg(test)]
mod tests;
