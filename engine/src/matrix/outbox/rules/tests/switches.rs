//! Which rooms are switched on and off, and what is remembered of them.

use super::*;

#[test]
fn a_room_is_on_only_while_something_waits_there_and_nothing_holds_it() {
    let mut world = World::calm();
    assert!(world.is_on(&here()));
    world.hear(Input::Changed(here()));
    assert!(world.is_on(&here()), "nobody knows yet that it is empty");
    world.is_looked_up(Queue::Empty);
    assert!(!world.is_on(&here()));
    world.hear(Input::Wrote(here()));
    assert!(world.is_on(&here()));
    world.hear(Input::List(false));
    assert!(!world.is_on(&here()));
}

/// The SDK wakes the task that sends before it tells of a message. So that it was sent may be heard
/// first, and even what was looked up after that.
#[test]
fn a_message_that_is_told_of_after_it_was_sent_does_not_keep_its_room_on() {
    let mut world = World::calm();
    world.is_sent();
    assert!(!world.is_on(&here()));
    world.hear(Input::Wrote(here()));
    assert!(world.is_on(&here()), "it may be another one");
    world.wait(LOOK);
    world.is_looked_up(Queue::Empty);
    assert!(!world.is_on(&here()));
}

/// The next message in a room that was left on would be sent before the owner heard of it.
#[test]
fn whatever_holds_all_rooms_switches_off_an_empty_one_too() {
    let holds: [(&str, Step); 6] = [
        ("over", |world| world.hear(Input::Over)),
        ("fenced", |world| {
            world.fenced = true;
            world.turn();
        }),
        ("paused", |world| world.hear(Input::Paused)),
        ("down", |world| world.hear(Input::NetworkGone)),
        ("down", |world| world.hear(Input::Restarts)),
        ("list", |world| world.hear(Input::List(false))),
    ];
    for (says, comes) in holds {
        let mut world = World::calm();
        world.hear(Input::Wrote(there()));
        world.people_are_known();
        // It was sent, and the look into the queue is still under way.
        world.hear(Input::Changed(here()));
        assert_eq!(world.on, BTreeSet::from([here(), there()]));
        comes(&mut world);
        assert_eq!(world.says(), says);
        assert_eq!(world.on, BTreeSet::new(), "{says}");
    }
}

/// (That no other room is ever switched off is looked at in every test: `World::turn`.)
#[test]
fn a_room_that_never_went_on_is_not_switched_off() {
    let mut world = World::new();
    world.hear(Input::Wrote(here()));
    world.hear(Input::Refused(there()));
    for input in [Input::Paused, Input::Resumed, Input::Over] {
        world.hear(input);
        assert_eq!(world.turn(), 0);
    }
    assert_eq!(world.on, BTreeSet::new());
}

#[test]
fn a_room_that_the_fence_kept_off_is_not_switched_off_after_it() {
    let mut world = World::calm();
    world.is_sent();
    world.now += MOMENT;
    world.rules.hear(Input::Wrote(here()), world.now);
    let switches = world.rules.switches(world.now, false);
    assert_eq!(switches, [(here(), true)]);
    // The fence comes up before the owner has turned the switch.
    world.rules.skipped(&here());
    assert!(world.rules.switches(world.now, true).is_empty());
    // And the message goes when it is down again.
    assert_eq!(world.rules.switches(world.now, false), [(here(), true)]);
}

#[test]
fn nothing_goes_on_once_the_session_is_over() {
    let mut world = World::calm();
    world.hear(Input::Over);
    for input in [
        Input::Resumed,
        Input::Restarts,
        Input::Began,
        Input::Answered,
        Input::List(true),
        Input::Wrote(here()),
        Input::TryAgain(here()),
    ] {
        world.hear(input);
        world.people_are_known();
        assert_eq!(world.says(), "over");
    }
    world.wait(Duration::from_secs(3600));
    assert_eq!(world.on, BTreeSet::new());
}

/// It is asked about at every single turn, and not remembered.
#[test]
fn the_fence_wins_over_everything_but_the_end() {
    let mut world = World::calm();
    world.fenced = true;
    world.turn();
    for input in [Input::Wrote(here()), Input::Paused, Input::Resumed] {
        world.hear(input);
        assert_eq!(world.says(), "fenced");
    }
    assert_eq!(world.on, BTreeSet::new());
    world.fenced = false;
    world.turn();
    // (The pause was an outage.)
    assert_eq!(world.says(), "down");
    world.hear(Input::Answered);
    world.people_are_known();
    assert!(world.is_on(&here()));
}

#[test]
fn an_older_look_never_clears_what_was_written_since() {
    let mut world = World::calm();
    world.hear(Input::Changed(here()));
    let [(number, rooms)] = &world.asked_what_waits()[..] else {
        panic!("one look");
    };
    assert_eq!(rooms, &[here()]);
    world.hear(Input::Wrote(here()));
    // It was empty when the look began.
    world.hear(Input::Waiting {
        number: *number,
        found: Some(BTreeMap::new()),
        still: vec![],
    });
    assert!(world.is_on(&here()));
    // So it is looked at once more.
    world.is_looked_up(Queue::Empty);
    assert!(!world.is_on(&here()));
}

