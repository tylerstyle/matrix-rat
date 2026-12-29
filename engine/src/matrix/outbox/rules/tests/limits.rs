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
    use Input::{Began, List, NetworkGone, Restarts};

    for failure in [
        vec![Restarts, Began, List(false)],
        // It fails, and is started again after a pause.
        vec![NetworkGone, Restarts, Began, List(false)],
        // It has no answer for too long, and is stopped for that.
        vec![Restarts, NetworkGone, Restarts, Began, List(false)],
        // The end of one is seen only when the next has begun.
        vec![Restarts, Began, NetworkGone, List(false)],
    ] {
        let mut world = World::calm();
        world.is_sent();
        let fails = |world: &mut World| {
            for input in &failure {
                world.hear(input.clone());
            }
        };
        let end = world.now + MOMENT + seconds(10);
        fails(&mut world);
        world.hear(Input::Wrote(here()));
        let outage = world.rules.session.outage;
        for _ in 0..3 {
            world.wait(seconds(3));
            fails(&mut world);
        }
        world.wait(end - world.now - MOMENT);
        assert_eq!(world.says(), "down", "{failure:?}");
        world.wait(MOMENT);
        assert_eq!(world.says(), "people", "{failure:?}");
        // Nor are the people asked for once more, or the room held again.
        world.people_are_known();
        fails(&mut world);
        assert!(world.is_on(&here()), "{failure:?}");
        assert_eq!(world.rules.session.outage, outage, "{failure:?}");
    }
}

/// Nothing says that the connection is gone: it may be one big answer on a slow line.
#[test]
fn a_sync_without_an_answer_holds_nobody_but_has_the_people_asked_for() {
    let mut world = World::calm();
    let number = world.rules.session.outage;
    world.is_sent();
    world.hear(Input::NoAnswer);
    world.hear(Input::Wrote(here()));
    assert_eq!(world.says(), "people");
    world.people_are_known();
    assert!(world.is_on(&here()));
    // The answer ends it like any other outage.
    world.hear(Input::Answered);
    assert_eq!(world.rules.session.outage, number + 2);
    assert_eq!(world.says(), "people");
}

/// A connection that has been dead for a while, before anybody noticed: only the new sync will tell
/// who has joined and who has a new device since.
#[test]
fn an_outage_that_began_in_silence_holds_the_rooms_once_the_sync_is_started_anew() {
    let mut world = World::calm();
    world.is_sent();
    world.hear(Input::NoAnswer);
    world.wait(seconds(5));
    world.hear(Input::Restarts);
    world.hear(Input::Wrote(here()));
    assert_eq!(world.says(), "down");
    world.hear(Input::Began);
    world.hear(Input::Answered);
    assert_eq!(world.says(), "list");
    world.hear(Input::List(true));
    assert_eq!(world.says(), "people");
}

/// From the first word that the connection is gone, and not from the last.
#[test]
fn an_outage_that_began_in_silence_holds_the_rooms_only_once() {
    for first in [Input::Restarts, Input::NetworkGone] {
        let mut world = World::calm();
        world.is_sent();
        world.hear(Input::NoAnswer);
        world.wait(seconds(5));
        world.hear(first);
        for _ in 0..2 {
            world.wait(seconds(3));
            world.hear(Input::Restarts);
        }
        world.hear(Input::Wrote(here()));
        // Ten seconds after the first, but for a moment.
        world.wait(seconds(4) - 4 * MOMENT);
        assert_eq!(world.says(), "down");
        world.wait(MOMENT);
        assert_eq!(world.says(), "people");
    }
}

