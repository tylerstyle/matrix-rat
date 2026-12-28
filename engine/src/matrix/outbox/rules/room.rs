//! What is known of one room.

use std::time::Duration;

use super::super::Queue;
use crate::time::Instant;

/// A failure this long after the room's last one starts a new row of pauses.
const QUIET: Duration = Duration::from_secs(120);

#[derive(Default)]
pub(super) struct Room {
    pub(super) queue: Queue,
    /// [`super::Rules::news`] when something was last heard of the room.
    pub(super) news: u64,
    /// What lies in the queue is to be looked up.
    pub(super) unsure: bool,
    /// Its people's devices, by the number of the outage.
    pub(super) devices: Need,
    /// Its members, by the number of the list.
    pub(super) members: Need,
    pub(super) failed: Option<Failed>,
}

/// Something that is to be seen to before the room sends, and again whenever its number rises.
#[derive(Default)]
pub(super) struct Need {
    /// The highest number for which it was done. 0: never.
    done: u64,
}

impl Need {
    pub(super) fn is_due(&self, number: u64) -> bool {
        self.done < number
    }

    /// It was done when `number` was the current one. An answer that comes after a newer one takes
    /// nothing back.
    pub(super) fn seen_to(&mut self, number: u64) {
        self.done = self.done.max(number);
    }
}

/// The failures of a room that may pass.
pub(super) struct Failed {
    /// How many there were in a row.
    in_a_row: usize,
    /// When the last one came.
    pub(super) at: Instant,
    /// When the message is tried again. `None`: the pause was lifted.
    pub(super) until: Option<Instant>,
}

impl Room {
    /// A message failed at `now`: how long the room waits depends on how often it did before.
    pub(super) fn fails(&mut self, now: Instant, pauses: &[Duration]) {
        let in_a_row = match &self.failed {
            Some(before) if now.saturating_duration_since(before.at) < QUIET => before.in_a_row + 1,
            Some(_) | None => 1,
        };
        let pause = pauses.get(in_a_row - 1).or(pauses.last());
        self.failed = Some(Failed {
            in_a_row,
            at: now,
            until: Some(now + pause.copied().unwrap_or_default()),
        });
    }

    /// The room need not wait for its last failure any more. The next one still counts it.
    pub(super) fn pause_is_over(&mut self) {
        if let Some(failed) = &mut self.failed {
            failed.until = None;
        }
    }
}
