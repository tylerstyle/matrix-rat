//! The same rules once more, slow and simple.
//!
//! The model keeps everything that has happened, and works out each answer from the beginning. It
//! has no numbers that rise: a question counts if it was handed out after the last moment that made
//! it necessary. So where it agrees with [`Rules`], two ways of thinking agree.

use super::*;

/// One thing that happened, in the order of the history.
pub(super) enum Event {
    Begun,
    Heard(Input),
    Asked(Question),
    SwitchedOn {
        room: OwnedRoomId,
        /// Because it had waited for the longest time.
        waited_long_enough: bool,
    },
    SwitchedOff(OwnedRoomId),
    /// From here on the room is on, or something in it waits for the sync, the list or its people.
    Begins(OwnedRoomId),
    /// From here on it is off, and nothing waits in it, or something waits for another reason.
    Rests(OwnedRoomId),
    /// The room, which is on, has got all that it had waited for.
    HasAll(OwnedRoomId),
    /// The rules no longer know the room.
    Forgotten(OwnedRoomId),
    /// The owner has seen that the write fence is up.
    Fenced,
    /// The owner has looked at the clock, as the time of a question was up.
    Looked,
}

impl Event {
    /// Whether nothing that was known of `room` counts after this.
    fn is_end_of(&self, room: &RoomId) -> bool {
        match self {
            Event::Heard(Input::Left(id)) | Event::Forgotten(id) => id == room,
            _ => false,
        }
    }

    fn is_look_everywhere(&self) -> bool {
        matches!(self, Event::Asked(Question::Waiting { everywhere, .. }) if *everywhere)
    }
}

pub(super) struct Model {
    history: Vec<(Instant, Event)>,
    /// Since when each room waits for the sync, the list or its people, and for nothing else.
    waits_since: BTreeMap<OwnedRoomId, Instant>,
}

/// What the history says of the session.
struct Session {
    over: bool,
    paused: bool,
    down: Option<Down>,
    /// The list is old, and holds the rooms until then.
    old: Option<Instant>,
    /// Where in the history new devices may last have been missed.
    devices_from: usize,
    /// The same for new members.
    members_from: usize,
    /// Where the answers are that count, and whether they ended an outage.
    answers: Vec<(usize, bool)>,
}

/// The sync is down.
#[derive(Clone, Copy)]
struct Down {
    since: Instant,
    /// It holds the rooms until then, if it does.
    until: Option<Instant>,
}

impl Down {
    /// The rooms are held from now on.
    fn at(at: Instant) -> Self {
        Self {
            since: at,
            until: Some(at + LIST_PATIENCE),
        }
    }
}