/// It was closed in the train, and is opened again at home: that is another outage.
#[test]
fn a_computer_that_slept_in_an_outage_holds_the_rooms_once_more() {
    let mut world = World::calm();
    world.is_sent();
    world.hear(Input::Restarts);
    world.wait(seconds(30));
    world.hear(Input::Wrote(here()));
    assert_eq!(world.says(), "people");
    world.hear(Input::Slept);
    assert_eq!(world.says(), "down");
    world.wait(seconds(10) - MOMENT);
    assert_eq!(world.says(), "down");
    world.wait(MOMENT);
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
    // Nobody answers anything: fourteen seconds, and it goes.
    world.wait(ANSWER);
    assert!(world.is_on(&here()));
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

/// The sync comes and goes until the message goes because it has waited for the longest time.
fn waits_for_the_longest_time() -> World {
    let mut world = World::calm();
    for _ in 0..14 {
        world.hear(Input::Restarts);
        world.hear(Input::Began);
        world.hear(Input::Answered);
        world.wait(seconds(3));
    }
    assert!(world.is_on(&here()));
    world
}

/// What has waited for the longest time stays on until it has gone, whatever the sync does.
#[test]
fn a_room_that_has_waited_for_the_longest_time_goes_on_for_good() {
    let mut world = waits_for_the_longest_time();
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

/// Its people are asked for while it sends. Then the next outage is waited for like any other.
#[test]
fn a_room_that_has_waited_for_the_longest_time_waits_again_once_all_was_well() {
    let mut world = waits_for_the_longest_time();
    world.hear(Input::List(true));
    world.people_are_known();
    assert!(world.is_on(&here()), "{}", world.says());
    world.hear(Input::NetworkGone);
    assert_eq!(world.says(), "down");
}

/// It has waited for what was missing before the night, and not for what is missing since.
#[test]
fn a_room_that_has_waited_for_the_longest_time_waits_again_after_a_sleep() {
    let mut world = waits_for_the_longest_time();
    world.hear(Input::Slept);
    assert_eq!(world.says(), "down");
}

/// The sync and the list must not use up the time for the people in the room.
#[test]
fn the_people_have_their_time_at_the_end_of_the_longest_wait() {
    let mut world = World::calm();
    let begun = world.now;
    for _ in 0..40 {
        world.hear(Input::Restarts);
        world.hear(Input::Began);
        world.hear(Input::Answered);
        world.wait(seconds(1));
        if world.says() == "people" && world.now - begun > seconds(20) {
            break;
        }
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
    let holds: [(Step, Step, &str); 3] = [
        (
            |world| world.hear(Input::Paused),
            |world| world.hear(Input::Resumed),
            // (The sync has to come back, too.)
            "down",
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
            "list",
        ),
        (
            |world| world.hear(Input::Failed(here())),
            |world| world.hear(Input::TryAgain(here())),
            "list",
        ),
    ];
    for (comes, goes, then) in holds {
        let mut world = World::calm();
        world.hear(Input::List(false));
        assert_eq!(world.says(), "list");
        comes(&mut world);
        world.wait(seconds(60));
        goes(&mut world);
        world.hear(Input::List(true));
        world.hear(Input::List(false));
        assert_eq!(world.says(), then);
        world.wait(seconds(9));
        assert_eq!(world.says(), then);
    }
}

#[test]
fn nobody_is_woken_while_nothing_waits() {
    let mut world = World::new();
    assert_eq!(world.next(), None);
    world.hear(Input::Wrote(here()));
    assert!(world.next().is_some());
    world.hear(Input::Paused);
    assert_eq!(world.next(), None);
    world.hear(Input::Resumed);
    world.wait(seconds(10));
    world.people_are_known();
    assert!(world.is_on(&here()));
    world.is_sent();
    assert_eq!(world.next(), None);
}

/// A failure waits for an answer of the sync, however long that takes. Its own pause is over then,
/// and must not wake the owner again and again.
#[test]
fn a_moment_that_has_passed_wakes_nobody() {
    let mut world = World::calm();
    world.hear(Input::Failed(here()));
    world.is_looked_up(Queue::Ready);
    world.wait(seconds(30));
    assert_eq!(world.says(), "failed");
    assert_eq!(world.next(), None);
}

/// The limit of the outage comes first, and changes nothing: the pause after the failure is longer.
#[test]
fn a_room_that_failed_wakes_the_owner_only_when_its_pause_is_over() {
    let mut world = World::calm();
    world.hear(Input::NetworkGone);
    world.wait(seconds(8));
    world.hear(Input::Failed(here()));
    assert_eq!(world.next(), Some(world.now + PAUSES[0]));
}

#[test]
fn nobody_is_woken_under_the_fence() {
    let mut world = World::calm();
    world.hear(Input::NetworkGone);
    assert!(world.next().is_some());
    world.fenced = true;
    assert_eq!(world.next(), None);
}

/// Each time nobody told for a while who has joined and who has a new device.
#[test]
fn after_every_gap_in_the_news_both_devices_and_members_are_looked_up() {
    for gap in [
        vec![Input::NetworkGone],
        vec![Input::NoAnswer],
        vec![Input::Slept],
        vec![Input::Paused, Input::Resumed],
    ] {
        let mut world = World::calm();
        for input in gap {
            world.hear(input);
        }
        world.hear(Input::Answered);
        world.devices_are_known();
        assert_eq!(world.says(), "people");
        world.members_were_looked_at();
        assert_eq!(world.says(), "goes");
    }
}

/// What was seen in the list while it was out of date is seen once more when it is not.
#[test]
fn a_list_that_is_up_to_date_again_has_the_members_looked_at() {
    let mut world = World::calm();
    world.hear(Input::List(false));
    world.wait(LIST_PATIENCE);
    world.members_were_looked_at();
    assert_eq!(world.says(), "goes");
    world.hear(Input::List(true));
    assert_eq!(world.says(), "people");
    world.members_were_looked_at();
    // Told twice, it is no news.
    world.hear(Input::List(true));
    assert_eq!(world.says(), "goes");
}
