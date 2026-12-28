//! The facts the owner of the switches knows, and what follows from them.
//!
//! [`Rules::hear`] takes in what happened and decides nothing. [`Rules::holds`] says why a room may
//! not send, and changes nothing. After each thing that was heard, and at the moment that
//! [`Rules::next`] names, the owner asks [`Rules::switches`] which switches to turn.
//!
//! # Numbers instead of flags
//!
//! An answer from the server can come late, when what was asked for is out of date again. A flag
//! ("the devices were asked for") would then be set by an answer that no longer counts. So what can
//! get out of date has a number that only rises: [`Rules::outage`] for the devices,
//! [`Rules::list_no`] for the members, [`Rules::news`] for what waits in the rooms. A question
//! carries the number of its moment, its answer brings it back, and a room is seen to when its
//! number has caught up. A late answer then has a smaller number, and changes nothing.

use std::collections::BTreeMap;
use std::time::Duration;

use matrix_sdk::ruma::{OwnedRoomId, RoomId};

use super::{Devices, Hold, Input, Queue};
use crate::matrix::late_devices::ANSWER;
use crate::time::Instant;
use room::{Need, On, Room};

mod room;
#[cfg(test)]
mod tests;

/// How long a room waits for the sync, the list and the people in it, all together. Each of them has
/// a limit of its own that is much shorter. But where the sync comes and goes every few seconds,
/// they begin anew each time, and the message would never go.
const LONGEST: Duration = Duration::from_secs(40);
/// The part of [`LONGEST`] that the sync and the list may use up. The rest is for the people: also
/// a message that has waited this long is to be read by everybody.
const LONGEST_FOR_THE_LIST: Duration = LONGEST.saturating_sub(ANSWER);

/// What is known of the session and of each room where something waits.
pub(super) struct Rules {
    /// How long a room waits for the sync, and for the room list.
    patience: Duration,
    /// How long a room waits after a failure, by the failures in a row there.
    pauses: &'static [Duration],

    over: bool,
    paused: bool,
    sync: Sync,
    list: List,
    /// How many answers of a sync have counted. (A count, and not the time of the last one: a failure
    /// can come at the same moment as an answer, and it matters which was first.)
    answers: u64,
    /// The number for the devices. It rises whenever some may have been missed: as an outage begins, as
    /// it ends, after a sleep, and at a pause. At the beginning, too, as somebody may write before the
    /// sync is back.
    outage: u64,
    /// The number for the members. It rises with [`Self::outage`], and also when the room list gets out
    /// of date, when it is up to date again, and when news of the members were missed.
    list_no: u64,
    /// The highest number of an outage whose question for devices had no answer in time. Nobody
    /// waits for another answer in it.
    silent: u64,
    /// Rises with everything that is heard about what waits in the rooms.
    news: u64,

    /// Sorted, so that the same events always have the same result.
    rooms: BTreeMap<OwnedRoomId, Room>,
}

/// Whether the sync is through to the server.
enum Sync {
    Up,
    Down {
        /// How long that holds the rooms. A server whose sync fails may still take messages. `None`:
        /// the sync is only silent so far, and that holds nobody.
        until: Option<Instant>,
        /// A sync that was given up may still have an answer under way. Until this moment, or until
        /// the new one has begun, an answer is taken for one of the old.
        old_until: Option<Instant>,
    },
}

/// Whether the room list says what the server knows.
enum List {
    Fresh,
    Old {
        /// How long that holds the rooms.
        until: Instant,
    },
}

impl Rules {
    /// At the start of a session, at `now`. That is an outage like any other: whatever happened
    /// while the app was closed is still to be heard of.
    pub(super) fn new(now: Instant, patience: Duration, pauses: &'static [Duration]) -> Self {
        Self {
            patience,
            pauses,
            over: false,
            paused: false,
            sync: Sync::Down {
                until: Some(now + patience),
                old_until: None,
            },
            list: List::Old {
                until: now + patience,
            },
            answers: 0,
            outage: 1,
            list_no: 1,
            silent: 0,
            news: 0,
            rooms: BTreeMap::new(),
        }
    }

