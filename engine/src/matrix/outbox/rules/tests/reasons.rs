//! Every two reasons together: the end of one never lifts the other.
//!
//! The answers are written by hand. Worked out by the rules, they would agree with any mistake
//! there.

use super::*;

/// Something that keeps a message in its room.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Reason {
    Over,
    Fenced,
    Paused,
    Failed,
    Down,
    List,
    Devices,
    Members,
    Blocked,
}

use Reason::*;

const ALL: [Reason; 9] = [
    Over, Fenced, Paused, Failed, Down, List, Devices, Members, Blocked,
];

impl World {
    fn comes(&mut self, reason: Reason) {
        match reason {
            Over => self.hear(Input::Over),
            Fenced => {
                self.fenced = true;
                self.turn();
            }
            Paused => self.hear(Input::Paused),
            Failed => self.hear(Input::Failed(here())),
            Down => self.hear(Input::NetworkGone),
            List => self.hear(Input::List(false)),
            // (By itself this number does not rise: it takes an outage or a pause.)
            Devices => {
                self.rules.session.outage += 1;
                self.turn();
            }
            Members => self.hear(Input::MembersUnsure),
            Blocked => self.hear(Input::Refused(here())),
        }
    }

    fn goes(&mut self, reason: Reason) {
        match reason {
            // Nothing ends it. This is what comes closest.
            Over => self.hear(Input::Resumed),
            Fenced => {
                self.fenced = false;
                self.turn();
            }
            Paused => self.hear(Input::Resumed),
            Failed => self.hear(Input::TryAgain(here())),
            Down => self.hear(Input::Answered),
            List => self.hear(Input::List(true)),
            Devices => self.devices_are_known(),
            Members => self.members_were_looked_at(),
            Blocked => {
                self.hear(Input::Changed(here()));
                self.is_looked_up(Queue::Ready);
            }
        }
    }
}

/// Each reason alone: what holds the room, and what does once the reason is gone.
const ALONE: [(Reason, &str, &str); 9] = [
    (Over, "over", "over"),
    (Fenced, "fenced", "goes"),
    // The sync was stopped meanwhile, and has not answered yet.
    (Paused, "paused", "down"),
    (Failed, "failed", "goes"),
    (Down, "down", "people"),
    // Somebody may have joined.
    (List, "list", "people"),
    (Devices, "people", "goes"),
    (Members, "people", "goes"),
    (Blocked, "blocked", "goes"),
];

