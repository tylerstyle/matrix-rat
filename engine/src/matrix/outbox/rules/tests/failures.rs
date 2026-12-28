//! What happens after a message was not sent.

use super::*;

/// The server answers the sync all along.
fn wait_with_answers(world: &mut World, long: Duration) {
    let end = world.now + long;
    while world.now + seconds(1) < end {
        world.wait(seconds(1));
        world.hear(Input::Answered);
    }
    world.wait(end - world.now);
}

#[test]
fn pauses_grow_with_each_failure_and_begin_anew_after_two_quiet_minutes() {
    let mut world = World::calm();
    for pause in [5, 10, 20, 40, 60, 60] {
        world.hear(Input::Failed(here()));
        assert!(!world.is_on(&here()));
        wait_with_answers(&mut world, seconds(pause) - 2 * MOMENT);
        assert_eq!(world.says(), "failed", "{pause} s");
        world.wait(2 * MOMENT);
        assert!(world.is_on(&here()), "{pause} s");
    }
    wait_with_answers(&mut world, seconds(61));
    world.hear(Input::Failed(here()));
    wait_with_answers(&mut world, seconds(6));
    assert!(world.is_on(&here()));
}

/// A server that answers no sync takes no message either.
#[test]
fn a_pause_ends_only_once_a_sync_has_answered_since_the_failure() {
    let mut world = World::calm();
    world.hear(Input::Answered);
    world.hear(Input::Failed(here()));
    world.wait(seconds(60));
    assert_eq!(world.says(), "failed");
    world.hear(Input::Answered);
    assert!(world.is_on(&here()));
}

#[test]
fn a_try_of_the_users_lifts_the_pause_of_that_room_alone() {
    let mut world = World::calm();
    world.hear(Input::Wrote(there()));
    world.people_are_known();
    world.hear(Input::Failed(here()));
    world.hear(Input::Failed(there()));
    world.hear(Input::TryAgain(here()));
    assert_eq!(world.on, BTreeSet::from([here()]));

    // And nothing else: the room waits for what else there is.
    world.hear(Input::Failed(here()));
    world.hear(Input::Paused);
    world.hear(Input::TryAgain(here()));
    assert_eq!(world.says(), "paused");
    world.hear(Input::Resumed);
    world.hear(Input::NetworkGone);
    world.hear(Input::TryAgain(here()));
    assert_eq!(world.says(), "down");
}

/// A message that is refused for good is the user's to deal with. It is not tried again by itself.
#[test]
fn a_message_that_was_refused_for_good_has_no_pause() {
    let mut world = World::calm();
    world.hear(Input::Refused(here()));
    wait_with_answers(&mut world, seconds(180));
    assert_eq!(world.says(), "blocked");
    assert_eq!(world.on, BTreeSet::new());
}

/// Often a message fails some seconds before the sync notices.
#[test]
fn the_first_answer_after_an_outage_lifts_the_pause_of_what_failed_since_the_answer_before_it() {
    let mut world = World::calm();
    world.hear(Input::Answered);
    world.wait(seconds(1));
    world.hear(Input::Failed(here()));
    world.wait(seconds(3));
    world.hear(Input::Restarts);
    world.hear(Input::Began);
    world.hear(Input::Answered);
    assert_eq!(world.says(), "list");

    // The failure still counts for the next pause.
    world.hear(Input::List(true));
    world.people_are_known();
    assert!(world.is_on(&here()));
    world.hear(Input::Failed(here()));
    wait_with_answers(&mut world, seconds(9));
    assert_eq!(world.says(), "failed");
}

/// The server answered the sync and not the message: that has nothing to do with the outage.
#[test]
fn a_failure_while_the_sync_was_up_keeps_its_pause_over_an_outage() {
    let mut world = World::calm();
    world.hear(Input::Failed(here()));
    world.hear(Input::Answered);
    world.hear(Input::NetworkGone);
    world.hear(Input::Answered);
    assert_eq!(world.says(), "failed");
    world.wait(seconds(5));
    world.people_are_known();
    assert!(world.is_on(&here()));
}

/// The owner is told of an answer in two places, as each misses some.
#[test]
fn the_same_return_told_twice_changes_nothing_the_second_time() {
    let mut world = World::calm();
    world.hear(Input::NetworkGone);
    world.hear(Input::Answered);
    world.people_are_known();
    world.hear(Input::Failed(here()));
    let number = world.rules.session.outage;
    world.hear(Input::Answered);
    assert_eq!(world.rules.session.outage, number);
    assert_eq!(world.says(), "failed");
}

/// Two things at the very same moment: what counts is which came first.
#[test]
fn an_answer_right_before_a_failure_does_not_end_its_pause() {
    let mut world = World::calm();
    world.hear(Input::Answered);
    world.hear_at_once(Input::Failed(here()));
    world.wait(seconds(6));
    assert_eq!(world.says(), "failed");
    world.hear(Input::Answered);
    assert_eq!(world.says(), "goes");
}

#[test]
fn what_failed_right_after_the_last_answer_before_an_outage_failed_for_it() {
    let mut world = World::calm();
    world.hear(Input::Answered);
    world.hear_at_once(Input::Failed(here()));
    world.hear(Input::NetworkGone);
    world.hear(Input::Answered);
    assert_eq!(world.says(), "people");
}
