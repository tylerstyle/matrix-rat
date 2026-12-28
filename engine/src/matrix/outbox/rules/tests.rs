//! What follows from what, as it was agreed.

use std::collections::BTreeSet;

use matrix_sdk::ruma::owned_room_id;

use super::*;
use crate::matrix::LIST_PATIENCE;
use crate::matrix::send_retry::PAUSES;

mod failures;
mod limits;
mod model;
mod orders;
mod questions;
mod reasons;
mod switches;
mod told;

const MOMENT: Duration = Duration::from_millis(1);

fn seconds(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn here() -> OwnedRoomId {
    owned_room_id!("!here:localhost")
}

fn there() -> OwnedRoomId {
    owned_room_id!("!there:localhost")
}

/// The rules, a clock that the test moves on, and the switches of the SDK.
struct World {
    rules: Rules,
    now: Instant,
    fenced: bool,
    /// The rooms that are switched on.
    on: BTreeSet<OwnedRoomId>,
    /// What the owner was asked to have looked up, and was not answered yet.
    asked: Vec<Question>,
}

/// Something that is done to the world.
type Step = fn(&mut World);

impl World {
    /// The session has just begun.
    fn new() -> Self {
        let now = Instant::now();
        Self {
            rules: Rules::new(now, LIST_PATIENCE, &PAUSES),
            now,
            fenced: false,
            on: BTreeSet::new(),
            asked: Vec::new(),
        }
    }

    /// Everything is up to date, and the user has written in the room [`here`]: it may send.
    fn calm() -> Self {
        let mut world = Self::new();
        world.hear(Input::Began);
        world.is_looked_up(Queue::Empty);
        world.hear(Input::Answered);
        world.hear(Input::List(true));
        world.hear(Input::Wrote(here()));
        world.people_are_known();
        assert_eq!(world.says(), "goes");
        world
    }

    /// `input` happens, a moment after what happened before, and the owner turns the switches.
    fn hear(&mut self, input: Input) {
        self.now += MOMENT;
        self.hear_at_once(input);
    }

    /// The same without the moment between.
    fn hear_at_once(&mut self, input: Input) {
        self.rules.hear(input, self.now);
        self.turn();
    }

    fn next(&self) -> Option<Instant> {
        self.rules.next(self.now, self.fenced)
    }

    /// The owner turns the switches, and no other than it may (see [`Rules::switches`]). Then it has
    /// looked up what it is to. How many switches it turned.
    fn turn(&mut self) -> usize {
        let switches = self.rules.switches(self.now, self.fenced);
        for (room, on) in &switches {
            if *on {
                assert!(self.on.insert(room.clone()), "it was on");
                assert_eq!(self.rules.holds(room, self.now, self.fenced), None);
            } else {
                assert!(self.on.remove(room), "it was not on");
            }
        }
        self.asked
            .extend(self.rules.questions(self.now, self.fenced));
        switches.len()
    }

    /// Time goes by. The owner looks when the rules want it to, and at no other time.
    fn wait(&mut self, long: Duration) {
        let end = self.now + long;
        while let Some(next) = self.next().filter(|next| *next <= end) {
            assert!(next > self.now, "it is woken for what has passed");
            self.now = next;
            self.turn();
        }
        self.now = end;
        assert_eq!(self.turn(), 0, "nobody was woken for this");
    }

    fn is_on(&self, room: &RoomId) -> bool {
        self.on.contains(room)
    }

    /// The questions about devices that nobody has answered yet: their numbers and rooms.
    fn asked_for_devices(&mut self) -> Vec<(u64, Vec<OwnedRoomId>)> {
        let (these, others) = std::mem::take(&mut self.asked)
            .into_iter()
            .partition(|asked| matches!(asked, Question::Devices { .. }));
        self.asked = others;
        numbers_and_rooms(these)
    }

    /// The same of the questions about members.
    fn asked_for_members(&mut self) -> Vec<(u64, Vec<OwnedRoomId>)> {
        let (these, others) = std::mem::take(&mut self.asked)
            .into_iter()
            .partition(|asked| matches!(asked, Question::Members { .. }));
        self.asked = others;
        numbers_and_rooms(these)
    }

    /// The same of the looks into the queues.
    fn asked_what_waits(&mut self) -> Vec<(u64, Vec<OwnedRoomId>)> {
        let (these, others) = std::mem::take(&mut self.asked)
            .into_iter()
            .partition(|asked| matches!(asked, Question::Waiting { .. }));
        self.asked = others;
        numbers_and_rooms(these)
    }

    /// The questions about devices are answered with this, if there are any.
    fn devices_are(&mut self, answer: Devices) {
        for (number, rooms) in self.asked_for_devices() {
            self.hear(Input::Devices {
                number,
                rooms,
                answer,
            });
        }
    }

    fn devices_are_known(&mut self) {
        self.devices_are(Devices::Known);
    }

    /// The questions about members are answered, if there are any.
    fn members_were_looked_at(&mut self) {
        for (number, rooms) in self.asked_for_members() {
            self.hear(Input::Members { number, rooms });
        }
    }

    fn people_are_known(&mut self) {
        self.devices_are_known();
        self.members_were_looked_at();
    }

    /// Whoever looks into the queues, if anybody does, finds this in the room, and in the others
    /// something that can go.
    fn is_looked_up(&mut self, queue: Queue) {
        // (The next may be asked for with the answer to one.)
        loop {
            let looks = self.asked_what_waits();
            if looks.is_empty() {
                break;
            }
            for (number, rooms) in looks {
                let found = rooms.into_iter().map(|id| (id, Queue::Ready));
                let mut found = BTreeMap::from_iter(found);
                found.insert(here(), queue);
                self.hear(Input::Waiting {
                    number,
                    found: Some(found),
                    still: vec![],
                });
            }
        }
    }

    /// The message that waits in the room is sent, and nothing else is there.
    fn is_sent(&mut self) {
        assert!(self.is_on(&here()), "{}", self.says());
        self.hear(Input::Changed(here()));
        self.is_looked_up(Queue::Empty);
    }

    fn hold(&self) -> Option<Hold> {
        self.rules.holds(&here(), self.now, self.fenced)
    }

    /// Why nothing goes out in the room, or that it goes.
    fn says(&self) -> &'static str {
        match self.hold() {
            Some(hold) => word(hold),
            None => match self.rules.rooms.get(&here()).map(|room| room.queue) {
                Some(Queue::Ready) => "goes",
                Some(Queue::Blocked) => "blocked",
                Some(Queue::Empty) | None => "empty",
            },
        }
    }
}

