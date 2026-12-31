//! The facts the owner of the switches knows, and what follows from them.
//!
//! [`Rules::hear`] takes in what happened and decides nothing. [`Rules::hold_of`] says why a room
//! may not send, and changes nothing. At the start, after each thing that was heard, and at the moment
//! that [`Rules::next`] names, the owner asks two things: [`Rules::switches`], which switches to
//! turn, and then [`Rules::questions`], what it is to have looked up. In this order: a room that goes
//! off may have to be asked about again.
//!
//! # Numbers instead of flags
//!
//! An answer from the server can come late, when what was asked for is out of date again. A flag
//! ("the devices were asked for") would then be set by an answer that no longer counts. So what can
//! get out of date has a number that only rises: [`Session::outage`] for the devices,
//! [`Session::list_no`] for the members, [`Rules::news`] for what waits in the rooms. A question
//! carries the number of its moment, its answer brings it back, and a room is seen to when its
//! number has caught up. A late answer then has a smaller number, and changes nothing.

use std::collections::BTreeMap;
use std::time::Duration;

use matrix_sdk::ruma::{OwnedRoomId, RoomId};

use super::reasons::WhyNow;
use super::{Devices, Hold, Input, Question, Queue, Why};
use crate::matrix::late_devices::ANSWER;
use crate::matrix::sync_retry::GRACE;
use crate::time::Instant;
use room::{GivenUp, On, Room};
use session::{List, Session, Sync, within};

mod room;
pub(super) mod session;
#[cfg(test)]
mod tests;

/// The pauses before a room goes on after a failure that may pass, by the failures in a row there.
pub(in crate::matrix) const PAUSES: [Duration; 5] = [
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
    Duration::from_secs(40),
    Duration::from_secs(60),
];

/// How long a room waits for the sync, the list and the people in it, all together. Each of them has
/// a limit of its own that is much shorter. But where the sync comes and goes every few seconds,
/// they begin anew each time, and the message would never go.
const LONGEST: Duration = Duration::from_secs(40);
/// The part of [`LONGEST`] that the sync and the list may use up. The rest is for the people: also
/// a message that has waited this long is to be read by everybody.
const LONGEST_FOR_THE_LIST: Duration = LONGEST.saturating_sub(ANSWER);

/// How often it is looked at whether the rooms that are on still are, in the SDK, too. It switches
/// one off without a word when its store fails, or when it cannot drop a reaction that the server
/// has already. More often would not do: with a store that fails, the same message would be sent
/// again and again.
const LOOK: Duration = Duration::from_secs(60);

/// How long a room waits for its people before the user is told. Most of the time it is over before
/// anybody could read it.
const UNTOLD: Duration = Duration::from_secs(2);

/// What is known of the session and of each room where something waits.
///
/// It has no `Debug` on purpose: it names the rooms, and what has none cannot be logged by mistake.
pub(super) struct Rules {
    /// How long a room waits after a failure, by the failures in a row there.
    pauses: &'static [Duration],

    session: Session,
    /// How many answers of a sync have counted. (A count, and not the time of the last one: a failure
    /// can come at the same moment as an answer, and it matters which was first.)
    answers: u64,
    /// Rises with everything that is heard about what waits in the rooms.
    news: u64,
    look: Look,

    /// Sorted, so that the same events always have the same result.
    rooms: BTreeMap<OwnedRoomId, Room>,
}

/// The question what waits in which room. Only one is under way at a time.
struct Look {
    /// The rooms are to be asked for that are not known here: at the start, and after lost news.
    everywhere: bool,
    asked: Option<LookAsked>,
    /// The last one came to nothing. The next is not asked before this.
    not_before: Option<Instant>,
}

/// A look that is under way, for as long as it takes: a big store may take long, and asked a second
/// time it would not be faster.
struct LookAsked {
    number: u64,
    everywhere: bool,
}

impl Rules {
    /// At the start of a session, at `now`. That is an outage like any other: whatever happened
    /// while the app was closed is still to be heard of.
    pub(super) fn new(now: Instant, patience: Duration, pauses: &'static [Duration]) -> Self {
        Self {
            pauses,
            session: Session::new(now, patience),
            answers: 0,
            news: 0,
            look: Look {
                everywhere: true,
                asked: None,
                not_before: None,
            },
            rooms: BTreeMap::new(),
        }
    }

