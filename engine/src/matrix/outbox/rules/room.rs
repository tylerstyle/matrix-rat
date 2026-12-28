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
    /// Since when it waits for the sync, the list or its people. `None` while it does not, or while
    /// something else holds it, too.
    pub(super) waits_since: Option<Instant>,
    /// The owner has switched it on.
    pub(super) on: Option<On>,
}

/// A room that is switched on.
pub(super) struct On {
    /// It went on because it had waited for the longest time there is, and not because it had what
    /// it waited for. So it does not wait for that, until it has it or was off.
    pub(super) waited_long_enough: bool,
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
    /// [`super::Rules::answers`] when it came.
    pub(super) answers: u64,
    /// When the message is tried again. `None`: the pause was lifted.
    pub(super) until: Option<Instant>,
}

impl Room {
    /// A message failed at `now`: how long the room waits depends on how often it did before.
    pub(super) fn fails(&mut self, now: Instant, answers: u64, pauses: &[Duration]) {
        let in_a_row = match &self.failed {
            Some(before) if self.has_just_failed(now) => before.in_a_row + 1,
            Some(_) | None => 1,
        };
        let pause = pauses.get(in_a_row - 1).or(pauses.last());
        self.failed = Some(Failed {
            in_a_row,
            at: now,
            answers,
            until: Some(now + pause.copied().unwrap_or_default()),
        });
    }

    pub(super) fn has_waited_long_enough(&self) -> bool {
        self.on.as_ref().is_some_and(|on| on.waited_long_enough)
    }

    /// Whether the next failure counts as one more in the same row.
    pub(super) fn has_just_failed(&self, now: Instant) -> bool {
        let failed = self.failed.as_ref();
        failed.is_some_and(|failed| now.saturating_duration_since(failed.at) < QUIET)
    }

    /// The room need not wait for its last failure any more. The next one still counts it.
    pub(super) fn pause_is_over(&mut self) {
        if let Some(failed) = &mut self.failed {
            failed.until = None;
        }
    }
}