#[test]
fn a_room_that_was_left_is_not_switched_on() {
    let mut world = World::calm();
    world.hear(Input::Changed(here()));
    world.hear(Input::Left(here()));
    assert!(!world.is_on(&here()));
    // Neither by a look from before, nor by a message that fails on its way, nor by the user's try,
    // which is answered in words.
    for (number, rooms) in world.asked_what_waits() {
        world.hear(Input::Waiting {
            number,
            found: Some(rooms.into_iter().map(|id| (id, Queue::Ready)).collect()),
            still: vec![],
        });
    }
    assert_eq!(
        world.says(),
        "people",
        "as in any room that nobody wrote in"
    );
    assert_eq!(world.asked, []);
    world.hear(Input::Failed(here()));
    world.hear(Input::TryAgain(here()));
    assert!(!world.is_on(&here()));
    assert_eq!(world.asked_for_devices(), [], "nothing waits there");
    // The look leaves out the rooms that the user is not in.
    world.is_looked_up(Queue::Empty);
    assert!(!world.is_on(&here()));
    // Joined again.
    world.hear(Input::Wrote(here()));
    world.people_are_known();
    assert!(world.is_on(&here()));
}

/// The look at the start asks for every room. What it says of this one is from before.
#[test]
fn a_room_that_was_left_during_the_first_look_does_not_come_back() {
    let mut world = World::new();
    world.hear(Input::Began);
    let (number, _) = world.asked_what_waits().remove(0);
    world.hear(Input::Wrote(here()));
    world.hear(Input::Left(here()));
    world.hear(Input::Waiting {
        number,
        found: Some(BTreeMap::from([(here(), Queue::Ready)])),
        still: vec![],
    });
    assert!(world.rules.rooms.is_empty());
    // And no answer comes twice.
    world.hear(Input::Waiting {
        number,
        found: Some(BTreeMap::from([(here(), Queue::Ready)])),
        still: vec![],
    });
    assert!(world.rules.rooms.is_empty());
}

#[test]
fn nothing_goes_behind_a_message_that_was_refused() {
    let mut world = World::calm();
    world.hear(Input::Refused(here()));
    assert!(!world.is_on(&here()));
    world.hear(Input::Wrote(here()));
    assert_eq!(world.says(), "blocked");
    // The store may not have noted that it was refused, and would say that it can go. So nobody
    // looks, whatever time goes by.
    world.wait(seconds(3600));
    assert_eq!(world.asked, []);
    // The user has something done about it. Only the look says whether that was the one in front.
    world.hear(Input::TryAgain(here()));
    assert_eq!(world.says(), "blocked");
    world.is_looked_up(Queue::Ready);
    assert!(world.is_on(&here()));
}

#[test]
fn a_room_where_nothing_waits_is_forgotten() {
    let mut world = World::calm();
    world.is_sent();
    let is_known = |world: &World| world.rules.rooms.contains_key(&here());
    assert!(is_known(&world), "its people would be asked for again");
    world.hear(Input::NetworkGone);
    world.hear(Input::Answered);
    assert!(!is_known(&world));

    // A failure is remembered for as long as the next one would be longer for it.
    world.hear(Input::Wrote(here()));
    world.people_are_known();
    world.hear(Input::Failed(here()));
    world.is_looked_up(Queue::Empty);
    world.hear(Input::NetworkGone);
    world.hear(Input::Answered);
    assert!(is_known(&world));
    world.now += Duration::from_secs(120);
    world.turn();
    assert!(!is_known(&world));
}

#[test]
fn a_room_that_was_left_is_forgotten_at_once() {
    let mut world = World::calm();
    world.hear(Input::Failed(here()));
    world.is_looked_up(Queue::Ready);
    world.hear(Input::Left(here()));
    assert!(world.rules.rooms.is_empty());
}

#[test]
fn nothing_grows_with_the_rooms_that_a_server_names() {
    let mut world = World::calm();
    for number in 0..100 {
        let room = OwnedRoomId::try_from(format!("!{number}:localhost")).unwrap();
        world.hear(Input::Left(room.clone()));
        world.hear(Input::Devices {
            number: world.rules.session.outage,
            rooms: vec![room.clone()],
            answer: Devices::Known,
        });
        world.hear(Input::Members {
            number: world.rules.session.list_no,
            rooms: vec![room],
        });
    }
    assert_eq!(world.rules.rooms.len(), 1);
}

#[test]
fn an_empty_room_that_a_look_names_is_not_taken_in() {
    let mut world = World::new();
    world.hear(Input::Began);
    let (number, _) = world.asked_what_waits().remove(0);
    let look = Input::Waiting {
        number,
        found: Some(BTreeMap::from([(there(), Queue::Empty)])),
        still: vec![],
    };
    world.rules.hear(look, world.now);
    assert!(world.rules.rooms.is_empty());
}
