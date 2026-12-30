use std::time::Duration;

use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
use matrix_sdk_ui::room_list_service::RoomListItem;

use super::{Came, FEW, LONGEST, MANY, ROOMS_SETTLE, RoomsDue};
use crate::time::Instant;

fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

fn id(n: usize) -> OwnedRoomId {
    RoomId::parse(format!("!r{n}:localhost")).unwrap()
}

/// So many rooms changed at `now`.
fn come(due: &mut RoomsDue, now: Instant, rooms: impl Iterator<Item = usize>) -> Came {
    due.apply(now, Vec::new(), &mut Vector::new(), |_| {});
    for n in rooms {
        due.changed(&id(n));
    }
    due.rooms_came(now)
}

/// A sync brings several changes of the room list at once: they are summarized once
/// together, [`ROOMS_SETTLE`] after the first, which later ones do not put off. The
/// first rooms after a start are listed at once.
#[test]
fn changes_of_the_room_list_close_together_are_summarized_once() {
    let start = Instant::now();
    let mut due = RoomsDue::default();
    // Before the first rooms, a change waits as any does; its summary, of no rooms
    // yet, is not the first list.
    due.soon(start);
    assert_eq!(due.at, Some(start + ROOMS_SETTLE));
    assert!(!due.made(start + ROOMS_SETTLE));
    assert_eq!(due.at, None);
    due.soon(start + ms(40));
    // The first rooms: at once, also with a change waiting, and nothing waits after it.
    assert_eq!(come(&mut due, start + ms(45), 0..20), Came::First);
    let _ = due.made(start + ms(45));
    assert_eq!(due.at, None);
    // Then rooms, a count, someone ignored: one summary for them all.
    assert_eq!(come(&mut due, start + ms(100), 0..1), Came::Look);
    due.soon(start + ms(110));
    assert_eq!(come(&mut due, start + ms(125), 0..20), Came::Look);
    assert_eq!(due.at, Some(start + ms(100) + ROOMS_SETTLE));
    let _ = due.made(start + ms(130));
    assert_eq!(due.at, None);
    // The next change waits anew.
    due.soon(start + ms(200));
    assert_eq!(due.at, Some(start + ms(200) + ROOMS_SETTLE));
}

/// An account that comes in: `rooms` of them, so many each time and one time after the other,
/// `every` so often. The lists that are made, each as the time since the start and the number of
/// rooms, how many rooms were looked at besides, and the longest that a change waited.
fn login(
    rooms: usize,
    at_once: usize,
    every: Duration,
) -> (Vec<(Duration, usize)>, usize, Duration) {
    let start = Instant::now();
    let mut due = RoomsDue::default();
    let (mut lists, mut looked, mut longest) = (Vec::new(), 0, Duration::ZERO);
    let (mut there, mut waits) = (0, None);
    let mut next = start;
    while there < rooms || due.at.is_some() {
        let now = match due.at {
            Some(at) if there >= rooms || at <= next => {
                looked += if due.made(at) { there } else { 0 };
                lists.push((at - start, there));
                longest = longest.max(waits.take().map_or(Duration::ZERO, |since| at - since));
                continue;
            }
            _ => next,
        };
        let more = (there + at_once).min(rooms);
        waits.get_or_insert(now);
        match come(&mut due, now, there..more) {
            Came::First => {
                let _ = due.made(now);
                lists.push((now - start, more));
                waits = None;
                looked += more;
            }
            Came::Look => looked += more,
            Came::Later => {}
        }
        there = more;
        next = now + every;
    }
    (lists, looked, longest)
}

/// What costs as much as there are rooms (a list, a look at them) is done so rarely while they
/// come in that ten times the rooms are about ten times the work, not a hundred times.
#[test]
fn ten_times_the_rooms_are_about_ten_times_the_work() {
    let work = |rooms| {
        // As in a browser's first login: a hundred batches a second.
        let (lists, looked, longest) = login(rooms, 40, ms(10));
        assert_eq!(lists.last().unwrap().1, rooms, "the last list has them all");
        assert!(longest <= LONGEST, "{longest:?}");
        lists.iter().map(|(_, rooms)| rooms).sum::<usize>() + looked
    };
    let (small, big) = (work(1_000), work(10_000));
    assert!(small <= 10 * 1_000, "{small} of 1000");
    assert!(big <= 15 * small, "{small} of 1000, {big} of 10000");
}