    /// These take the place of others that broke down. `before` is the last that is known of those.
    pub(super) fn count_on_from(&mut self, before: &Session) {
        self.session.counts_on_from(before);
    }

    /// Takes in that `input` happened at `now`.
    pub(super) fn hear(&mut self, input: Input, now: Instant) {
        if let Input::Devices {
            number,
            rooms,
            answer: Devices::Fenced,
        } = &input
        {
            // Before anything else, as that may be heard long after the time of the question. (While the
            // fence is up nobody asks, so it cannot go round.)
            for room in rooms {
                if let Some(room) = self.rooms.get_mut(room) {
                    room.devices.was_cut_short(*number);
                }
            }
        }
        // (Whether somebody was woken for it or not, what is over before the input comes is over.)
        self.gives_up(now);
        match input {
            Input::Over => self.session.over = true,
            Input::Paused => self.session.paused = true,
            Input::Resumed => {
                if std::mem::take(&mut self.session.paused) {
                    self.was_away(now);
                }
            }

            Input::Restarts => self.session.sync_restarts(now),
            Input::Began => self.session.sync_began(),
            Input::NetworkGone => self.session.connection_is_gone(now),
            // It may be one big answer on a slow line. So nobody is held for it, but the devices
            // are asked for before something is sent.
            Input::NoAnswer => self.session.goes_down(now),
            Input::Slept => self.was_away(now),
            Input::Answered => self.answered(now),
            Input::List(fresh) => self.session.list_is(fresh, now),
            Input::MembersUnsure => self.session.list_no += 1,

            Input::Wrote(room) => {
                let room = self.news_of(room);
                // (Behind a message that was refused nothing goes, however much is written.)
                if room.queue == Queue::Empty {
                    room.queue = Queue::Ready;
                }
            }
            Input::Changed(room) => self.news_of(room).unsure = true,
            Input::NewsLost => {
                self.news += 1;
                self.look.everywhere = true;
                for room in self.rooms.values_mut() {
                    room.news = self.news;
                    room.unsure = true;
                }
            }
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

            Input::Waiting {
                number,
                found,
                still,
            } => self.looked_up(number, found, still, now),
            Input::Devices {
                number,
                rooms,
                answer,
            } => {
                if answer == Devices::Silent {
                    self.session.is_silent(number);
                }
                for room in rooms {
                    let Some(room) = self.rooms.get_mut(&room) else {
                        continue;
                    };
                    match answer {
                        Devices::Known => room.devices.answered(number),
                        Devices::LeftOut | Devices::Silent => room.devices.left_out(number),
                        Devices::NoNetwork => room.devices.has_no_network(number),
                        // (Seen to above.)
                        Devices::Fenced => {}
                    }
                }
            }
            Input::Members { number, rooms } => {
                for room in rooms {
                    if let Some(room) = self.rooms.get_mut(&room) {
                        room.members.answered(number);
                    }
                }
            }
        }
    }

    /// What the owner has to have looked up now, once it has turned the switches. Each question is
    /// handed out once.
    pub(super) fn questions(&mut self, now: Instant, fenced: bool) -> Vec<Question> {
        if self.session.held_with_all(fenced).is_some() {
            return Vec::new();
        }
        let mut questions = Vec::from_iter(self.asks_what_waits(now));
        let (mut devices, mut members) = (Vec::new(), Vec::new());
        let mut rooms = std::mem::take(&mut self.rooms);
        for (id, room) in &mut rooms {
            // Last of all, right before the room goes on: an answer from before the wait for
            // something else would be out of date by then. (Where the room has waited long enough,
            // they are asked for beside what it sends. Otherwise it would never be well again.)
            let has_time = !room.has_waited_long_enough();
            let since = has_time.then(|| room.waits_since.unwrap_or(now));
            let hold = self.held_by_a_failure(room, now);
            let hold = hold.or_else(|| self.held_for_news(room, now, since));
            if room.queue != Queue::Ready || !matches!(hold, Some(Hold::People { .. })) {
                continue;
            }
            if self.session.waits_for_devices() && room.devices.asks(self.session.outage, now) {
                devices.push(id.clone());
            }
            if room.members.asks(self.session.list_no, now) {
                members.push(id.clone());
            }
        }
        self.rooms = rooms;
        if !devices.is_empty() {
            questions.push(Question::Devices {
                number: self.session.outage,
                rooms: devices,
            });
        }
        if !members.is_empty() {
            questions.push(Question::Members {
                number: self.session.list_no,
                rooms: members,
                blind: self.session.is_blind(),
            });
        }
        questions
    }

