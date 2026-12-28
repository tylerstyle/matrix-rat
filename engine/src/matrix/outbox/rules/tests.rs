//! What follows from what, as it was agreed.

use std::collections::BTreeSet;

use matrix_sdk::ruma::owned_room_id;

use super::*;
use crate::matrix::LIST_PATIENCE;
use crate::matrix::send_retry::PAUSES;

mod failures;
mod limits;
mod reasons;
mod switches;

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
        }
    }

    /// Everything is up to date, and the user has written in the room [`here`]: it may send.
    fn calm() -> Self {
        let mut world = Self::new();
        world.hear(Input::Began);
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

    /// The owner turns the switches, and no other than it may (see [`Rules::switches`]). How many
    /// it turned.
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

    fn devices_are_known(&mut self) {
        self.hear(Input::Devices {
            number: self.rules.outage,
            rooms: vec![here(), there()],
            answer: Devices::Known,
        });
    }

    fn members_were_looked_at(&mut self) {
        self.hear(Input::Members {
            number: self.rules.list_no,
            rooms: vec![here(), there()],
        });
    }

    fn people_are_known(&mut self) {
        self.devices_are_known();
        self.members_were_looked_at();
    }

    /// A look into the queues finds this in the room.
    fn is_looked_up(&mut self, queue: Queue) {
        self.hear(Input::Waiting {
            number: self.rules.news,
            found: BTreeMap::from([(here(), queue)]),
        });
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
            Some(Hold::Over) => "over",
            Some(Hold::Fenced) => "fenced",
            Some(Hold::Paused) => "paused",
            Some(Hold::Failed { .. }) => "failed",
            Some(Hold::Down { .. }) => "down",
            Some(Hold::List { .. }) => "list",
            Some(Hold::People { .. }) => "people",
            None => match self.rules.rooms.get(&here()).map(|room| room.queue) {
                Some(Queue::Ready) => "goes",
                Some(Queue::Blocked) => "blocked",
                Some(Queue::Empty) | None => "empty",
            },
        }
    }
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
            found: BTreeMap::from([(here(), Queue::Ready)]),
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
    for input in inputs {
        let shown = format!("{input:?}");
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
        let number = world.rules.outage;
        world.hear(Input::Slept);
        assert_eq!(world.says(), "down");
        assert!(world.rules.outage > number, "down before: {was_down}");
    }
}
