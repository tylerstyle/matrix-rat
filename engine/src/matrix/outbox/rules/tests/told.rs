//! What the user is told of a message that waits.

use super::*;

impl World {
    fn tells(&self) -> Option<Why> {
        self.rules.waits_for(&here(), self.now, self.fenced)
    }
}

#[test]
fn nothing_is_told_of_a_message_that_goes() {
    let mut world = World::calm();
    assert_eq!(world.tells(), None);
    world.is_sent();
    world.hear(Input::NetworkGone);
    world.wait(seconds(60));
    assert_eq!(world.tells(), None, "nothing waits");
}

/// Each start of the sync takes a moment. The bar says nothing of it either.
#[test]
fn no_connection_is_told_once_it_lasts() {
    let mut world = World::calm();
    world.hear(Input::Restarts);
    world.wait(GRACE - MOMENT);
    assert_eq!(world.tells(), None);
    world.wait(MOMENT);
    assert_eq!(world.tells(), Some(Why::NoConnection));
    // It is the same connection that the message failed for.
    world.hear(Input::Failed(here()));
    assert_eq!(world.tells(), Some(Why::NoConnection));
}

#[test]
fn a_message_that_failed_says_when_it_is_tried_again() {
    let mut world = World::calm();
    world.hear(Input::Failed(here()));
    let at = world.now + PAUSES[0];
    assert_eq!(world.tells(), Some(Why::Again { at }));
    // It is time, and no sync has answered since.
    world.wait(PAUSES[0]);
    assert_eq!(world.tells(), Some(Why::NoConnection));
    world.hear(Input::Answered);
    assert_eq!(world.tells(), None);
}

#[test]
fn what_waits_behind_a_refused_message_says_so() {
    let mut world = World::calm();
    world.hear(Input::Refused(here()));
    world.hear(Input::Wrote(here()));
    assert_eq!(world.tells(), Some(Why::Earlier));
    world.hear(Input::NetworkGone);
    world.wait(seconds(10));
    assert_eq!(world.tells(), Some(Why::Earlier));
}

#[test]
fn a_question_is_told_only_if_it_takes_long() {
    let mut world = World::calm();
    world.hear(Input::MembersUnsure);
    world.wait(UNTOLD - MOMENT);
    assert_eq!(world.tells(), None);
    world.wait(MOMENT);
    assert_eq!(world.tells(), Some(Why::Checking));
}

#[test]
fn nothing_is_told_while_everything_is_held() {
    let holds: [Step; 3] = [
        |world| world.hear(Input::Paused),
        |world| world.hear(Input::Over),
        |world| {
            world.fenced = true;
            world.turn();
        },
    ];
    for comes in holds {
        let mut world = World::calm();
        world.hear(Input::NetworkGone);
        world.wait(GRACE);
        assert_eq!(world.tells(), Some(Why::NoConnection));
        comes(&mut world);
        assert_eq!(world.tells(), None);
    }
}

/// The owner is woken when what is told changes, and not only for its switches.
#[test]
fn somebody_looks_when_the_words_change() {
    let mut world = World::calm();
    world.hear(Input::MembersUnsure);
    let since = world.now;
    assert_eq!(world.next(), Some(since + UNTOLD));
    let mut world = World::calm();
    world.hear(Input::Restarts);
    let since = world.now;
    world.wait(UNTOLD);
    assert_eq!(world.next(), Some(since + GRACE));
}

/// While the app was paused nobody could read it, and the new sync has its moment like any other.
#[test]
fn no_connection_counts_from_the_end_of_a_pause() {
    let mut world = World::calm();
    world.hear(Input::NetworkGone);
    world.wait(GRACE);
    assert_eq!(world.tells(), Some(Why::NoConnection));
    world.hear(Input::Paused);
    world.wait(seconds(60));
    world.hear(Input::Resumed);
    assert_eq!(world.tells(), None);
    world.wait(GRACE);
    assert_eq!(world.tells(), Some(Why::NoConnection));
}