    fn asks_what_waits(&mut self, now: Instant) -> Option<Question> {
        if self.look.asked.is_some() || self.look.not_before.is_some_and(|at| now < at) {
            return None;
        }
        for room in self.rooms.values_mut() {
            room.unsure |= room.on.as_ref().is_some_and(|on| on.look_at <= now);
        }
        let unsure = || self.rooms.iter().filter(|(_, room)| room.unsure);
        let rooms: Vec<_> = unsure().map(|(id, _)| id.clone()).collect();
        let on = unsure().filter(|(_, room)| room.on.is_some());
        let on = on.map(|(id, _)| id.clone()).collect();
        let everywhere = std::mem::take(&mut self.look.everywhere);
        if rooms.is_empty() && !everywhere {
            return None;
        }
        self.look.asked = Some(LookAsked {
            number: self.news,
            everywhere,
        });
        Some(Question::Waiting {
            number: self.news,
            rooms,
            on,
            everywhere,
        })
    }

    /// What is over by `now`. It comes before anything else, as the message that is heard of next may
    /// be written at this very moment.
    fn gives_up(&mut self, now: Instant) {
        let sync_is_up = self.session.is_up();
        for room in self.rooms.values_mut() {
            // Nobody waits any longer for an answer whose time is up, whether or not it ever comes.
            match room.devices.gives_up(now) {
                Some(GivenUp::Silent(number)) => self.session.is_silent(number),
                Some(GivenUp::NoNetwork) | None => {}
            }
            room.members.gives_up(now);
            // The message that the answers were for was thrown away or refused, or something else
            // holds it now. (While the room waits they stay: one that was left out would be asked for
            // again and again until the members were looked at.)
            if !room.is_on_its_way() {
                room.answers_are_used_up(sync_is_up);
            }
        }
    }

    /// The write fence is up, or was a moment ago. That has to be known before anything else is heard: the
    /// time of a question may have run out while the page was frozen. (Those for the members are asked
    /// anew by a new number, `looks`.)
    pub(super) fn fence_went_up(&mut self) {
        for room in self.rooms.values_mut() {
            room.devices.is_fenced_off();
        }
    }