fn word(hold: Hold) -> &'static str {
    match hold {
        Hold::Over => "over",
        Hold::Fenced => "fenced",
        Hold::Paused => "paused",
        Hold::Failed { .. } => "failed",
        Hold::Down { .. } => "down",
        Hold::List { .. } => "list",
        Hold::People { .. } => "people",
    }
}

fn numbers_and_rooms(questions: Vec<Question>) -> Vec<(u64, Vec<OwnedRoomId>)> {
    let parts = questions.into_iter().map(|question| match question {
        Question::Waiting { number, rooms, .. }
        | Question::Devices { number, rooms }
        | Question::Members { number, rooms, .. } => (number, rooms),
    });
    parts.collect()
}

#[test]
fn what_is_logged_names_no_room() {
    let inputs = [
        Input::NoAnswer,
        Input::Wrote(here()),
        Input::Changed(here()),
        Input::Failed(here()),
        Input::Refused(here()),
        Input::TryAgain(here()),
        Input::Left(here()),
        Input::Waiting {
            number: 1,
            found: Some(BTreeMap::from([(here(), Queue::Ready)])),
            still: vec![here()],
        },
        Input::Devices {
            number: 1,
            rooms: vec![here()],
            answer: Devices::Silent,
        },
        Input::Members {
            number: 1,
            rooms: vec![here()],
        },
    ];
    let questions = [
        Question::Waiting {
            number: 1,
            rooms: vec![here()],
            on: vec![here()],
            everywhere: true,
        },
        Question::Devices {
            number: 1,
            rooms: vec![here()],
        },
        Question::Members {
            number: 1,
            rooms: vec![here()],
            blind: true,
        },
    ];
    let inputs = inputs.iter().map(|input| format!("{input:?}"));
    let questions = questions.iter().map(|question| format!("{question:?}"));
    for shown in inputs.chain(questions) {
        assert!(!shown.contains("here"), "{shown}");
        assert!(!shown.contains("localhost"), "{shown}");
    }
}

/// `Instant` stands still while a computer sleeps, so nothing else here could tell.
#[test]
fn the_time_asleep_counts_as_an_outage() {
    for before in [None, Some(Input::Restarts)] {
        let mut world = World::calm();
        let was_down = before.is_some();
        if let Some(before) = before {
            world.hear(before);
        }
        let number = world.rules.session.outage;
        world.hear(Input::Slept);
        assert_eq!(world.says(), "down");
        assert!(
            world.rules.session.outage > number,
            "down before: {was_down}"
        );
    }
}
