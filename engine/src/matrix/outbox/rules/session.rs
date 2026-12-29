//! What is known of the session: the facts that are the same for every room.
//!
//! They stand apart from the rooms because somebody else needs them, too. What goes out past the send
//! queues (a message that is forwarded, the end of a poll) waits for the same things, and has no room
//! among the [`super::Rules`]. The owner gives it a copy of this.

use std::time::Duration;

use super::super::Hold;
use super::LONGEST_FOR_THE_LIST;
use crate::matrix::sync_retry::GRACE;
use crate::time::Instant;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::matrix) struct Session {
    /// How long a room waits for the sync, and for the room list.
    patience: Duration,
    pub(super) over: bool,
    pub(super) paused: bool,
    pub(super) sync: Sync,
    pub(super) list: List,
    /// The number for the devices. It rises whenever some may have been missed: as an outage begins, as
    /// it ends, and after a sleep or a pause. At the beginning, too, as somebody may write before the
    /// sync is back.
    pub(super) outage: u64,
    /// The number for the members. It rises with [`Self::outage`], when news of the members were missed,
    /// and, with the sync up, when the room list gets out of date and when it is up to date again.
    pub(super) list_no: u64,
    /// The highest number of an outage whose question for devices had no answer in time. Nobody
    /// waits for another answer in it.
    pub(super) silent: u64,
}

/// Whether the sync is through to the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Sync {
    Up,
    Down {
        since: Instant,
        /// How long that holds the rooms. A server whose sync fails may still take messages. `None`:
        /// the sync is only silent so far, and that holds nobody.
        until: Option<Instant>,
        /// A sync that was given up may still have an answer under way. Until this moment, or until
        /// the new one has begun, an answer is taken for one of the old.
        old_until: Option<Instant>,
    },
}

/// Whether the room list says what the server knows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum List {
    Fresh,
    Old {
        /// How long that holds the rooms.
        until: Instant,
    },
}

impl Session {
    /// At its start, at `now`. That is an outage like any other: whatever happened while the app was
    /// closed is still to be heard of.
    pub(in crate::matrix::outbox) fn new(now: Instant, patience: Duration) -> Self {
        Self {
            patience,
            over: false,
            paused: false,
            sync: Sync::Down {
                since: now,
                until: Some(now + patience),
                old_until: None,
            },
            list: List::Old {
                until: now + patience,
            },
            outage: 1,
            list_no: 1,
            silent: 0,
        }
    }

    /// Where there is no session to speak of: nothing was missed, and nobody waits for anything.
    pub(in crate::matrix::outbox) fn of_nobody() -> Self {
        Self {
            patience: Duration::ZERO,
            over: false,
            paused: false,
            sync: Sync::Up,
            list: List::Fresh,
            outage: 0,
            list_no: 0,
            silent: 0,
        }
    }

    /// This one takes the place of `before`, whose rules broke down. Its numbers go on above those: who
    /// was asked by one of them remembers it, and does nothing when the same number comes again.
    pub(super) fn counts_on_from(&mut self, before: &Self) {
        self.outage = before.outage + 1;
        self.list_no = before.list_no + 1;
    }

    pub(in crate::matrix::outbox) fn is_over(&self) -> bool {
        self.over
    }

    pub(in crate::matrix) fn is_paused(&self) -> bool {
        self.paused
    }

    /// See [`Self::outage`], the field: whoever was asked for by this number has nothing new to tell
    /// until it rises.
    pub(in crate::matrix) fn outage(&self) -> u64 {
        self.outage
    }

    /// See [`Self::list_no`], the field.
    pub(in crate::matrix) fn list_no(&self) -> u64 {
        self.list_no
    }

