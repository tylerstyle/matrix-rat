//! What is known of one room.

use std::time::Duration;

use super::super::Queue;
use crate::matrix::late_devices::ANSWER;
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
    /// [`super::Rules::news`] when it was.
    pub(super) number: u64,
    /// When it is looked at whether it still is, and whether something waits there.
    pub(super) look_at: Instant,
    /// It went on because it had waited for the longest time there is, and not because it had what
    /// it waited for. So it does not wait for that, until it has it or was off.
    pub(super) waited_long_enough: bool,
}

/// Something that is to be asked for before the room sends, and again whenever its number rises.
#[derive(Default)]
pub(super) struct Need {
    /// The highest number for which it was seen to. 0: never.
    done: u64,
    /// The room goes on without an answer this time. The next message has it asked for again.
    this_time_only: bool,
    /// The question that is under way.
    asked: Option<Asked>,
}

/// A question that is under way.
struct Asked {
    number: u64,
    /// The room waits no longer for the answer. `None`: see [`Need::is_fenced_off`].
    until: Option<Instant>,
    no_network: bool,
}

/// How a question ended whose time was up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GivenUp {
    /// Nobody answered it, when this was its number.
    Silent(u64),
    /// It did not get out.
    NoNetwork,
}

impl Need {
    pub(super) fn is_due(&self, number: u64) -> bool {
        self.done < number
    }

    /// Until when the room waits for `number`.
    pub(super) fn holds_until(&self, number: u64, now: Instant) -> Option<Instant> {
        if !self.is_due(number) {
            return None;
        }
        let asked = self.asked.as_ref().filter(|asked| asked.number == number);
        // (Without a limit it is about to be asked for, now, once nothing else holds the room, or
        // once whoever has asked before has given up.)
        let until = asked.and_then(|asked| asked.until);
        let until = until.unwrap_or(now + ANSWER);
        (now < until).then_some(until)
    }

    /// Whether to ask for `number` now. The limit runs from here on, and not from the end of the
    /// outage: a room may have had other reasons to wait since then.
    pub(super) fn asks(&mut self, number: u64, now: Instant) -> bool {
        let is_asked = self
            .asked
            .as_ref()
            .is_some_and(|asked| asked.number == number);
        let asks = self.is_due(number) && !is_asked;
        if asks {
            self.asked = Some(Asked {
                number,
                until: Some(now + ANSWER),
                no_network: false,
            });
        }
        asks
    }

    pub(super) fn is_asked(&self) -> bool {
        self.asked.is_some()
    }

    /// The question `number` was answered. One that is no longer waited for changes nothing.
    pub(super) fn answered(&mut self, number: u64) {
        self.ends(number, false);
    }

    /// The question `number` is not answered for this room, and the room need not wait for that.
    pub(super) fn left_out(&mut self, number: u64) {
        self.ends(number, true);
    }

    fn ends(&mut self, number: u64, this_time_only: bool) {
        if self.asked.take_if(|asked| asked.number == number).is_some() {
            self.done = number;
            self.this_time_only = this_time_only;
        }
    }

    /// The question `number` was given up, and has said nothing: it is as if it had not been asked.
    pub(super) fn was_cut_short(&mut self, number: u64) {
        self.asked.take_if(|asked| asked.number == number);
    }

    /// The write fence is up, so whoever has asked gives up and says so. That may be heard long after the
    /// time of the question, as a page that is frozen does nothing meanwhile. So from now on its time
    /// is never up: that nobody has answered would be no fault of the server.
    pub(super) fn is_fenced_off(&mut self) {
        // (It has said so already if it did not get out.)
        self.asked.take_if(|asked| asked.no_network);
        if let Some(asked) = &mut self.asked {
            asked.until = None;
        }
    }

    /// The question `number` did not get out. It is not asked again before its time is up or the
    /// number rises: without a network it would fail again at once, and again.
    pub(super) fn has_no_network(&mut self, number: u64) {
        let asked = self.asked.as_mut();
        let Some(asked) = asked.filter(|asked| asked.number == number) else {
            return;
        };
        asked.no_network = true;
        // (Behind the fence it has no time that could be up.)
        if asked.until.is_none() {
            self.asked = None;
        }
    }

    /// Lets the room go on without an answer if its time is up at `now`.
    pub(super) fn gives_up(&mut self, now: Instant) -> Option<GivenUp> {
        let is_over = |asked: &mut Asked| asked.until.is_some_and(|until| until <= now);
        let asked = self.asked.take_if(is_over)?;
        self.done = asked.number;
        self.this_time_only = true;
        Some(if asked.no_network {
            GivenUp::NoNetwork
        } else {
            GivenUp::Silent(asked.number)
        })
    }

    /// When its question is given up.
    pub(super) fn next(&self) -> Option<Instant> {
        self.asked.as_ref().and_then(|asked| asked.until)
    }

    /// What was asked no longer counts, unless `it_lasts` and there was an answer.
    fn is_used_up(&mut self, it_lasts: bool) {
        if self.this_time_only || !it_lasts {
            self.done = 0;
            self.this_time_only = false;
        }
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

    /// Whether it is on, or something in it waits for nothing but the sync, the list and its people.
    pub(super) fn is_on_its_way(&self) -> bool {
        self.on.is_some() || self.waits_since.is_some()
    }

    /// The next message is another one, and may be written much later: only what somebody would have
    /// told of a change still counts for it.
    pub(super) fn answers_are_used_up(&mut self, sync_is_up: bool) {
        // Without the sync nobody tells of new devices.
        self.devices.is_used_up(sync_is_up);
        // Nor of new members. But once for each number has to do, as each look at the server costs
        // everybody new keys.
        self.members.is_used_up(true);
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