    /// Takes in that `input` happened at `now`.
    pub(super) fn hear(&mut self, input: Input, now: Instant) {
        match input {
            Input::Over => self.over = true,
            Input::Paused => {
                // Nobody tells of new devices in a pause, whether the sync was up before or not.
                if !std::mem::replace(&mut self.paused, true) {
                    self.people_were_missed();
                }
            }
            Input::Resumed => self.paused = false,

            Input::Restarts => {
                self.connection_is_gone(now);
                if let Sync::Down { old_until, .. } = &mut self.sync {
                    *old_until = Some(now + self.patience);
                }
                self.list_is_old(now);
            }
            Input::Began => {
                if let Sync::Down { old_until, .. } = &mut self.sync {
                    *old_until = None;
                }
            }
            Input::NetworkGone => self.connection_is_gone(now),
            // It may be one big answer on a slow line. So nobody is held for it, but the devices
            // are asked for before something is sent.
            Input::NoAnswer => self.goes_down(),
            Input::Slept => {
                // A new outage, also if the sync was down before: it holds the rooms once more.
                if let Sync::Down { until, .. } = &mut self.sync {
                    *until = None;
                    self.people_were_missed();
                }
                self.connection_is_gone(now);
                // Whoever has waited long enough did so for what was missing before.
                for on in self.rooms.values_mut().filter_map(|room| room.on.as_mut()) {
                    on.waited_long_enough = false;
                }
            }
            Input::Answered => self.answered(now),
            Input::List(true) => {
                if !self.is_of_the_sync_before(now) && matches!(self.list, List::Old { .. }) {
                    self.list = List::Fresh;
                    // Only now does it say who has come: what was seen in the old one is not enough.
                    self.list_no += 1;
                }
            }
            Input::List(false) => self.list_is_old(now),
            Input::MembersUnsure => self.list_no += 1,

            Input::Wrote(room) => {
                let room = self.news_of(room);
                // (Behind a message that was refused nothing goes, however much is written.)
                if room.queue == Queue::Empty {
                    room.queue = Queue::Ready;
                }
            }
            Input::Changed(room) => self.news_of(room).unsure = true,
            Input::Failed(room) => {
                let (pauses, answers) = (self.pauses, self.answers);
                let room = self.news_of(room);
                room.unsure = true;
                room.fails(now, answers, pauses);
            }
            Input::Refused(room) => {
                let room = self.news_of(room);
                room.queue = Queue::Blocked;
                // Not looked up: where the store could not note that the message was refused, it
                // would say that it can go, and it would be sent and refused again and again.
                room.unsure = false;
            }
            Input::TryAgain(room) => {
                let room = self.news_of(room);
                room.unsure = true;
                room.pause_is_over();
            }
            Input::Left(room) => {
                // (No entry is made for it: a server can name any number of rooms here.)
                if self.rooms.contains_key(&room) {
                    let room = self.news_of(room);
                    *room = Room {
                        news: room.news,
                        on: room.on.take(),
                        ..Room::default()
                    };
                }
            }

            Input::Waiting { number, found } => self.looked_up(number, found),
            Input::Devices {
                number,
                rooms,
                answer,
            } => match answer {
                Devices::Known => {
                    for room in rooms {
                        if let Some(room) = self.rooms.get_mut(&room) {
                            room.devices.seen_to(number);
                        }
                    }
                }
                Devices::Silent => self.silent = self.silent.max(number),
            },
            Input::Members { number, rooms } => {
                for room in rooms {
                    if let Some(room) = self.rooms.get_mut(&room) {
                        room.members.seen_to(number);
                    }
                }
            }
        }
    }

    /// Which switches the owner has to turn now: the rooms, and whether each goes on. It turns them
    /// at once and in this order, those that go off first.
    ///
    /// Only a room that goes on here is ever switched off here. To ask the SDK for the switch of
    /// any other room would make it begin its work there.
    pub(super) fn switches(&mut self, now: Instant, fenced: bool) -> Vec<(OwnedRoomId, bool)> {
        let (mut go_off, mut go_on) = (Vec::new(), Vec::new());
        let mut rooms = std::mem::take(&mut self.rooms);
        for (id, room) in &mut rooms {
            let ready = room.queue == Queue::Ready;
            let hold = self.hold_of(room, now, fenced);
            let may = ready && hold.is_none();
            // What would hold it, however long it has waited.
            let lacks_something = self.held_for_news(room, now, None).is_some();
            if may && room.on.is_none() {
                let on = On {
                    waited_long_enough: lacks_something,
                };
                room.on = Some(on);
                go_on.push((id.clone(), true));
            } else if !may && room.on.take().is_some() {
                go_off.push((id.clone(), false));
                // With the sync down nobody tells of new devices. What was asked counted for the
                // messages that have gone.
                if matches!(self.sync, Sync::Down { .. }) {
                    room.devices = Need::default();
                }
            }
            if let Some(on) = &mut room.on {
                // Once all is well again, the next outage is waited for like any other.
                on.waited_long_enough &= lacks_something;
            }
            // The wait is over with every other reason, too: after a pause of the app the room has
            // all of its time again.
            let waits = match hold {
                Some(Hold::Down { .. } | Hold::List { .. } | Hold::People { .. }) => ready,
                Some(Hold::Over | Hold::Fenced | Hold::Paused | Hold::Failed { .. }) | None => {
                    false
                }
            };
            room.waits_since = waits.then(|| room.waits_since.unwrap_or(now));
        }
        rooms.retain(|_, room| self.is_kept(room, now));
        self.rooms = rooms;
        go_off.extend(go_on);
        go_off
    }

