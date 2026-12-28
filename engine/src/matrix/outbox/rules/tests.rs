//! What follows from what, as it was agreed.

use std::collections::BTreeSet;

use matrix_sdk::ruma::owned_room_id;

use super::*;
use crate::matrix::LIST_PATIENCE;
use crate::matrix::send_retry::PAUSES;

mod reasons;

const MOMENT: Duration = Duration::from_millis(1);

fn here() -> OwnedRoomId {
    owned_room_id!("!here:localhost")
}

/// The rules, and a clock that the test moves on.
struct World {
    rules: Rules,
    now: Instant,
    fenced: bool,
}

impl World {
    /// The session has just begun.
    fn new() -> Self {
        let now = Instant::now();
        Self {
            rules: Rules::new(now, LIST_PATIENCE, &PAUSES),
            now,
            fenced: false,
        }
    }

    /// Everything is up to date, and the user has written in the room [`here`]: it may send.
    fn calm() -> Self {
        let mut world = Self::new();
        world.hear(Input::Began);
        world.hear(Input::Answered);
        world.hear(Input::List(true));
        world.hear(Input::Wrote(here()));
        world.devices_are_known();
        world.members_were_looked_at();
        assert_eq!(world.says(), "goes");
        world
    }

    /// `input` happens, a moment after what happened before.
    fn hear(&mut self, input: Input) {
        self.now += MOMENT;
        self.rules.hear(input, self.now);
    }

    fn devices_are_known(&mut self) {
        self.hear(Input::Devices {
            number: self.rules.outage,
            rooms: vec![here()],
            answer: Devices::Known,
        });
    }

    fn members_were_looked_at(&mut self) {
        self.hear(Input::Members {
            number: self.rules.list_no,
            rooms: vec![here()],
        });
    }

    /// A look into the queue of the room finds this there.
    fn is_looked_up(&mut self, queue: Queue) {
        self.hear(Input::Waiting {
            number: self.rules.news,
            found: BTreeMap::from([(here(), queue)]),
        });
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
