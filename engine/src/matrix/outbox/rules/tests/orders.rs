//! Things that happen in orders nobody thought of: the rules and the [`Model`] have to say the same
//! after each of them.
//!
//! `OUTBOX_ORDERS=200000 cargo test --release -p matrix-rat-engine --lib whatever_order` goes
//! through more of them than every run of the tests does.

use super::model::{Event, Model};
use super::*;

/// So many orders are gone through at every run of the tests. (The model is slow on purpose: a
/// thousand would take about nine seconds without optimisation.)
const ORDERS: u64 = 300;

const TWICE: &str = "two questions of the same kind in one turn";

/// Numbers that are the same at every run (splitmix64).
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        usize::try_from(z % n as u64).expect("it is below n")
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    /// Some of `all`, by the dice.
    fn some_of(&mut self, all: &[OwnedRoomId]) -> Vec<OwnedRoomId> {
        all.iter().filter(|_| self.one_in(2)).cloned().collect()
    }
}

struct Play {
    dice: Dice,
    rules: Rules,
    model: Model,
    now: Instant,
    fenced: bool,
    fence_may_come: bool,
    rooms: [OwnedRoomId; 3],
    /// Questions that were handed out and may still be answered.
    open: Vec<Question>,
    /// Since when each room is off for the sync, the list or its people alone.
    waits_since: BTreeMap<OwnedRoomId, Instant>,
    /// What has happened, for whoever has to find out why.
    steps: Vec<String>,
}

impl Play {
    fn new(seed: u64) -> Self {
        let now = Instant::now();
        let mut play = Self {
            dice: Dice(seed),
            rules: Rules::new(now, LIST_PATIENCE, &PAUSES),
            model: Model::new(now),
            now,
            fenced: false,
            fence_may_come: true,
            rooms: [here(), there(), owned_room_id!("!third:localhost")],
            open: Vec::new(),
            waits_since: BTreeMap::new(),
            steps: Vec::new(),
        };
        play.turn();
        play
    }

    fn check(&self, is_so: bool, what: &str) {
        if !is_so {
            let why = format!("{what}\nafter:\n{}", self.steps.join("\n"));
            // (Nothing is printed for each: the shortest is told in the end.)
            std::panic::resume_unwind(Box::new(why));
        }
    }

