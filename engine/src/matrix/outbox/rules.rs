//! The facts the owner of the switches knows, and what follows from them.
//!
//! [`Rules::hear`] takes in what happened and decides nothing. [`Rules::holds`] says why a room may
//! not send, and changes nothing.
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
use room::Room;

mod room;
#[cfg(test)]
mod tests;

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
    /// When a sync last answered.
    answered_at: Option<Instant>,
    /// Rises whenever new devices may have been missed: as an outage begins, as it ends, and at a
    /// pause. It rises at the beginning, too, as somebody may write before the sync is back.
    outage: u64,
    /// Rises when the room list gets out of date, and when news of the members were missed.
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
        /// How long that holds the rooms. A server whose sync fails may still take messages.
        until: Instant,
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
                until: now + patience,
                old_until: None,
            },
            list: List::Old {
                until: now + patience,
            },
            answered_at: None,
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
                    self.outage += 1;
                }
            }
            Input::Resumed => self.paused = false,

            Input::Restarts => {
                self.goes_down(now, self.patience);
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
            Input::NetworkGone => self.goes_down(now, self.patience),
            // It may be one big answer on a slow line. So nobody is held for it, but the devices
            // are asked for before something is sent.
            Input::NoAnswer => self.goes_down(now, Duration::ZERO),
            Input::Slept => {
                if matches!(self.sync, Sync::Down { .. }) {
                    self.outage += 1;
                }
                self.goes_down(now, self.patience);
            }
            Input::Answered => self.answered(now),
            Input::List(true) => {
                if !self.is_of_the_sync_before(now) {
                    self.list = List::Fresh;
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
                let pauses = self.pauses;
                let room = self.news_of(room);
                room.unsure = true;
                room.fails(now, pauses);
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
            .or_else(|| self.held_for_news(room, now))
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

    /// A pause after a failure ends with the first answer of a sync after both: a server that
    /// answers no sync takes no message either.
    fn held_by_a_failure(&self, room: &Room, now: Instant) -> Option<Hold> {
        let failed = room.failed.as_ref()?;
        let until = failed.until?;
        let answered = self.answered_at.is_some_and(|at| at >= failed.at);
        (now < until || !answered).then_some(Hold::Failed { until })
    }

    /// What is waited for so that everybody can read the message. Each has its limit.
    fn held_for_news(&self, room: &Room, now: Instant) -> Option<Hold> {
        if let Sync::Down { until, .. } = self.sync
            && now < until
        {
            return Some(Hold::Down { until });
        }
        if let List::Old { until } = self.list
            && now < until
        {
            return Some(Hold::List { until });
        }
        let devices = room.devices.is_due(self.outage) && self.silent < self.outage;
        (devices || room.members.is_due(self.list_no)).then(|| Hold::People {
            until: now + ANSWER,
        })
    }

    /// The connection to the sync is lost, or not there yet. That holds the rooms for `patience`
    /// from the beginning of the outage. While it goes on, further failures come every few seconds,
    /// and none of them makes the rooms wait anew.
    fn goes_down(&mut self, now: Instant, patience: Duration) {
        if matches!(self.sync, Sync::Up) {
            self.outage += 1;
            self.sync = Sync::Down {
                until: now + patience,
                old_until: None,
            };
        }
    }

    /// The room list no longer says what the server knows. In an outage this holds the rooms no
    /// longer than the outage does.
    fn list_is_old(&mut self, now: Instant) {
        if matches!(self.list, List::Fresh) {
            self.list_no += 1;
            self.list = List::Old {
                until: match self.sync {
                    Sync::Up => now + self.patience,
                    Sync::Down { until, .. } => until,
                },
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
            self.outage += 1;
            // The list has its time from here on: with the sync down it could not come.
            if let List::Old { until } = &mut self.list {
                *until = now + self.patience;
            }
            // What failed since the answer before the outage failed for the outage, also if that
            // was some seconds before the sync noticed. Its pause has nothing more to wait for.
            let before = self.answered_at;
            for room in self.rooms.values_mut() {
                let failed_at = room.failed.as_ref().map(|failed| failed.at);
                if failed_at.is_some_and(|at| before.is_none_or(|before| at > before)) {
                    room.pause_is_over();
                }
            }
        }
        self.answered_at = Some(now);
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
        for (id, queue) in found {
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
