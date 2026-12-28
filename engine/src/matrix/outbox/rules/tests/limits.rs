//! How long a message waits at most.

use super::*;

/// A server whose sync fails may still take messages.
#[test]
fn a_sync_that_is_down_holds_the_rooms_for_as_long_as_the_list_may_take() {
    let mut world = World::calm();
    world.is_sent();
    world.hear(Input::Restarts);
    world.wait(seconds(6));
    world.hear(Input::Wrote(here()));
    world.wait(seconds(4) - 2 * MOMENT);
    assert_eq!(world.says(), "down");
    world.wait(2 * MOMENT);
    // Its people are asked for all the same.
    assert_eq!(world.says(), "people");
    world.people_are_known();
    assert!(world.is_on(&here()));
}

/// The sync is tried again every few seconds, and fails every time.
#[test]
fn further_failures_in_an_outage_make_nobody_wait_anew() {
    let mut world = World::calm();
    world.is_sent();
    for _ in 0..5 {
        world.hear(Input::Restarts);
        world.hear(Input::Began);
        world.hear(Input::List(false));
        world.wait(seconds(3));
    }
    world.hear(Input::Wrote(here()));
    assert_eq!(world.says(), "people");
}

/// Nothing says that the connection is gone: it may be one big answer on a slow line.
#[test]
fn a_sync_without_an_answer_holds_nobody_but_has_the_people_asked_for() {
    let mut world = World::calm();
    let number = world.rules.outage;
    world.is_sent();
    world.hear(Input::NoAnswer);
    world.hear(Input::Wrote(here()));
    assert_eq!(world.says(), "people");
    world.people_are_known();
    assert!(world.is_on(&here()));
    // The answer ends it like any other outage.
    world.hear(Input::Answered);
    assert_eq!(world.rules.outage, number + 2);
    assert_eq!(world.says(), "people");
}

/// With the sync down the list could not come, so it has its time from the return on.
#[test]
fn after_an_outage_the_list_has_its_time_from_the_first_answer_on() {
    let mut world = World::calm();
    world.hear(Input::Restarts);
    world.hear(Input::Began);
    world.wait(seconds(9));
    world.hear(Input::Answered);
    world.wait(seconds(10) - 2 * MOMENT);
    assert_eq!(world.says(), "list");
    world.wait(2 * MOMENT);
    assert_eq!(world.says(), "people");
}

/// An answer every three seconds, and a failure after each. Every return would make the rooms wait
/// anew for the list.
#[test]
fn a_sync_that_comes_and_goes_holds_nobody_longer_than_the_longest_wait() {
    let mut world = World::calm();
    world.is_sent();
    let mut written: Option<Instant> = None;
    let (mut sent, mut longest) = (0, Duration::ZERO);
    for second in 0..600 {
        match second % 3 {
            0 => {
                world.hear(Input::Restarts);
                world.hear(Input::Began);
            }
            1 => world.hear(Input::List(false)),
            _ => world.hear(Input::Answered),
        }
        if written.is_none() {
            world.hear(Input::Wrote(here()));
            written = Some(world.now);
        }
        if world.says() == "people" {
            world.people_are_known();
        }
        if world.is_on(&here())
            && let Some(at) = written.take()
        {
            longest = longest.max(world.now - at);
            sent += 1;
            world.is_sent();
        }
        world.wait(seconds(1));
    }
    assert!(longest <= LONGEST, "{longest:?}");
    assert!(sent >= 14, "{sent}");
}

/// What has waited for the longest time stays on until it has gone, whatever the sync does.
#[test]
fn a_room_that_has_waited_for_the_longest_time_goes_on_for_good() {
    let mut world = World::calm();
    for _ in 0..14 {
        world.hear(Input::Restarts);
        world.hear(Input::Began);
        world.hear(Input::Answered);
        world.wait(seconds(3));
    }
    assert!(world.is_on(&here()));
    world.hear(Input::Restarts);
    assert!(world.is_on(&here()));
    // But for the end of its own work, and for what has no limit.
    world.hear(Input::Paused);
    assert!(!world.is_on(&here()));
    world.hear(Input::Resumed);
    world.hear(Input::Answered);
    world.hear(Input::Began);
    world.hear(Input::Answered);
    assert_eq!(world.says(), "list");
}

/// The sync and the list must not use up the time for the people in the room.
#[test]
fn the_people_have_their_time_at_the_end_of_the_longest_wait() {
    let mut world = World::calm();
    let begun = world.now;
    while world.says() != "people" || world.now - begun < seconds(20) {
        world.hear(Input::Restarts);
        world.hear(Input::Began);
        world.hear(Input::Answered);
        world.wait(seconds(1));
    }
    let Some(Hold::People { until }) = world.hold() else {
        panic!("{}", world.says());
    };
    assert!(until - world.now > seconds(2), "{:?}", until - world.now);
    assert!(until - begun <= LONGEST + seconds(1));
}

/// A minute in a paused app is no minute of waiting for the list.
#[test]
fn what_else_holds_a_room_uses_up_none_of_its_time() {
    let holds: [(Step, Step); 3] = [
        (
            |world| world.hear(Input::Paused),
            |world| world.hear(Input::Resumed),
        ),
        (
            |world| {
                world.fenced = true;
                world.turn();
            },
            |world| {
                world.fenced = false;
                world.turn();
            },
        ),
        (
            |world| world.hear(Input::Failed(here())),
            |world| world.hear(Input::TryAgain(here())),
        ),
    ];
    for (comes, goes) in holds {
        let mut world = World::calm();
        world.hear(Input::List(false));
        assert_eq!(world.says(), "list");
        comes(&mut world);
        world.wait(seconds(60));
        goes(&mut world);
        world.hear(Input::List(true));
        world.hear(Input::List(false));
        assert_eq!(world.says(), "list");
        world.wait(seconds(9));
        assert_eq!(world.says(), "list");
    }
}

#[test]
fn nobody_is_woken_while_nothing_waits() {
    let mut world = World::new();
    assert_eq!(world.rules.next(world.now), None);
    world.hear(Input::Wrote(here()));
    assert!(world.rules.next(world.now).is_some());
    world.hear(Input::Paused);
    assert_eq!(world.rules.next(world.now), None);
    world.hear(Input::Resumed);
    world.wait(seconds(10));
    world.people_are_known();
    assert!(world.is_on(&here()));
    world.is_sent();
    assert_eq!(world.rules.next(world.now), None);
}

/// A failure waits for an answer of the sync, however long that takes. Its own pause is over then,
/// and must not wake the owner again and again.
#[test]
fn a_moment_that_has_passed_wakes_nobody() {
    let mut world = World::calm();
    world.hear(Input::Failed(here()));
    world.wait(seconds(30));
    assert_eq!(world.says(), "failed");
    assert_eq!(world.rules.next(world.now), None);
}