    fn name(&self, room: &RoomId) -> &'static str {
        match self.rooms.iter().position(|id| id == room) {
            Some(0) => "A",
            Some(1) => "B",
            Some(2) => "C",
            _ => "another",
        }
    }

    fn names<'a>(&self, rooms: impl IntoIterator<Item = &'a OwnedRoomId>) -> String {
        rooms.into_iter().map(|room| self.name(room)).collect()
    }

    /// The owner's turn, of both. How many switches and questions there were.
    fn turn(&mut self) -> usize {
        let was_fenced = self.fenced;
        let turned = self.switches() + self.questions();
        self.compare();
        // (The fence came up meanwhile, and that is heard of.)
        if self.fenced && !was_fenced {
            return turned + self.turn();
        }
        turned
    }

    /// The switches of the rules are those that the model wants. How many there were.
    fn switches(&mut self) -> usize {
        self.model.turns(self.now, self.fenced);
        let expected = self
            .rooms
            .clone()
            .map(|room| self.model.may_send(&room, self.now, self.fenced));
        let before = self.rooms.clone().map(|room| self.is_on(&room));
        let known: Vec<_> = self.rules.rooms.keys().cloned().collect();
        let switches = self.rules.switches(self.now, self.fenced);
        for (room, on) in &switches {
            let word = if *on { "on" } else { "off" };
            self.steps.push(format!("  {word}: {}", self.name(room)));
        }
        // Now and then the fence comes up while the owner turns the switches.
        let mut skipped = Vec::new();
        let goes_on = switches.iter().filter(|(_, on)| *on).map(|(room, _)| room);
        if self.fence_may_come && goes_on.clone().count() > 0 && self.dice.one_in(20) {
            self.fenced = true;
            skipped.extend(goes_on.skip(self.dice.below(2)).cloned());
            for room in &skipped {
                self.rules.skipped(room);
            }
            let names = self.names(&skipped);
            self.steps.push(format!("  fenced before: {names}"));
        }
        for ((room, expected), was_on) in self.rooms.clone().into_iter().zip(expected).zip(before) {
            let switched = switches.iter().find(|(id, _)| *id == room);
            match (was_on, expected) {
                (false, Some(waited_long_enough)) => {
                    let goes_on = switched.is_some_and(|(_, on)| *on);
                    self.check(goes_on, "a room is not switched on");
                    if skipped.contains(&room) {
                        continue;
                    }
                    let event = Event::SwitchedOn {
                        room,
                        waited_long_enough,
                    };
                    self.model.add(self.now, event);
                }
                (true, None) => {
                    let goes_off = switched.is_some_and(|(_, on)| !*on);
                    self.check(goes_off, "a room is not switched off");
                    self.model.add(self.now, Event::SwitchedOff(room));
                }
                (true, Some(_)) | (false, None) => {
                    self.check(switched.is_none(), "a room is switched");
                }
            }
        }
        self.model
            .note_who_waits(&self.rooms, self.now, self.fenced);
        for room in known {
            if !self.rules.rooms.contains_key(&room) {
                let may = self.model.may_be_forgotten(&room, self.now);
                self.check(may, "a room is forgotten");
                self.model.add(self.now, Event::Forgotten(room));
            }
        }
        switches.len()
    }

    /// The same of the questions.
    fn questions(&mut self) -> usize {
        let to_look_at = self.model.to_look_at(&self.rooms, self.now, self.fenced);
        let [devices, members] = self.model.to_ask_for(&self.rooms, self.now, self.fenced);
        let questions = self.rules.questions(self.now, self.fenced);
        let (mut looked_at, mut asked_for, mut to_be_seen) = (None, vec![], vec![]);
        for question in &questions {
            let (name, rooms) = match question {
                Question::Waiting {
                    rooms,
                    on,
                    everywhere,
                    ..
                } => {
                    self.check(looked_at.is_none(), TWICE);
                    looked_at = Some((rooms.clone(), on.clone(), *everywhere));
                    ("look into", rooms)
                }
                Question::Devices { rooms, .. } => {
                    self.check(asked_for.is_empty(), TWICE);
                    asked_for.clone_from(rooms);
                    ("devices", rooms)
                }
                Question::Members { rooms, blind, .. } => {
                    self.check(*blind == self.model.is_blind(), "blind or not");
                    self.check(to_be_seen.is_empty(), TWICE);
                    to_be_seen.clone_from(rooms);
                    ("members", rooms)
                }
            };
            self.steps
                .push(format!("  asked: {name} {}", self.names(rooms)));
        }
        self.check(looked_at == to_look_at, "another look into the queues");
        self.check(asked_for == devices, "other devices are asked for");
        self.check(to_be_seen == members, "other members are looked at");
        for question in &questions {
            self.model.add(self.now, Event::Asked(question.clone()));
        }
        let asked = questions.len();
        self.open.extend(questions);
        asked
    }

    /// Both say the same of every room, and no room waits for too long.
    fn compare(&mut self) {
        for room in self.rooms.clone() {
            let says = self.rules.holds(&room, self.now, self.fenced).map(word);
            let expected = self.model.says(&room, self.now, self.fenced);
            let what = format!("{} is held by {says:?}, not {expected:?}", self.name(&room));
            self.check(says == expected, &what);
            let tells = self.model.tells(&room, self.now, self.fenced);
            self.check(self.tells(&room) == tells, "something else is told");
            let is_free = self
                .model
                .is_free_but_for_news(&room, self.now, self.fenced);
            if is_free && !self.is_on(&room) {
                let since = *self.waits_since.entry(room).or_insert(self.now);
                self.check(self.now - since < LONGEST, "a room waits for too long");
            } else {
                self.waits_since.remove(&room);
            }
        }
        let next = self.next();
        let is_ahead = next.is_none_or(|next| next > self.now);
        self.check(is_ahead, "the owner is woken for what has passed");
    }

    fn tells(&self, room: &RoomId) -> Option<Why> {
        self.rules.waits_for(room, self.now, self.fenced)
    }

    fn next(&self) -> Option<Instant> {
        self.rules.next(self.now, self.fenced)
    }

    fn is_on(&self, room: &RoomId) -> bool {
        self.model.is_on(room)
    }

    /// Now and then the next thing happens at the very moment that the owner would be woken for, and
    /// before it is.
    fn is_too_late(&mut self) -> bool {
        let next = self.next().filter(|_| self.dice.one_in(6));
        if let Some(next) = next {
            let long = (next - self.now).as_millis();
            self.steps
                .push(format!("{long} ms go by, and nobody looks"));
            self.now = next;
        }
        next.is_some()
    }

    fn hear(&mut self, name: &str, input: Input) {
        // Now and then two things happen at the very same moment.
        if !self.is_too_late() && !self.dice.one_in(4) {
            self.now += MOMENT;
        }
        self.steps.push(name.to_owned());
        self.model.add(self.now, Event::Heard(input.clone()));
        self.rules.hear(input, self.now);
        self.turn();
    }

    fn wait(&mut self, long: Duration) {
        self.steps.push(format!("{} ms go by", long.as_millis()));
        let end = self.now + long;
        while let Some(next) = self.next().filter(|next| *next <= end) {
            self.now = next;
            self.turn();
        }
        let told = self.rooms.clone().map(|room| self.tells(&room));
        self.now = end;
        let tells = self.rooms.clone().map(|room| self.tells(&room));
        self.check(told == tells, "nobody was woken for what is told");
        let turned = self.turn();
        self.check(turned == 0, "nobody was woken for this");
    }

    fn step(&mut self) {
        let room = self.rooms[self.dice.below(3)].clone();
        let name = self.name(&room);
        match self.dice.below(60) {
            0..=7 => self.hear(&format!("wrote {name}"), Input::Wrote(room)),
            8..=11 => self.hear(&format!("changed {name}"), Input::Changed(room)),
            12..=13 => self.hear(&format!("failed {name}"), Input::Failed(room)),
            14 => self.hear(&format!("refused {name}"), Input::Refused(room)),
            15..=16 => self.hear(&format!("tried again {name}"), Input::TryAgain(room)),
            17 => self.hear(&format!("left {name}"), Input::Left(room)),
            18 => self.hear("news lost", Input::NewsLost),
            19 => self.hear("paused", Input::Paused),
            20..=22 => self.hear("resumed", Input::Resumed),
            23..=24 => self.hear("restarts", Input::Restarts),
            25..=27 => self.hear("began", Input::Began),
            28 => self.hear("network gone", Input::NetworkGone),
            29 => self.hear("no answer", Input::NoAnswer),
            30 => self.hear("slept", Input::Slept),
            31..=34 => self.hear("answered", Input::Answered),
            35..=38 => self.hear("list up to date", Input::List(true)),
            39 => self.hear("list old", Input::List(false)),
            40 => self.hear("members unsure", Input::MembersUnsure),
            41 => {
                self.is_too_late();
                self.fenced = !self.fenced && self.dice.one_in(2);
                self.steps.push(format!("fenced: {}", self.fenced));
                self.turn();
            }
            42 if self.dice.one_in(20) => self.hear("over", Input::Over),
            43 if self.dice.one_in(8) => self.comes_and_goes(),
            44 => self.freezes(),
            42..=51 => self.answer(),
            _ => {
                let long = [1, 100, 700, 2_000, 3_900, 6_000, 12_000, 31_000, 125_000];
                let long = long[self.dice.below(long.len())];
                self.wait(Duration::from_millis(long));
            }
        }
    }

    /// A sync that answers and fails every few seconds, now and then for longer than anybody waits.
    fn comes_and_goes(&mut self) {
        for _ in 0..self.dice.below(20) {
            self.hear("restarts", Input::Restarts);
            self.hear("began", Input::Began);
            self.hear("answered", Input::Answered);
            self.wait(seconds(3));
        }
    }

    /// The page is frozen behind the write fence, and nobody looks at anything meanwhile. The owner may
    /// have heard of the fence before that. If not, it is down again by the time that it does
    /// (`Run::turns_switches`).
    fn freezes(&mut self) {
        let long = [100, 3_900, 6_000, 125_000][self.dice.below(4)];
        let is_heard = self.dice.one_in(2);
        self.steps
            .push(format!("frozen for {long} ms, heard: {is_heard}"));
        self.fenced = true;
        if is_heard {
            self.turn();
        }
        self.now += Duration::from_millis(long);
        if !is_heard {
            self.turn();
        }
        self.fenced = false;
        self.turn();
    }

    /// One of the questions is answered, now or long after its time, by the dice.
    fn answer(&mut self) {
        if self.open.is_empty() {
            return;
        }
        let which = self.dice.below(self.open.len());
        // Some are answered twice.
        let question = if self.dice.one_in(8) {
            self.open[which].clone()
        } else {
            self.open.remove(which)
        };
        match question {
            Question::Waiting {
                number,
                rooms,
                on,
                everywhere,
            } => {
                let still = if self.dice.one_in(4) {
                    self.dice.some_of(&on)
                } else {
                    vec![]
                };
                let others = if everywhere {
                    self.rooms.to_vec()
                } else {
                    vec![]
                };
                let mut found = BTreeMap::new();
                for room in rooms.into_iter().chain(others) {
                    let queue = match self.dice.below(6) {
                        0..=2 => Queue::Ready,
                        3 => Queue::Blocked,
                        _ => Queue::Empty,
                    };
                    found.insert(room, queue);
                }
                let found = (!self.dice.one_in(8)).then_some(found);
                let shown = match &found {
                    Some(found) => {
                        let shown = found
                            .iter()
                            .map(|(id, queue)| format!("{} {queue:?}", self.name(id)));
                        shown.collect::<Vec<_>>().join(", ")
                    }
                    None => "nothing could be read".to_owned(),
                };
                let name = format!("found: {shown}; off: {}", self.names(&still));
                self.hear(
                    &name,
                    Input::Waiting {
                        number,
                        found,
                        still,
                    },
                );
            }
            Question::Devices { number, rooms } => {
                let answer = [
                    Devices::Known,
                    Devices::Known,
                    Devices::Known,
                    Devices::LeftOut,
                    Devices::NoNetwork,
                    Devices::Silent,
                    Devices::Fenced,
                ][self.dice.below(7)];
                // (There is an answer for each, or a room would wait behind the fence for good.)
                let (rooms, others) = if self.dice.one_in(4) {
                    let some = self.dice.some_of(&rooms);
                    rooms.into_iter().partition(|room| some.contains(room))
                } else {
                    (rooms, vec![])
                };
                if !others.is_empty() {
                    let rooms = others;
                    self.open.push(Question::Devices { number, rooms });
                }
                let name = format!("devices of {}: {answer:?}", self.names(&rooms));
                self.hear(
                    &name,
                    Input::Devices {
                        number,
                        rooms,
                        answer,
                    },
                );
            }
            Question::Members { number, rooms, .. } => {
                let name = format!("members of {}", self.names(&rooms));
                self.hear(&name, Input::Members { number, rooms });
            }
        }
    }

    /// Everything is well again and nothing waits: no room is to be remembered.
    fn all_is_forgotten(&mut self) {
        (self.fenced, self.fence_may_come) = (false, false);
        for (name, input) in [
            ("resumed", Input::Resumed),
            ("restarts", Input::Restarts),
            ("began", Input::Began),
            ("answered", Input::Answered),
            ("list up to date", Input::List(true)),
            ("news lost", Input::NewsLost),
        ] {
            self.hear(name, input);
        }
        for round in 0..10 {
            for question in std::mem::take(&mut self.open) {
                match question {
                    Question::Waiting { number, .. } => self.hear(
                        "found nothing",
                        Input::Waiting {
                            number,
                            found: Some(BTreeMap::new()),
                            still: vec![],
                        },
                    ),
                    // (Whoever was cut short says so, however late.)
                    Question::Devices { number, rooms } if round == 0 => self.hear(
                        "devices: cut short",
                        Input::Devices {
                            number,
                            rooms,
                            answer: Devices::Fenced,
                        },
                    ),
                    Question::Devices { .. } | Question::Members { .. } => {}
                }
            }
            self.wait(seconds(20));
        }
        self.hear("network gone", Input::NetworkGone);
        self.hear("answered", Input::Answered);
        let is_over = self.rules.session.over;
        self.check(is_over || self.rules.rooms.is_empty(), "a room stays");
        self.check(is_over || self.next().is_none(), "somebody is woken");
    }
}

#[test]
fn whatever_order_things_happen_in_the_rules_say_what_the_history_says() {
    let orders = std::env::var("OUTBOX_ORDERS").ok();
    let orders = orders.map_or(ORDERS, |orders| orders.parse().expect("a number"));
    let begun = std::time::Instant::now();
    // The shortest that fails, and how many do.
    let (mut failed, mut shortest) = (0, None::<(usize, u64, String)>);
    for seed in 0..orders {
        let order = std::panic::catch_unwind(|| {
            let mut play = Play::new(seed);
            for _ in 0..10 + play.dice.below(50) {
                play.step();
            }
            play.all_is_forgotten();
        });
        if let Err(why) = order {
            failed += 1;
            let why = why.downcast::<String>();
            let why = why.map_or_else(|_| "a panic".to_owned(), |why| *why);
            let long = why.lines().count();
            if shortest
                .as_ref()
                .is_none_or(|(shortest, ..)| long < *shortest)
            {
                shortest = Some((long, seed, why));
            }
        }
    }
    if let Some((_, seed, why)) = shortest {
        panic!("{failed} of {orders} orders; the shortest is {seed}: {why}");
    }
    println!("{orders} orders in {:?}", begun.elapsed());
}