    /// What holds every room, for as long as it takes.
    pub(super) fn held_with_all(&self, fenced: bool) -> Option<Hold> {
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

    /// Until when somebody who waits since `since` has to wait at `now`, until it is known again who is
    /// in which room. `None`: not at all.
    pub(in crate::matrix) fn waits_for_the_list(
        &self,
        now: Instant,
        since: Instant,
    ) -> Option<Instant> {
        match self.held_for_the_list(now, Some(since))? {
            Hold::Down { until } | Hold::List { until } => Some(until),
            // (Not among what is waited for here.)
            Hold::Over
            | Hold::Fenced
            | Hold::Paused
            | Hold::Failed { .. }
            | Hold::People { .. } => None,
        }
    }

    /// What holds whoever waits since `since` until it is known again who is in which room (`None`: as
    /// if there were no longest time to wait).
    pub(super) fn held_for_the_list(&self, now: Instant, since: Option<Instant>) -> Option<Hold> {
        let within = |until| within(until, LONGEST_FOR_THE_LIST, since, now);
        if let Sync::Down {
            until: Some(until), ..
        } = self.sync
            && let Some(until) = within(until)
        {
            return Some(Hold::Down { until });
        }
        if let List::Old { until } = self.list
            && let Some(until) = within(until)
        {
            return Some(Hold::List { until });
        }
        None
    }

    /// The question for devices with this number had no answer in time.
    pub(super) fn is_silent(&mut self, number: u64) {
        self.silent = self.silent.max(number);
    }

    /// Whether anybody waits for an answer about devices, in this outage.
    pub(in crate::matrix) fn waits_for_devices(&self) -> bool {
        self.silent < self.outage
    }

    /// Whether nobody tells at the moment who comes into a room.
    pub(in crate::matrix) fn is_blind(&self) -> bool {
        !self.is_up() || matches!(self.list, List::Old { .. })
    }

    pub(super) fn is_up(&self) -> bool {
        matches!(self.sync, Sync::Up)
    }

    /// Whether the sync has been down for as long as it takes until the status bar says so.
    pub(super) fn is_known_to_be_down(&self, now: Instant) -> bool {
        matches!(self.sync, Sync::Down { since, .. } if now >= since + GRACE)
    }

    /// The sync is given up, for a new one that has not begun yet.
    pub(super) fn sync_restarts(&mut self, now: Instant) {
        self.connection_is_gone(now);
        if let Sync::Down { old_until, .. } = &mut self.sync {
            *old_until = Some(now + self.patience);
        }
        self.list_is_old(now);
    }

    pub(super) fn sync_began(&mut self) {
        if let Sync::Down { old_until, .. } = &mut self.sync {
            *old_until = None;
        }
    }

    /// Nothing comes from the sync: an outage begins, if there is none yet.
    pub(super) fn goes_down(&mut self, now: Instant) {
        if matches!(self.sync, Sync::Up) {
            self.people_were_missed();
            self.sync = Sync::Down {
                since: now,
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
    pub(super) fn connection_is_gone(&mut self, now: Instant) {
        self.goes_down(now);
        if let Sync::Down { until, .. } = &mut self.sync {
            until.get_or_insert(now + self.patience);
        }
    }

    /// Nothing was heard for a while: the computer was asleep, or the app was paused. That is an outage
    /// of its own, also if the sync was down before, and it holds the rooms once more.
    pub(super) fn was_away(&mut self, now: Instant) {
        if let Sync::Down { since, until, .. } = &mut self.sync {
            *since = now;
            *until = None;
            self.people_were_missed();
        }
        self.connection_is_gone(now);
    }

    pub(super) fn is_of_the_sync_before(&self, now: Instant) -> bool {
        matches!(self.sync, Sync::Down { old_until: Some(until), .. } if now < until)
    }

    /// A sync answered. The first answer after an outage ends it, whichever way it began: an answer
    /// does not say of which sync it is, and a sync may come back without being started. Says whether
    /// this was one.
    pub(super) fn comes_up(&mut self, now: Instant) -> bool {
        let was_down = matches!(self.sync, Sync::Down { .. });
        if was_down {
            self.sync = Sync::Up;
            self.people_were_missed();
            // The list has its time from here on: with the sync down it could not come.
            if let List::Old { until } = &mut self.list {
                *until = now + self.patience;
            }
        }
        was_down
    }

    /// The room list says what the server knows, or no longer does.
    pub(super) fn list_is(&mut self, fresh: bool, now: Instant) {
        if !fresh {
            self.list_is_old(now);
        } else if !self.is_of_the_sync_before(now) && matches!(self.list, List::Old { .. }) {
            self.list = List::Fresh;
            // Only now does it say who has come: what was seen in the old one is not enough.
            self.list_changed();
        }
    }

    /// The list of rooms got out of date or up to date again, so its members are to be looked at once
    /// more. While the sync is down that is no news: whoever is asked about then is asked about at the
    /// server, once in the outage, and again after it.
    fn list_changed(&mut self) {
        if matches!(self.sync, Sync::Up) {
            self.list_no += 1;
        }
    }

    /// The room list no longer says what the server knows. In an outage this holds the rooms no
    /// longer than the outage does.
    fn list_is_old(&mut self, now: Instant) {
        if matches!(self.list, List::Fresh) {
            self.list_changed();
            self.list = List::Old {
                until: match self.sync {
                    Sync::Up => None,
                    Sync::Down { until, .. } => until,
                }
                .unwrap_or(now + self.patience),
            };
        }
    }
}

/// `until`, if that is still to come at `now`. Whoever waits since `since` waits no longer than
/// `longest`.
pub(super) fn within(
    until: Instant,
    longest: Duration,
    since: Option<Instant>,
    now: Instant,
) -> Option<Instant> {
    let until = since.map_or(until, |since| until.min(since + longest));
    (now < until).then_some(until)
}