    /// `room` was not switched on after all: the fence came up before the owner got to it.
    /// (Otherwise it would be switched off next, and that makes the SDK begin its work there.)
    pub(super) fn skipped(&mut self, room: &RoomId) {
        if let Some(room) = self.rooms.get_mut(room) {
            room.on = None;
        }
    }

    /// When time alone changes something: the owner is to look again then. Always after `now`: a
    /// moment that has passed would wake it again and again.
    ///
    /// (Nothing says when the fence goes down. Whoever takes it down has the owner look again.)
    pub(super) fn next(&self, now: Instant, fenced: bool) -> Option<Instant> {
        if self.held_with_all(fenced).is_some() {
            return None;
        }
        let waiting = self.rooms.values().filter(|room| {
            room.queue == Queue::Ready && (room.on.is_none() || room.has_waited_long_enough())
        });
        let times = waiting.flat_map(|room| self.next_in(room, now));
        times.flatten().filter(|at| *at > now).min()
    }

    /// The moments that matter to a room where something waits. Some may have passed.
    fn next_in(&self, room: &Room, now: Instant) -> Vec<Option<Instant>> {
        // Nothing else is waited for before the pause is over.
        if let Some(Hold::Failed { until }) = self.held_by_a_failure(room, now) {
            return vec![Some(until)];
        }
        let down = match self.sync {
            Sync::Up => None,
            Sync::Down { until, .. } => until,
        };
        let list = match self.list {
            List::Fresh => None,
            List::Old { until } => Some(until),
        };
        let since = room.waits_since;
        vec![
            down,
            list,
            since.map(|since| since + LONGEST_FOR_THE_LIST),
            since.map(|since| since + LONGEST),
        ]
    }

    /// Why `room` may not send at `now`. `fenced`: whether the store may not be written to. The
    /// caller reads that at this very moment, as it can change without anybody being told.
    pub(super) fn holds(&self, room: &RoomId, now: Instant, fenced: bool) -> Option<Hold> {
        let unknown = Room::default();
        self.hold_of(self.rooms.get(room).unwrap_or(&unknown), now, fenced)
    }

    /// The order here is that of [`Hold`].
    fn hold_of(&self, room: &Room, now: Instant, fenced: bool) -> Option<Hold> {
        self.held_with_all(fenced)
            .or_else(|| self.held_by_a_failure(room, now))
            .or_else(|| {
                if room.has_waited_long_enough() {
                    return None;
                }
                let since = room.waits_since.unwrap_or(now);
                self.held_for_news(room, now, Some(since))
            })
    }

    /// What holds every room, for as long as it takes.
    fn held_with_all(&self, fenced: bool) -> Option<Hold> {
        if self.over {
            Some(Hold::Over)
        } else if fenced {
            Some(Hold::Fenced)
        } else if self.paused {
            Some(Hold::Paused)
        } else {
            None
        }
    }

    /// A pause after a failure ends when its time is over and a sync has answered since the failure: a
    /// server that answers no sync takes no message either.
    fn held_by_a_failure(&self, room: &Room, now: Instant) -> Option<Hold> {
        let failed = room.failed.as_ref()?;
        let until = failed.until?;
        let answered = self.answers > failed.answers;
        (now < until || !answered).then_some(Hold::Failed { until })
    }