/// The first room shows at once and those after it soon; then the pause grows to its longest.
#[test]
fn the_pause_between_two_lists_grows_while_many_rooms_come_in() {
    let (lists, _, _) = login(20_000, 40, ms(10));
    let at: Vec<_> = lists.iter().map(|(at, _)| at.as_millis()).collect();
    assert_eq!(at[..3], [0, 40, 100], "at first as ever");
    let pauses: Vec<_> = at.windows(2).map(|two| two[1] - two[0]).collect();
    // (The last one has what is left.)
    let pauses = &pauses[..pauses.len() - 1];
    assert!(pauses.is_sorted(), "{pauses:?}");
    assert_eq!(*pauses.last().unwrap(), LONGEST.as_millis());
}

/// An account of fifty rooms has its list as soon as if there was no pause, however much
/// changes there; and one of many rooms in which little changes at a time has it, too.
#[test]
fn the_pause_does_not_grow_in_a_small_account_nor_in_a_big_one_that_is_only_running() {
    let start = Instant::now();
    let mut due = RoomsDue::default();
    assert_eq!(come(&mut due, start, 0..50), Came::First);
    let _ = due.made(start);
    for turn in 1..100 {
        let now = start + turn * ms(35);
        assert_eq!(come(&mut due, now, 0..50), Came::Look);
        assert_eq!(due.at, Some(now + ROOMS_SETTLE));
        let _ = due.made(now + ROOMS_SETTLE);
    }
    let mut due = RoomsDue::default();
    assert_eq!(come(&mut due, start, 0..10_000), Came::First);
    let _ = due.made(start);
    for turn in 1..1_000 {
        let now = start + LONGEST + turn * ms(50);
        // Another room each time, with its place, its preview and its name.
        let room = turn as usize;
        assert_eq!(
            come(&mut due, now, room..room + 1),
            Came::Look,
            "turn {turn}"
        );
        due.soon(now + ms(5));
        due.soon(now + ms(6));
        assert_eq!(due.at, Some(now + ROOMS_SETTLE), "turn {turn}");
        let _ = due.made(now + ROOMS_SETTLE);
    }
}

/// The rooms are in, and right after that one message comes: it does not wait for the pause, nor
/// does what comes after it.
#[test]
fn the_pause_is_gone_at_once_when_no_more_rooms_come_in() {
    let start = Instant::now();
    let mut due = RoomsDue::default();
    assert_eq!(come(&mut due, start, 0..MANY), Came::First);
    let mut now = start;
    let _ = due.made(now);
    for turn in 1..20 {
        now += ms(1);
        come(&mut due, now, turn * MANY..(turn + 1) * MANY);
        now = due.at.unwrap();
        assert!(due.made(now), "the look that was left out");
    }
    assert_eq!(due.pause, LONGEST);
    let message = now + ms(5);
    assert_eq!(come(&mut due, message, 7..8), Came::Later);
    due.soon(message + ms(3));
    assert_eq!(due.at, Some(message + ROOMS_SETTLE));
    // With the look that belongs to it, and from then on all is as ever.
    assert!(due.made(message + ROOMS_SETTLE));
    let next = message + ms(40);
    assert_eq!(come(&mut due, next, 0..2 * FEW), Came::Look);
    assert_eq!(due.at, Some(next + ROOMS_SETTLE));
}

/// Nothing changed for a while after the rooms came in: then the first change is looked at at
/// once, too.
#[test]
fn a_change_after_a_quiet_while_is_looked_at_at_once() {
    for (quiet, looked_at) in [(ms(900), Came::Later), (LONGEST, Came::Look)] {
        let start = Instant::now();
        let mut due = RoomsDue::default();
        come(&mut due, start, 0..1_000);
        let _ = due.made(start);
        assert_eq!(come(&mut due, start + quiet, 0..1), looked_at);
    }
}