    /// Which switches the owner has to turn now: the rooms, and whether each goes on. It turns them
    /// at once and in this order, those that go off first.
    ///
    /// Only a room that goes on here is ever switched off here. To ask the SDK for the switch of
    /// any other room would make it begin its work there.
    pub(super) fn switches(&mut self, now: Instant, fenced: bool) -> Vec<(OwnedRoomId, bool)> {
        if fenced {
            self.fence_went_up();
        }
        self.gives_up(now);
        let (mut go_off, mut go_on) = (Vec::new(), Vec::new());
        // (Counts as news: a look from before says nothing about what the SDK does with it.)
        self.news += 1;
        let mut rooms = std::mem::take(&mut self.rooms);
        for (id, room) in &mut rooms {
            let ready = room.queue == Queue::Ready;
            let hold = self.hold_of(room, now, fenced);
            let may = ready && hold.is_none();
            // What would hold it, however long it has waited.
            let lacks_something = self.held_for_news(room, now, None).is_some();
            let mut goes_off = false;
            if may && room.on.is_none() {
                let on = On {
                    number: self.news,
                    look_at: now + LOOK,
                    waited_long_enough: lacks_something,
                };
                room.on = Some(on);
                go_on.push((id.clone(), true));
            } else if !may && room.on.take().is_some() {
                go_off.push((id.clone(), false));
                goes_off = true;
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
            // The messages have gone that the answers were for, also if the next one waits already. Or
            // nothing waits for them from now on, as in `gives_up`.
            if goes_off || !room.is_on_its_way() {
                room.answers_are_used_up(self.session.is_up());
            }
        }
        rooms.retain(|_, room| self.is_kept(room, now));
        self.rooms = rooms;
        go_off.extend(go_on);
        go_off
    }

    /// `room` was not switched on after all: the fence came up, or the app was paused, before the owner
    /// got to it.
    /// (Otherwise it would be switched off next, and that makes the SDK begin its work there.)
    pub(super) fn skipped(&mut self, room: &RoomId) {
        if let Some(room) = self.rooms.get_mut(room) {
            room.on = None;
        }
    }

    /// The facts that are the same for every room.
    pub(super) fn session(&self) -> &Session {
        &self.session
    }

    /// The rooms that wait after a failure.
    pub(super) fn rooms_that_failed(&self) -> Vec<OwnedRoomId> {
        let waits = |room: &Room| {
            let failed = room.failed.as_ref();
            failed.is_some_and(|failed| failed.until.is_some())
        };
        let rooms = self.rooms.iter().filter(|(_, room)| waits(room));
        rooms.map(|(id, _)| id.clone()).collect()
    }

    /// What [`Self::waits_for`] says of all rooms, without those of which there is nothing to say.
    pub(super) fn reasons(&self, now: Instant, fenced: bool) -> BTreeMap<OwnedRoomId, WhyNow> {
        let rooms = self.rooms.iter();
        let reasons = rooms.filter_map(|(id, room)| {
            let why = self.waits_for(id, now, fenced)?;
            let news = if why == Why::Earlier { room.news } else { 0 };
            Some((id.clone(), WhyNow { why, news }))
        });
        reasons.collect()
    }

    /// What to tell the user of a message that waits in `room` at `now`. `None` as well while the
    /// app is paused, the store is fenced or the session is over.
    ///
    /// The order is another than that of the holds. Without a connection it is no use to know that a
    /// message is tried again in ten seconds.
    pub(super) fn waits_for(&self, room: &RoomId, now: Instant, fenced: bool) -> Option<Why> {
        let room = self.rooms.get(room)?;
        if self.session.held_with_all(fenced).is_some() || room.on.is_some() {
            return None;
        }
        match room.queue {
            Queue::Empty => return None,
            Queue::Blocked => return Some(Why::Earlier),
            Queue::Ready => {}
        }
        if self.session.is_known_to_be_down(now) {
            return Some(Why::NoConnection);
        }
        match self.hold_of(room, now, fenced)? {
            Hold::Failed { until } if now < until => Some(Why::Again { at: until }),
            // The pause is over, and no sync has answered since the failure.
            Hold::Failed { .. } => Some(Why::NoConnection),
            Hold::List { .. } | Hold::People { .. } => {
                let waits_long = room.waits_since.is_some_and(|since| now >= since + UNTOLD);
                waits_long.then_some(Why::Checking)
            }
            // (For the moment before it counts: a sync that is only started anew is soon back.)
            Hold::Down { .. } | Hold::Over | Hold::Fenced | Hold::Paused => None,
        }
    }

    /// When time alone changes something: the owner is to look again then. Always after `now`: a
    /// moment that has passed would wake it again and again.
    ///
    /// (Nothing says when the fence goes down. Whoever takes it down has the owner look again.)
    pub(super) fn next(&self, now: Instant, fenced: bool) -> Option<Instant> {
        if self.session.held_with_all(fenced).is_some() {
            return None;
        }
        let on = self.rooms.values().filter_map(|room| room.on.as_ref());
        let on = on.map(|on| Some(on.look_at));
        // Each question, whatever has become of its room: that a server is silent matters to all.
        let asked = self.rooms.values();
        let asked = asked.flat_map(|room| [room.devices.next(), room.members.next()]);
        let waiting = self.rooms.values().filter(|room| {
            room.queue == Queue::Ready && (room.on.is_none() || room.has_waited_long_enough())
        });
        let waiting = waiting.flat_map(|room| self.next_in(room, now));
        let look = [self.look.not_before];
        let times = look.into_iter().chain(on).chain(asked).chain(waiting);
        times.flatten().filter(|at| *at > now).min()
    }

    /// The moments that matter to a room where something waits. Some may have passed.
    fn next_in(&self, room: &Room, now: Instant) -> Vec<Option<Instant>> {
        let (down, told) = match self.session.sync {
            Sync::Up => (None, None),
            Sync::Down { until, since, .. } => (until, Some(since + GRACE)),
        };
        // Nothing else is waited for before the pause is over. (But there is something else to tell.)
        if let Some(Hold::Failed { until }) = self.held_by_a_failure(room, now) {
            return vec![Some(until), told];
        }
        let list = match self.session.list {
            List::Fresh => None,
            List::Old { until } => Some(until),
        };
        let since = room.waits_since;
        vec![
            told,
            down,
            list,
            since.map(|since| since + UNTOLD),
            since.map(|since| since + LONGEST_FOR_THE_LIST),
            since.map(|since| since + LONGEST),
        ]
    }

    /// Why `room` may not send at `now`. `fenced`: whether the store may not be written to. The
    /// caller reads that at this very moment, as it can change without anybody being told.
    #[cfg(test)]
    pub(super) fn holds(&self, room: &RoomId, now: Instant, fenced: bool) -> Option<Hold> {
        let unknown = Room::default();
        self.hold_of(self.rooms.get(room).unwrap_or(&unknown), now, fenced)
    }

    /// The order here is that of [`Hold`].
    fn hold_of(&self, room: &Room, now: Instant, fenced: bool) -> Option<Hold> {
        self.session
            .held_with_all(fenced)
            .or_else(|| self.held_by_a_failure(room, now))
            .or_else(|| {
                if room.has_waited_long_enough() {
                    return None;
                }
                let since = room.waits_since.unwrap_or(now);
                self.held_for_news(room, now, Some(since))
            })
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
        let hold = self.session.held_for_the_list(now, since);
        if hold.is_some() {
            return hold;
        }
        let devices = if self.session.waits_for_devices() {
            room.devices.holds_until(self.session.outage, now)
        } else {
            None
        };
        let until = devices.max(room.members.holds_until(self.session.list_no, now))?;
        within(until, LONGEST, since, now).map(|until| Hold::People { until })
    }

    /// Whether `room` is still to be known. One where nothing waits is forgotten, but not at once: it
    /// would be asked about again with every message, and its failures would count from one again.
    fn is_kept(&self, room: &Room, now: Instant) -> bool {
        room.on.is_some()
            || room.queue != Queue::Empty
            || room.unsure
            || room.has_just_failed(now)
            || !room.devices.is_due(self.session.outage)
            || !room.members.is_due(self.session.list_no)
            || room.devices.is_asked()
            || room.members.is_asked()
            // The look that is under way may name it, and would bring it back.
            || self.look.asked.as_ref().is_some_and(|asked| asked.number < room.news)
    }

    /// The computer was asleep, or the app was paused.
    fn was_away(&mut self, now: Instant) {
        self.session.was_away(now);
        // Whoever has waited long enough did so for what was missing before.
        for on in self.rooms.values_mut().filter_map(|room| room.on.as_mut()) {
            on.waited_long_enough = false;
        }
    }

    fn answered(&mut self, now: Instant) {
        if self.session.is_of_the_sync_before(now) {
            return;
        }
        if self.session.comes_up(now) {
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
    /// nothing. Those in `still` are on here and off in the SDK.
    fn looked_up(
        &mut self,
        number: u64,
        found: Option<BTreeMap<OwnedRoomId, Queue>>,
        still: Vec<OwnedRoomId>,
        now: Instant,
    ) {
        let is_this = |asked: &mut LookAsked| asked.number == number;
        let Some(asked) = self.look.asked.take_if(is_this) else {
            return;
        };
        let Some(mut found) = found else {
            self.look.everywhere |= asked.everywhere;
            self.look.not_before = Some(now + LOOK);
            return;
        };
        // Nobody knows why, as the news were lost: these wait as after many failures.
        let longest = &self.pauses[self.pauses.len().saturating_sub(1)..];
        for id in still {
            // (Where nothing can go there is nothing to wait for, and the next message would.)
            if let Some(room) = self.rooms.get_mut(&id)
                && room.on.as_ref().is_some_and(|on| on.number <= number)
                && found.get(&id) == Some(&Queue::Ready)
            {
                room.fails(now, self.answers, longest);
            }
        }
        for (id, room) in &mut self.rooms {
            let queue = found.remove(id).unwrap_or_default();
            // (What nobody asked for is not taken from here: see `Input::Refused` above.)
            if room.unsure && room.news <= number {
                room.unsure = false;
                room.queue = queue;
                if let Some(on) = &mut room.on {
                    on.look_at = now + LOOK;
                }
            }
        }
        // (Only a look that asks for every room may name others.)
        let others = found.into_iter().filter(|_| asked.everywhere);
        for (id, queue) in others.filter(|(_, queue)| *queue != Queue::Empty) {
            self.rooms.insert(
                id,
                Room {
                    queue,
                    news: number,
                    // News were lost since this look was asked for. They may have been of this room.
                    unsure: self.look.everywhere,
                    ..Room::default()
                },
            );
        }
    }
}
