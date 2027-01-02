//! The times of the messages while the app runs: the user's time zone becomes another one (somebody
//! lands with the phone in the hand, or sets the computer's clock to where they are), or a new day
//! begins.
//!
//! The worker writes the times of a room's messages when something changes in that room, so in a quiet
//! one they would stay those of the old zone, and what was read at 23:55 yesterday would say "23:55".
//! The app looks at the zone on every tick, as it does at the day, and writes them again itself, in
//! every room that it has messages of. Nothing is looked at while a frame is drawn. (On the terminal the
//! system's zone is looked up every five minutes at most; in the browser each moment is asked of the
//! browser.)
//!
//! Messages can be on their way from the worker just then, with the times of before. They say what
//! those were written for ([`Message::seen_on`]), and get new ones as they are taken in.
//!
//! An open window keeps the times that it was opened with.

use jiff::ZonedDateTime;

use super::App;
use crate::model::Message;
use crate::time::Zone;

impl App {
    pub(super) fn time_zone_tick(&mut self) {
        let now = Zone::Local.now();
        let zone = Zone::Local.offsets(&now);
        if self.time_zone == zone {
            return;
        }
        self.time_zone = zone;
        self.tell_again(&now, Message::tell_times);
        self.big_uploads.tell_times(&now);
        self.dirty = true;
    }

    /// A new day began: of a message's words only those on when it was read have the day in them. (The
    /// date beside a message and the day lines are made as they are drawn: `dates.rs`.)
    pub(super) fn tell_read_times(&mut self) {
        self.tell_again(&Zone::Local.now(), Message::tell_read_times);
    }

    /// `messages` just came from the worker: their times are those of the app's day and time zone from
    /// here on, whatever they were written for.
    pub(super) fn times_as_here(&self, messages: &mut [Message]) {
        let here = (self.today, self.time_zone);
        let other = |message: &&mut Message| message.seen_on.is_some_and(|seen_on| seen_on != here);
        let now = Zone::Local.now();
        for message in messages.iter_mut().filter(other) {
            message.tell_times(&now);
        }
    }

    fn tell_again(&mut self, now: &ZonedDateTime, tell: fn(&mut Message, &ZonedDateTime)) {
        let rooms = self.rooms.iter_mut().flat_map(|room| &mut room.messages);
        let under_a_thread = self.threads.open.iter_mut().flat_map(|view| view.put_by());
        for message in rooms.chain(under_a_thread) {
            tell(message, now);
        }
        self.timeline_rev += 1;
    }
}

#[cfg(test)]
mod tests;