/// The same where it is no change of the list that comes first, but what is worked out in the
/// background: a preview, a name.
#[test]
fn what_comes_after_a_quiet_while_does_not_wait_for_the_pause_whatever_it_is() {
    let start = Instant::now();
    let mut due = RoomsDue::default();
    assert_eq!(come(&mut due, start, 0..MANY), Came::First);
    let mut now = start;
    for turn in 1..20 {
        let _ = due.made(now);
        come(&mut due, now + ms(1), turn * MANY..(turn + 1) * MANY);
        now = due.at.unwrap();
    }
    let _ = due.made(now);
    assert_eq!(due.pause, LONGEST);
    let after = now + LONGEST;
    for _ in 0..2 * FEW {
        due.soon(after);
    }
    assert_eq!(due.at, Some(after + ROOMS_SETTLE));
    let _ = due.made(after + ROOMS_SETTLE);
    let next = after + ms(40);
    assert_eq!(come(&mut due, next, 0..2 * FEW), Came::Look);
    assert_eq!(due.at, Some(next + ROOMS_SETTLE));
}

/// Whether many rooms come in is all that is asked: ten thousand are not kept for that.
#[test]
fn no_more_rooms_are_kept_than_it_takes_to_know_that_many_come_in() {
    let mut due = RoomsDue::default();
    let now = Instant::now();
    come(&mut due, now, 0..MANY - 1);
    assert!(!due.is_rush());
    come(&mut due, now, 0..10_000);
    assert!(due.is_rush());
    assert_eq!(due.rush.len(), MANY);
}

/// What becomes of the list with each kind of change, which rooms that brings or takes away, and
/// which of them count as having changed.
#[tokio::test(flavor = "multi_thread")]
async fn every_kind_of_change_of_the_list_says_which_rooms_it_is_about() {
    let client = crate::matrix::left::testing::Server {
        joined: vec!["!a:x", "!b:x", "!c:x", "!d:x"],
        ..Default::default()
    }
    .client()
    .await;
    let room = |name: char| {
        let id = RoomId::parse(format!("!{name}:x")).unwrap();
        RoomListItem::from(client.get_room(&id).unwrap())
    };
    let rooms = |names: &str| -> Vector<RoomListItem> { names.chars().map(room).collect() };
    let called = |id: &RoomId| id.as_str().chars().nth(1).unwrap();
    type Diff = VectorDiff<RoomListItem>;
    // The list was "abc". (What the change is, the list after it, whom it is about, who changed.)
    let kinds: [(Diff, &str, &str, &str); 14] = [
        (Diff::Append { values: rooms("d") }, "abcd", "d", "d"),
        (Diff::Clear, "", "abc", ""),
        (Diff::PushFront { value: room('d') }, "dabc", "d", "d"),
        (Diff::PushBack { value: room('d') }, "abcd", "d", "d"),
        (Diff::PopFront, "bc", "a", ""),
        (Diff::PopBack, "ab", "c", ""),
        (
            Diff::Insert {
                index: 1,
                value: room('d'),
            },
            "adbc",
            "d",
            "d",
        ),
        (
            Diff::Set {
                index: 1,
                value: room('d'),
            },
            "adc",
            "bd",
            "d",
        ),
        (
            Diff::Set {
                index: 1,
                value: room('b'),
            },
            "abc",
            "bb",
            "b",
        ),
        (Diff::Remove { index: 1 }, "ac", "b", ""),
        (Diff::Truncate { length: 1 }, "a", "bc", ""),
        (Diff::Truncate { length: 3 }, "abc", "", ""),
        (
            Diff::Reset {
                values: rooms("db"),
            },
            "db",
            "abcdb",
            "bd",
        ),
        (
            Diff::Reset {
                values: Vector::new(),
            },
            "",
            "abc",
            "",
        ),
    ];
    for (diff, after, about, changed) in kinds {
        let said = format!("{diff:?}").chars().take(12).collect::<String>();
        let mut due = RoomsDue::default();
        let mut list = rooms("abc");
        let mut seen = String::new();
        due.apply(Instant::now(), vec![diff], &mut list, |room| {
            seen.push(called(room.room_id()));
        });
        let now: String = list.iter().map(|room| called(room.room_id())).collect();
        let mut rush: Vec<_> = due.rush.iter().map(|id| called(id)).collect();
        rush.sort_unstable();
        let rush: String = rush.into_iter().collect();
        assert_eq!((&*now, &*seen, &*rush), (after, about, changed), "{said}");
    }
    // Nothing is there to be taken from an empty list.
    for diff in [Diff::PopFront, Diff::PopBack, Diff::Clear] {
        let mut list = Vector::new();
        let nobody = |_: &matrix_sdk::Room| panic!("a room that is not there");
        RoomsDue::default().apply(Instant::now(), vec![diff], &mut list, nobody);
    }
}