impl Session {
    /// New devices and new members may have been missed until here.
    fn nobody_told_at(&mut self, index: usize) {
        self.devices_from = index;
        self.members_from = index;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum People {
    Devices,
    Members,
}

/// How a question for people ended in a room.
#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    /// Where in the history, and whether the answer lasts.
    Answered(usize, bool),
    /// It is still under way.
    NotYet,
    /// Nobody answered it.
    Silent,
    /// The write fence cut it short, and it is as if it had not been asked.
    CutShort,
}

impl Model {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            history: vec![(now, Event::Begun)],
            waits_since: BTreeMap::new(),
        }
    }

    pub(super) fn add(&mut self, now: Instant, event: Event) {
        self.history.push((now, event));
    }

    /// The owner takes a turn. That is noted if it ends a question, or keeps one from ending.
    pub(super) fn turns(&mut self, now: Instant, fenced: bool) {
        // (Whatever happened after its time has ended a question as well.)
        let last = self.history.last().map_or(now, |(at, _)| *at);
        let is_up = |at: Instant| last < at + ANSWER && at + ANSWER <= now;
        if fenced {
            self.add(now, Event::Fenced);
        } else if self
            .questions(People::Devices, 0)
            .any(|(_, at, ..)| is_up(at))
        {
            self.add(now, Event::Looked);
        }
    }

    fn events(&self) -> impl DoubleEndedIterator<Item = (usize, Instant, &Event)> {
        let events = self.history.iter().enumerate();
        events.map(|(index, (at, event))| (index, *at, event))
    }

    fn session(&self) -> Session {
        let begun = self.history[0].0;
        let mut session = Session {
            over: false,
            paused: false,
            down: Some(Down::at(begun)),
            old: Some(begun + LIST_PATIENCE),
            devices_from: 0,
            members_from: 0,
            answers: Vec::new(),
        };
        // Answers before this are of the sync before.
        let mut trusted_from: Option<Instant> = None;
        for (index, at, event) in self.events() {
            let Event::Heard(input) = event else {
                continue;
            };
            let is_trusted = trusted_from.is_none_or(|from| at >= from);
            match input {
                Input::Over => session.over = true,
                Input::Paused => session.paused = true,
                Input::Resumed if session.paused => {
                    session.paused = false;
                    session.nobody_told_at(index);
                    session.down = Some(Down::at(at));
                }
                Input::Resumed => {}
                Input::Slept => {
                    session.nobody_told_at(index);
                    session.down = Some(Down::at(at));
                }
                Input::NoAnswer => {
                    if session.down.is_none() {
                        session.nobody_told_at(index);
                        session.down = Some(Down {
                            since: at,
                            until: None,
                        });
                    }
                }
                Input::Restarts | Input::NetworkGone => {
                    if session.down.is_none() {
                        session.nobody_told_at(index);
                    }
                    let down = session.down.get_or_insert(Down::at(at));
                    let until = *down.until.get_or_insert(at + LIST_PATIENCE);
                    if matches!(input, Input::Restarts) {
                        trusted_from = Some(at + LIST_PATIENCE);
                        session.old.get_or_insert(until);
                    }
                }
                Input::Began => trusted_from = None,
                Input::Answered if is_trusted => {
                    let ended = session.down.take().is_some();
                    if ended {
                        trusted_from = None;
                        session.nobody_told_at(index);
                        session.old = session.old.map(|_| at + LIST_PATIENCE);
                    }
                    session.answers.push((index, ended));
                }
                Input::List(true) if is_trusted => {
                    // (With the sync down, nobody has heard more than before.)
                    if session.old.take().is_some() && session.down.is_none() {
                        session.members_from = index;
                    }
                }
                Input::Answered | Input::List(true) => {}
                Input::List(false) if session.old.is_none() => {
                    let until = session.down.and_then(|down| down.until);
                    session.old = Some(until.unwrap_or(at + LIST_PATIENCE));
                    if session.down.is_none() {
                        session.members_from = index;
                    }
                }
                Input::List(false) => {}
                Input::MembersUnsure => session.members_from = index,
                Input::Wrote(_)
                | Input::Changed(_)
                | Input::NewsLost
                | Input::Failed(_)
                | Input::Refused(_)
                | Input::TryAgain(_)
                | Input::Left(_)
                | Input::Waiting { .. }
                | Input::Devices { .. }
                | Input::Members { .. } => {}
            }
        }
        session
    }

    /// The looks into the queues that were answered: where the question is, and where the answer.
    fn looks(&self) -> Vec<(usize, usize)> {
        let mut looks = Vec::new();
        let mut open: Option<(usize, u64)> = None;
        for (index, _, event) in self.events() {
            match event {
                Event::Asked(Question::Waiting { number, .. }) => {
                    open = Some((index, *number));
                }
                Event::Heard(Input::Waiting { number, .. }) => {
                    if let Some((asked, _)) = open.take_if(|(_, asked)| asked == number) {
                        looks.push((asked, index));
                    }
                }
                _ => {}
            }
        }
        looks
    }

    /// Whether a look is under way at `now`, or the last came to nothing less than a minute ago.
    fn is_looking(&self, now: Instant) -> bool {
        let asked = |event: &Event| matches!(event, Event::Asked(Question::Waiting { .. }));
        let last = self.events().rev().find(|(_, _, event)| asked(event));
        let Some((last, ..)) = last else {
            return false;
        };
        let answered = self.looks().into_iter().find(|(asked, _)| *asked == last);
        match answered.map(|(_, heard)| &self.history[heard]) {
            Some((_, Event::Heard(Input::Waiting { found: Some(_), .. }))) => false,
            Some((at, _)) => now < *at + LOOK,
            None => true,
        }
    }

    /// Where in the history news were first lost after `from`.
    fn lost_news(&self, from: usize) -> Option<usize> {
        let mut events = self.events().skip(from + 1);
        let lost = events.find(|(_, _, event)| matches!(event, Event::Heard(Input::NewsLost)));
        lost.map(|(index, ..)| index)
    }

    /// Whether the rooms that are not known here are to be looked at, too: until a look at them has
    /// come to something, or is under way, that no news were lost after.
    fn is_everywhere_due(&self) -> bool {
        let looks = self.looks();
        !self.events().any(|(asked, _, event)| {
            let heard = looks.iter().find(|(look, _)| *look == asked);
            let failed = heard.is_some_and(|(_, heard)| {
                matches!(
                    self.history[*heard].1,
                    Event::Heard(Input::Waiting { found: None, .. })
                )
            });
            event.is_look_everywhere() && !failed && self.lost_news(asked).is_none()
        })
    }

    /// What lies in the queue of `room`, whether that is to be looked up, and whether there were
    /// ever news of it.
    fn queue(&self, room: &RoomId) -> (Queue, bool, bool) {
        let looks = self.looks();
        let (mut queue, mut unsure, mut known) = (Queue::Empty, false, false);
        let mut last_news = 0;
        for (index, _, event) in self.events() {
            match event {
                Event::Heard(Input::Wrote(id)) if id == room => {
                    if queue == Queue::Empty {
                        queue = Queue::Ready;
                    }
                    (known, last_news) = (true, index);
                }
                Event::Heard(Input::Changed(id) | Input::Failed(id) | Input::TryAgain(id))
                    if id == room =>
                {
                    (unsure, known, last_news) = (true, true, index);
                }
                Event::Heard(Input::Refused(id)) if id == room => {
                    (queue, unsure) = (Queue::Blocked, false);
                    (known, last_news) = (true, index);
                }
                Event::Heard(Input::Left(id)) if id == room && known => {
                    (queue, unsure, last_news) = (Queue::Empty, false, index);
                }
                Event::Heard(Input::NewsLost) if known => (unsure, last_news) = (true, index),
                Event::Asked(Question::Waiting { rooms, .. }) => {
                    unsure |= rooms.iter().any(|id| id == room);
                }
                Event::Heard(Input::Waiting {
                    found: Some(found), ..
                }) => {
                    let Some((asked, _)) = looks.iter().find(|(_, heard)| *heard == index) else {
                        continue;
                    };
                    let is_everywhere = self.history[*asked].1.is_look_everywhere();
                    if last_news < *asked && (unsure || is_everywhere && !known) {
                        queue = found.get(room).copied().unwrap_or_default();
                        known |= queue != Queue::Empty;
                        // (Of a room that was not known then, the news that were lost may be, too.)
                        unsure = known && self.lost_news(*asked).is_some_and(|lost| lost < index);
                    }
                }
                Event::Forgotten(id) if id == room => known = false,
                _ => {}
            }
        }
        (queue, unsure, known)
    }

    /// Since when `room` is on, and whether it does not wait for what it lacks, as it had waited for
    /// the longest time.
    fn on(&self, room: &RoomId) -> Option<(usize, bool)> {
        let mut on = None;
        for (index, _, event) in self.events() {
            match event {
                Event::SwitchedOn {
                    room: id,
                    waited_long_enough,
                } if id == room => on = Some((index, *waited_long_enough)),
                Event::SwitchedOff(id) if id == room => on = None,
                Event::HasAll(id) if id == room => on = on.map(|(since, _)| (since, false)),
                Event::Heard(Input::Slept) => on = on.map(|(since, _)| (since, false)),
                _ => {}
            }
        }
        on
    }

    pub(super) fn is_on(&self, room: &RoomId) -> bool {
        self.on(room).is_some()
    }

    /// Where in the history the room was last left or forgotten.
    fn gone(&self, room: &RoomId) -> usize {
        let mut last = self.events().rev();
        let last = last.find(|(_, _, event)| event.is_end_of(room));
        last.map_or(0, |(index, ..)| index)
    }

    /// The last failure of `room`: when, how long it holds the room, and where in the history.
    fn failure(&self, room: &RoomId) -> Option<(Instant, Duration, usize)> {
        let looks = self.looks();
        let mut last: Option<(Instant, Duration, usize)> = None;
        let mut in_a_row = 0;
        let gone = self.gone(room);
        // Where the room was switched on, while it is.
        let mut on = None;
        for (index, at, event) in self.events() {
            let is_missed = match event {
                Event::SwitchedOn { room: id, .. } if id == room => {
                    on = Some(index);
                    continue;
                }
                Event::SwitchedOff(id) if id == room => {
                    on = None;
                    continue;
                }
                Event::Heard(Input::Failed(id)) if id == room => false,
                Event::Heard(Input::Waiting {
                    found: Some(found),
                    still,
                    ..
                }) if still.iter().any(|id| id == room)
                    && found.get(room) == Some(&Queue::Ready) =>
                {
                    let look = looks.iter().find(|(_, heard)| *heard == index);
                    if !look.is_some_and(|(asked, _)| on.is_some_and(|on| on < *asked)) {
                        continue;
                    }
                    true
                }
                _ => continue,
            };
            if index < gone {
                continue;
            }
            let is_new_row = last.is_none_or(|(before, ..)| at - before >= seconds(120));
            in_a_row = if is_new_row { 1 } else { in_a_row + 1 };
            let pause = match (is_missed, in_a_row) {
                (false, 1) => 5,
                (false, 2) => 10,
                (false, 3) => 20,
                (false, 4) => 40,
                _ => 60,
            };
            last = Some((at, seconds(pause), index));
        }
        last
    }

    fn is_held_by_a_failure(&self, room: &RoomId, now: Instant, session: &Session) -> bool {
        let Some((at, pause, failed)) = self.failure(room) else {
            return false;
        };
        let is_a_try =
            |event: &Event| matches!(event, Event::Heard(Input::TryAgain(id)) if id == room);
        if self.history[failed..]
            .iter()
            .any(|(_, event)| is_a_try(event))
        {
            return false;
        }
        match session.answers.iter().find(|(index, _)| *index > failed) {
            // It failed for the outage.
            Some((_, true)) => false,
            Some((_, false)) => now < at + pause,
            None => true,
        }
    }

    /// The questions for the people that were handed out since `from`: where, when, the number and
    /// the rooms.
    fn questions(
        &self,
        people: People,
        from: usize,
    ) -> impl Iterator<Item = (usize, Instant, u64, &[OwnedRoomId])> {
        self.events()
            .skip(from + 1)
            .filter_map(move |(index, at, event)| match event {
                Event::Asked(Question::Devices { number, rooms }) if people == People::Devices => {
                    Some((index, at, *number, &rooms[..]))
                }
                Event::Asked(Question::Members { number, rooms, .. })
                    if people == People::Members =>
                {
                    Some((index, at, *number, &rooms[..]))
                }
                _ => None,
            })
    }

    /// How the question at `asked` ended for `room` by `now`.
    fn end_of(
        &self,
        room: &RoomId,
        people: People,
        (asked, asked_at, number): (usize, Instant, u64),
        now: Instant,
    ) -> End {
        let mut no_network = false;
        // From then on its time is never up: whoever has asked for devices gives up, and says so.
        let mut fenced = false;
        let mut end = self.history.len();
        for (index, at, event) in self.events().skip(asked + 1) {
            if matches!(event, Event::Fenced) && people == People::Devices {
                fenced = true;
            }
            let is_it = |id: &u64, rooms: &[OwnedRoomId]| {
                *id == number && rooms.iter().any(|id| id == room)
            };
            // (That counts whenever it is said.)
            if let Event::Heard(Input::Devices {
                number,
                rooms,
                answer: Devices::Fenced,
            }) = event
                && people == People::Devices
                && is_it(number, rooms)
            {
                return End::CutShort;
            }
            if at >= asked_at + ANSWER && !fenced {
                end = index;
                break;
            }
            if fenced && no_network {
                return End::CutShort;
            }
            match event {
                Event::Heard(Input::Devices {
                    number,
                    rooms,
                    answer,
                }) if people == People::Devices && is_it(number, rooms) => match answer {
                    Devices::Known => return End::Answered(index, true),
                    Devices::LeftOut | Devices::Silent => return End::Answered(index, false),
                    Devices::NoNetwork if fenced => return End::CutShort,
                    Devices::NoNetwork => no_network = true,
                    // (Seen to above.)
                    Devices::Fenced => {}
                },
                Event::Heard(Input::Members { number, rooms })
                    if people == People::Members && is_it(number, rooms) =>
                {
                    return End::Answered(index, true);
                }
                _ => {}
            }
        }
        if now < asked_at + ANSWER || fenced {
            End::NotYet
        } else if no_network {
            End::Answered(end, false)
        } else {
            End::Silent
        }
    }

    /// Whether the server left a question for devices without an answer since `from`.
    fn is_silent(&self, from: usize, now: Instant) -> bool {
        self.questions(People::Devices, from).any(|(asked, at, number, rooms)| {
            let is_told = self.events().skip(asked).any(|(_, _, event)| {
                matches!(event, Event::Heard(Input::Devices { number: of, answer: Devices::Silent, .. }) if *of == number)
            });
            is_told
                || rooms.iter().any(|room| {
                    // (Nobody waits for it in a room that was left meanwhile.)
                    let mut meanwhile = self.events().skip(asked);
                    let is_gone = meanwhile
                        .any(|(_, later, event)| later < at + ANSWER && event.is_end_of(room));
                    !is_gone && self.end_of(room, People::Devices, (asked, at, number), now) == End::Silent
                })
        })
    }

    /// Whether `room` was at rest right before the event `at` of the history.
    fn rests(&self, room: &RoomId, at: usize) -> bool {
        let before = self.events().take(at);
        let before = before.filter_map(|(_, _, event)| match event {
            Event::Begins(id) if id == room => Some(false),
            Event::Rests(id) if id == room => Some(true),
            _ => None,
        });
        before.last().unwrap_or(true)
    }

    /// Whether `room` need not wait for these any more, and whether a question is under way.
    fn seen_to(
        &self,
        room: &RoomId,
        people: People,
        now: Instant,
        session: &Session,
    ) -> (bool, bool) {
        let from = match people {
            People::Devices => session.devices_from,
            People::Members => session.members_from,
        };
        if people == People::Devices && self.is_silent(from, now) {
            return (true, false);
        }
        let mut is_under_way = false;
        for (asked, at, number, rooms) in self.questions(people, from.max(self.gone(room))) {
            if !rooms.iter().any(|id| id == room) {
                continue;
            }
            let (end, lasts) = match self.end_of(room, people, (asked, at, number), now) {
                End::Answered(end, lasts) => (end, lasts),
                End::Silent => {
                    let is_later = |(_, later, _): &(usize, Instant, &Event)| *later >= at + ANSWER;
                    let end = self.events().find(is_later);
                    (end.map_or(self.history.len(), |(index, ..)| index), false)
                }
                End::NotYet => {
                    is_under_way = true;
                    continue;
                }
                End::CutShort => continue,
            };
            // It counts for as long as somebody would tell of a change. Without that, for the messages
            // that go now, and those that wait for it: until the room is switched off or comes to rest.
            let lasts = lasts && (people == People::Members || session.down.is_none());
            let mut later = self.events().skip(end);
            let is_over = self.rests(room, end)
                || later.any(|(_, _, event)| match event {
                    Event::SwitchedOff(id) | Event::Rests(id) => id == room,
                    _ => false,
                });
            if lasts || !is_over {
                return (true, false);
            }
        }
        (false, is_under_way)
    }

    /// Why `room` may not send: the word for it, as [`World::says`] has it. `capped`: it goes once it
    /// has waited for the longest time. Otherwise this is what it lacks, however long it has waited.
    fn hold(
        &self,
        room: &RoomId,
        now: Instant,
        fenced: bool,
        capped: bool,
    ) -> Option<&'static str> {
        let session = self.session();
        if session.over {
            return Some("over");
        }
        if fenced {
            return Some("fenced");
        }
        if session.paused {
            return Some("paused");
        }
        if self.is_held_by_a_failure(room, now, &session) {
            return Some("failed");
        }
        if capped && self.on(room).is_some_and(|(_, long)| long) {
            return None;
        }
        let waited = now - self.waits_since.get(room).copied().unwrap_or(now);
        let may_wait = |longest| !capped || waited < seconds(longest);
        let down = session.down.and_then(|down| down.until);
        if down.is_some_and(|until| now < until) && may_wait(36) {
            return Some("down");
        }
        if session.old.is_some_and(|until| now < until) && may_wait(36) {
            return Some("list");
        }
        let is_seen_to = |people| self.seen_to(room, people, now, &session).0;
        let all = is_seen_to(People::Devices) && is_seen_to(People::Members);
        (!all && may_wait(40)).then_some("people")
    }

    pub(super) fn says(&self, room: &RoomId, now: Instant, fenced: bool) -> Option<&'static str> {
        self.hold(room, now, fenced, true)
    }

    /// Whether `room` is to be on, and whether it is only because it has waited for so long.
    pub(super) fn may_send(&self, room: &RoomId, now: Instant, fenced: bool) -> Option<bool> {
        let is_ready = self.queue(room).0 == Queue::Ready;
        let may = is_ready && self.hold(room, now, fenced, true).is_none();
        may.then(|| match self.on(room) {
            Some((_, long)) => long,
            None => self.hold(room, now, fenced, false).is_some(),
        })
    }

    /// Whether `room` waits only for the time being: something waits there, and it is neither
    /// stopped nor after a failure.
    pub(super) fn is_free_but_for_news(&self, room: &RoomId, now: Instant, fenced: bool) -> bool {
        let is_ready = self.queue(room).0 == Queue::Ready;
        let hold = self.hold(room, now, fenced, true);
        is_ready && matches!(hold, None | Some("down" | "list" | "people"))
    }

    /// The rooms whose people are to be asked for now.
    pub(super) fn to_ask_for(
        &self,
        rooms: &[OwnedRoomId],
        now: Instant,
        fenced: bool,
    ) -> [Vec<OwnedRoomId>; 2] {
        let session = self.session();
        [People::Devices, People::Members].map(|people| {
            let is_to = |room: &&OwnedRoomId| {
                self.queue(room).0 == Queue::Ready
                    && self.hold(room, now, fenced, !self.has_waited_long_enough(room))
                        == Some("people")
                    && self.seen_to(room, people, now, &session) == (false, false)
            };
            rooms.iter().filter(is_to).cloned().collect()
        })
    }

    /// The rooms whose queues are to be looked into now, those of them that are on, and whether the
    /// rooms that are not known here are, too. `None`: nobody is to look.
    pub(super) fn to_look_at(
        &self,
        rooms: &[OwnedRoomId],
        now: Instant,
        fenced: bool,
    ) -> Option<(Vec<OwnedRoomId>, Vec<OwnedRoomId>, bool)> {
        let session = self.session();
        if session.over || session.paused || fenced || self.is_looking(now) {
            return None;
        }
        let is_to = |room: &&OwnedRoomId| {
            // The last time that somebody knew it is on: when it went on, or by a look since.
            let is_old = self.on(room).is_some_and(|(on, _)| {
                let looks = self.looks().into_iter().filter(|(asked, _)| {
                    matches!(&self.history[*asked].1, Event::Asked(Question::Waiting { rooms, .. }) if rooms.contains(room))
                });
                let looks = looks.filter_map(|(asked, heard)| match &self.history[heard].1 {
                    // (Unless there were news of it in between.)
                    Event::Heard(Input::Waiting { found: Some(_), .. }) => {
                        self.has_no_news(room, asked, heard).then_some(heard)
                    }
                    _ => None,
                });
                let seen = looks.max().unwrap_or(0).max(on);
                now >= self.history[seen].0 + LOOK
            });
            self.queue(room).1 || is_old
        };
        let rooms: Vec<_> = rooms.iter().filter(is_to).cloned().collect();
        let on = rooms.iter().filter(|room| self.on(room).is_some());
        let on = on.cloned().collect();
        let everywhere = self.is_everywhere_due();
        (everywhere || !rooms.is_empty()).then_some((rooms, on, everywhere))
    }

    /// What the user is told of a message that waits in `room`.
    pub(super) fn tells(&self, room: &RoomId, now: Instant, fenced: bool) -> Option<Why> {
        let hold = self.says(room, now, fenced);
        if self.on(room).is_some() || matches!(hold, Some("over" | "fenced" | "paused")) {
            return None;
        }
        let queue = self.queue(room).0;
        if queue != Queue::Ready {
            return (queue == Queue::Blocked).then_some(Why::Earlier);
        }
        let down = self.session().down;
        if down.is_some_and(|down| now - down.since >= seconds(3)) {
            return Some(Why::NoConnection);
        }
        let waited = now - self.waits_since.get(room).copied().unwrap_or(now);
        match hold? {
            "failed" => {
                let again = self.failure(room).map(|(at, pause, _)| at + pause);
                let again = again.filter(|at| now < *at);
                Some(again.map_or(Why::NoConnection, |at| Why::Again { at }))
            }
            "list" | "people" if waited >= seconds(2) => Some(Why::Checking),
            _ => None,
        }
    }

    fn has_no_news(&self, room: &RoomId, from: usize, to: usize) -> bool {
        !self.history[from..to].iter().any(|(_, event)| match event {
            Event::Heard(
                Input::Wrote(id)
                | Input::Changed(id)
                | Input::Failed(id)
                | Input::Refused(id)
                | Input::TryAgain(id)
                | Input::Left(id),
            ) => id == room,
            Event::Heard(Input::NewsLost) => true,
            _ => false,
        })
    }

    /// Whether nothing is lost when the room is forgotten.
    pub(super) fn may_be_forgotten(&self, room: &RoomId, now: Instant) -> bool {
        let (queue, unsure, _) = self.queue(room);
        // Whatever is known of its people is asked for once, and not with every message.
        let session = self.session();
        let is_seen_to = |people| self.seen_to(room, people, now, &session).0;
        let is_silent = self.is_silent(session.devices_from, now);
        let is_known = !is_silent && is_seen_to(People::Devices) || is_seen_to(People::Members);
        let is_quiet = self
            .failure(room)
            .is_none_or(|(at, ..)| now - at >= seconds(120));
        queue == Queue::Empty && !unsure && !is_known && is_quiet && self.on(room).is_none()
    }

    fn has_waited_long_enough(&self, room: &RoomId) -> bool {
        self.on(room).is_some_and(|(_, long)| long)
    }

    /// Whether nobody tells who comes into the rooms.
    pub(super) fn is_blind(&self) -> bool {
        let session = self.session();
        session.down.is_some() || session.old.is_some()
    }

    /// The owner has turned its switches: notes who waits for the sync, the list or its people, who has
    /// all of it now, and where there is nothing to do.
    pub(super) fn note_who_waits(&mut self, rooms: &[OwnedRoomId], now: Instant, fenced: bool) {
        for room in rooms {
            let waits = self.queue(room).0 == Queue::Ready
                && matches!(
                    self.says(room, now, fenced),
                    Some("down" | "list" | "people")
                );
            if waits {
                self.waits_since.entry(room.clone()).or_insert(now);
            } else {
                self.waits_since.remove(room);
            }
            let rests = !waits && !self.is_on(room);
            if rests != self.rests(room, self.history.len()) {
                let event = if rests { Event::Rests } else { Event::Begins };
                self.add(now, event(room.clone()));
            }
            if self.has_waited_long_enough(room) && self.hold(room, now, fenced, false).is_none() {
                self.add(now, Event::HasAll(room.clone()));
            }
        }
    }
}