    /// What is waited for so that everybody can read the message. Each has its limit, and all of them
    /// together have [`LONGEST`], counted from `since` (`None`: as if they had not).
    fn held_for_news(&self, room: &Room, now: Instant, since: Option<Instant>) -> Option<Hold> {
        let within = |until: Instant, longest: Duration| {
            let until = since.map_or(until, |since| until.min(since + longest));
            (now < until).then_some(until)
        };
        if let Sync::Down {
            until: Some(until), ..
        } = self.sync
            && let Some(until) = within(until, LONGEST_FOR_THE_LIST)
        {
            return Some(Hold::Down { until });
        }
        if let List::Old { until } = self.list
            && let Some(until) = within(until, LONGEST_FOR_THE_LIST)
        {
            return Some(Hold::List { until });
        }
        let devices = room.devices.is_due(self.outage) && self.silent < self.outage;
        if devices || room.members.is_due(self.list_no) {
            return within(now + ANSWER, LONGEST).map(|until| Hold::People { until });
        }
        None
    }

    /// Whether `room` is still to be known. One where nothing waits is forgotten, but not at once: it
    /// would be asked about again with every message, and its failures would count from one again.
    fn is_kept(&self, room: &Room, now: Instant) -> bool {
        room.on.is_some()
            || room.queue != Queue::Empty
            || room.unsure
            || room.has_just_failed(now)
            || !room.devices.is_due(self.outage)
            || !room.members.is_due(self.list_no)
    }

    /// Nothing comes from the sync: an outage begins, if there is none yet.
    fn goes_down(&mut self) {
        if matches!(self.sync, Sync::Up) {
            self.people_were_missed();
            self.sync = Sync::Down {
                until: None,
                old_until: None,
            };
        }
    }

    /// For a while nobody told of new devices and new members, or nobody does from now on. What was
    /// looked up about them before is out of date.
    fn people_were_missed(&mut self) {
        self.outage += 1;
        self.list_no += 1;
    }

    /// The connection is really gone, whether or not the sync was silent before. That holds the
    /// rooms, once in an outage: while it goes on, further failures come every few seconds, and none
    /// of them makes the rooms wait anew.
    fn connection_is_gone(&mut self, now: Instant) {
        self.goes_down();
        if let Sync::Down { until, .. } = &mut self.sync {
            until.get_or_insert(now + self.patience);
        }
    }

    /// The room list no longer says what the server knows. In an outage this holds the rooms no
    /// longer than the outage does.
    fn list_is_old(&mut self, now: Instant) {
        if matches!(self.list, List::Fresh) {
            self.list_no += 1;
            self.list = List::Old {
                until: match self.sync {
                    Sync::Up => None,
                    Sync::Down { until, .. } => until,
                }
                .unwrap_or(now + self.patience),
            };
        }
    }

    fn is_of_the_sync_before(&self, now: Instant) -> bool {
        matches!(self.sync, Sync::Down { old_until: Some(until), .. } if now < until)
    }

    /// A sync answered. The first answer after an outage ends it, whichever way it began: an answer
    /// does not say of which sync it is, and a sync may come back without being started.
    fn answered(&mut self, now: Instant) {
        if self.is_of_the_sync_before(now) {
            return;
        }
        if matches!(self.sync, Sync::Down { .. }) {
            self.sync = Sync::Up;
            self.people_were_missed();
            // The list has its time from here on: with the sync down it could not come.
            if let List::Old { until } = &mut self.list {
                *until = now + self.patience;
            }
            // What failed since the answer before the outage failed for the outage, also if that
            // was some seconds before the sync noticed. Its pause has nothing more to wait for.
            for room in self.rooms.values_mut() {
                let failed = room.failed.as_ref();
                if failed.is_some_and(|failed| failed.answers == self.answers) {
                    room.pause_is_over();
                }
            }
        }
        self.answers += 1;
    }

    /// The room `room`, of which there are news: what was looked up before them no longer counts.
    fn news_of(&mut self, room: OwnedRoomId) -> &mut Room {
        self.news += 1;
        let room = self.rooms.entry(room).or_default();
        room.news = self.news;
        room
    }

    /// The queues held `found` when `number` was the last news. A room that is not among them held
    /// nothing.
    fn looked_up(&mut self, number: u64, mut found: BTreeMap<OwnedRoomId, Queue>) {
        for (id, room) in &mut self.rooms {
            let queue = found.remove(id).unwrap_or_default();
            // (What nobody asked for is not taken from here: see `Input::Refused` above.)
            if room.unsure && room.news <= number {
                room.unsure = false;
                room.queue = queue;
            }
        }
        for (id, queue) in found
            .into_iter()
            .filter(|(_, queue)| *queue != Queue::Empty)
        {
            self.rooms.insert(
                id,
                Room {
                    queue,
                    news: number,
                    ..Room::default()
                },
            );
        }
    }
}