/// The first reason, the second, and what holds the room
/// - with both,
/// - once the first has gone, and then the second,
/// - once the second has gone, and then the first.
type Row = (
    Reason,
    Reason,
    &'static str,
    [&'static str; 2],
    [&'static str; 2],
);

#[rustfmt::skip]
const TOGETHER: [Row; 36] = [
    (Over, Fenced,     "over",   ["over", "over"],      ["over", "over"]),
    (Over, Paused,     "over",   ["over", "over"],      ["over", "over"]),
    (Over, Failed,     "over",   ["over", "over"],      ["over", "over"]),
    (Over, Down,       "over",   ["over", "over"],      ["over", "over"]),
    (Over, List,       "over",   ["over", "over"],      ["over", "over"]),
    (Over, Devices,    "over",   ["over", "over"],      ["over", "over"]),
    (Over, Members,    "over",   ["over", "over"],      ["over", "over"]),
    (Over, Blocked,    "over",   ["over", "over"],      ["over", "over"]),

    (Fenced, Paused,   "fenced", ["paused", "down"],    ["fenced", "down"]),
    (Fenced, Failed,   "fenced", ["failed", "goes"],    ["fenced", "goes"]),
    (Fenced, Down,     "fenced", ["down", "people"],    ["fenced", "people"]),
    (Fenced, List,     "fenced", ["list", "people"],    ["fenced", "people"]),
    // Nobody is asked while something else holds the room, so there is no answer either.
    (Fenced, Devices,  "fenced", ["people", "goes"],    ["fenced", "people"]),
    (Fenced, Members,  "fenced", ["people", "goes"],    ["fenced", "people"]),
    // Nor is the store read then.
    (Fenced, Blocked,  "fenced", ["blocked", "goes"],   ["fenced", "blocked"]),

    // A pause is an outage: that is still there when it ends.
    (Paused, Failed,   "paused", ["failed", "down"],    ["paused", "down"]),
    (Paused, Down,     "paused", ["down", "people"],    ["paused", "down"]),
    (Paused, List,     "paused", ["down", "down"],      ["paused", "down"]),
    (Paused, Devices,  "paused", ["down", "down"],      ["paused", "down"]),
    (Paused, Members,  "paused", ["down", "down"],      ["paused", "down"]),
    (Paused, Blocked,  "paused", ["down", "down"],      ["paused", "down"]),

    // The first answer after an outage lifts the pause of what failed in it.
    (Failed, Down,     "failed", ["down", "people"],    ["people", "people"]),
    (Failed, List,     "failed", ["list", "people"],    ["failed", "people"]),
    (Failed, Devices,  "failed", ["people", "goes"],    ["failed", "people"]),
    (Failed, Members,  "failed", ["people", "goes"],    ["failed", "people"]),
    (Failed, Blocked,  "failed", ["blocked", "goes"],   ["failed", "goes"]),

    (Down, List,       "down",   ["list", "people"],    ["down", "people"]),
    // Who was asked for in an outage is asked for again after it.
    (Down, Devices,    "down",   ["people", "people"],  ["down", "people"]),
    (Down, Members,    "down",   ["people", "people"],  ["down", "people"]),
    (Down, Blocked,    "down",   ["people", "people"],  ["down", "people"]),

    (List, Devices,    "list",   ["people", "people"],  ["list", "people"]),
    (List, Members,    "list",   ["people", "goes"],    ["list", "people"]),
    (List, Blocked,    "list",   ["people", "people"],  ["list", "people"]),

    (Devices, Members, "people", ["people", "goes"],    ["people", "goes"]),
    (Devices, Blocked, "people", ["blocked", "goes"],   ["people", "goes"]),

    (Members, Blocked, "people", ["blocked", "goes"],   ["people", "goes"]),
];

/// The same, where it matters that the second came before the first. For a question that is a
/// difference: one that was handed out before something else held the room has its answer count.
#[rustfmt::skip]
const THE_SECOND_CAME_FIRST: [Row; 6] = [
    (Fenced, Devices,  "fenced", ["people", "goes"],    ["fenced", "goes"]),
    (Fenced, Members,  "fenced", ["people", "goes"],    ["fenced", "goes"]),
    (Failed, Devices,  "failed", ["people", "goes"],    ["failed", "goes"]),
    (Failed, Members,  "failed", ["people", "goes"],    ["failed", "goes"]),
    // Behind a message that was refused nobody is asked for.
    (Devices, Blocked, "people", ["people", "people"],  ["people", "goes"]),
    (Members, Blocked, "people", ["people", "people"],  ["people", "goes"]),
];

#[test]
fn each_reason_alone_holds_the_room_until_it_goes() {
    for (reason, holds, then) in ALONE {
        let mut world = World::calm();
        world.comes(reason);
        assert_eq!(world.says(), holds, "{reason:?}");
        world.goes(reason);
        assert_eq!(world.says(), then, "after {reason:?}");
    }
}

#[test]
fn the_end_of_one_reason_never_lifts_another() {
    for row in TOGETHER {
        let (first, second, ..) = row;
        let other = THE_SECOND_CAME_FIRST
            .into_iter()
            .find(|other| (other.0, other.1) == (first, second));
        assert_ne!(other, Some(row), "the order does not matter there");
        for (coming, row) in [
            ([first, second], row),
            ([second, first], other.unwrap_or(row)),
        ] {
            let (_, _, both, first_goes, second_goes) = row;
            for (going, says) in [
                ([first, second], first_goes),
                ([second, first], second_goes),
            ] {
                let mut world = World::calm();
                for reason in coming {
                    world.comes(reason);
                }
                assert_eq!(world.says(), both, "{coming:?} came");
                for (reason, says) in going.into_iter().zip(says) {
                    world.goes(reason);
                    assert_eq!(world.says(), says, "{coming:?} came, {reason:?} went");
                }
            }
        }
    }
}

#[test]
fn the_table_has_every_two_reasons() {
    let mut missing: BTreeSet<_> = ALL
        .into_iter()
        .flat_map(|first| ALL.map(|second| (first, second)))
        .filter(|(first, second)| first < second)
        .collect();
    for (first, second, ..) in TOGETHER {
        assert!(missing.remove(&(first, second)), "{first:?}, {second:?}");
    }
    assert_eq!(missing, BTreeSet::new());
}
