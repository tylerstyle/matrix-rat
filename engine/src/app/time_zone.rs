//! The user's time zone becomes another one while the app runs: somebody lands with the phone in the
//! hand, or sets the computer's clock to where they are.
//!
//! The worker writes the times of a room's messages when something changes in that room, so in a quiet
//! one they would stay those of the old zone. The app looks at the zone on every tick, as it does at
//! the day, and writes them again itself, in every room that it has messages of. Nothing is looked at
//! while a frame is drawn. (On the terminal the system's zone is looked up every five minutes at most;
//! in the browser each moment is asked of the browser.)
//!
//! An open window keeps the times that it was opened with.

use super::App;
use crate::time::Zone;

impl App {
    pub(super) fn time_zone_tick(&mut self) {
        let now = Zone::Local.now();
        let zone = Zone::Local.offsets(&now);
        if self.time_zone == zone {
            return;
        }
        self.time_zone = zone;
        let rooms = self.rooms.iter_mut().flat_map(|room| &mut room.messages);
        let under_a_thread = self.threads.open.iter_mut().flat_map(|view| view.put_by());
        for message in rooms.chain(under_a_thread) {
            message.tell_times(&now);
        }
        self.big_uploads.tell_times(&now);
        self.timeline_rev += 1;
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests;
