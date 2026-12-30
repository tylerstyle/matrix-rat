//! What is asked, when, and which answers count.

use super::*;

impl World {
    /// The questions about members that nobody has answered yet: whether each is a blind one.
    fn asked_for_blindly(&self) -> Vec<bool> {
        let looks = self.asked.iter().filter_map(|asked| match asked {
            Question::Members { blind, .. } => Some(*blind),
            _ => None,
        });
        looks.collect()
    }

    fn asks_for_devices(&self) -> bool {
        let is_one = |asked: &Question| matches!(asked, Question::Devices { .. });
        self.asked.iter().any(is_one)
    }
}

/// A room where the user writes, after an outage, and where the question for devices is under way.
fn after_an_outage() -> World {
    let mut world = World::calm();
    world.hear(Input::NetworkGone);
    world.hear(Input::Answered);
    world.members_were_looked_at();
    assert_eq!(world.says(), "people");
    world
}

/// An answer that comes at a bad moment is no reason to go on.
#[test]
fn an_answer_switches_nothing_on_that_is_held_by_something_else() {
    let holds: [(&str, Step); 4] = [
        ("fenced", |world| world.fenced = true),
        ("over", |world| world.rules.session.over = true),
        ("paused", |world| {
            world.rules.hear(Input::Paused, world.now);
        }),
        ("down", |world| {
            world.rules.hear(Input::NetworkGone, world.now);
        }),
    ];
    for (says, comes) in holds {
        let mut world = after_an_outage();
        comes(&mut world);
        world.devices_are_known();
        assert_eq!(world.says(), says);
        assert_eq!(world.on, BTreeSet::new(), "{says}");
    }
}

#[test]
fn an_answer_does_not_end_the_pause_after_a_failure() {
    let mut world = after_an_outage();
    // (It was on its way when the room was switched off.)
    world.hear(Input::Failed(here()));
    world.devices_are_known();
    assert_eq!(world.says(), "failed");
}

/// Two questions about the same room, of two outages: the room waits for the second.
#[test]
fn the_answer_to_an_older_question_does_not_count_for_a_newer_one() {
    let mut world = after_an_outage();
    let older = world.asked_for_devices();
    world.hear(Input::NetworkGone);
    world.hear(Input::Answered);
    world.members_were_looked_at();
    let newer = world.asked_for_devices();
    assert!(newer[0].0 > older[0].0);
    let answer = |questions: Vec<(u64, Vec<OwnedRoomId>)>| {
        let (number, rooms) = questions.into_iter().next().unwrap();
        Input::Devices {
            number,
            rooms,
            answer: Devices::Known,
        }
    };
    world.hear(answer(older));
    assert_eq!(world.says(), "people");
    world.hear(answer(newer));
    assert!(world.is_on(&here()));
}

/// The sync's answers, a start that is over, a list that is fresh: none of them is the answer that
/// the room waits for.
#[test]
fn no_other_good_news_let_a_room_go_that_waits_for_its_people() {
    let mut world = after_an_outage();
    for input in [
        Input::Answered,
        Input::Began,
        Input::List(true),
        Input::Resumed,
        Input::Wrote(here()),
    ] {
        world.hear(input);
        assert_eq!(world.says(), "people");
    }
    assert_eq!(world.asked_for_devices().len(), 1, "asked once");
}

#[test]
fn of_two_questions_without_an_answer_the_later_one_counts() {
    let mut world = after_an_outage();
    let number = world.rules.session.outage;
    for (number, silent) in [(number, number), (number - 1, number)] {
        world.hear(Input::Devices {
            number,
            rooms: vec![here()],
            answer: Devices::Silent,
        });
        assert_eq!(world.rules.session.silent, silent);
    }
}

#[test]
fn an_older_answer_takes_nothing_back() {
    let mut world = after_an_outage();
    let number = world.rules.session.outage;
    world.devices_are_known();
    assert!(world.is_on(&here()));
    world.hear(Input::Devices {
        number: number - 1,
        rooms: vec![here()],
        answer: Devices::Known,
    });
    assert!(world.is_on(&here()));
}

/// The server did not answer while the sync was down. When it is back, by whatever way, it has a
/// new chance, or the first message after the outage would go to the old devices only.
#[test]
fn a_question_without_an_answer_in_an_outage_is_asked_again_after_it() {
    let mut world = World::calm();
    world.is_sent();
    world.hear(Input::Restarts);
    world.wait(seconds(11));
    world.hear(Input::Wrote(here()));
    world.members_were_looked_at();
    world.devices_are(Devices::Silent);
    assert!(world.is_on(&here()), "it goes without");
    world.is_sent();
    // No "began" was heard: the old sync has come back by itself.
    world.hear(Input::Answered);
    world.hear(Input::List(true));
    world.hear(Input::Wrote(here()));
    assert_eq!(world.says(), "people");
    assert_eq!(world.asked_for_devices().len(), 1);
}

/// What goes out past the queues asks the same server, and tells of it.
#[test]
fn a_server_that_was_silent_when_somebody_else_asked_is_not_waited_for() {
    let mut world = World::calm();
    world.is_sent();
    world.hear(Input::NetworkGone);
    world.hear(Input::Answered);
    world.hear(Input::Devices {
        number: world.rules.session.outage,
        rooms: vec![there()],
        answer: Devices::Silent,
    });
    world.hear(Input::Wrote(here()));
    assert_eq!(world.asked_for_devices(), []);
    world.members_were_looked_at();
    assert!(world.is_on(&here()));
}

/// One room has used up the time for its question when the user writes in another.
#[test]
fn a_room_is_not_forgotten_when_the_time_of_another_is_up() {
    let mut world = after_an_outage();
    world.wait(seconds(3));
    world.hear(Input::Wrote(there()));
    let rooms: Vec<_> = world
        .asked_for_devices()
        .into_iter()
        .map(|(_, rooms)| rooms)
        .collect();
    assert_eq!(rooms, [[here()], [there()]]);
    world.hear(Input::Devices {
        number: world.rules.session.outage,
        rooms: vec![here()],
        answer: Devices::Known,
    });
    assert!(world.is_on(&here()));
    world.wait(seconds(2));
    assert!(!world.is_on(&there()));
}

#[test]
fn an_answer_of_the_sync_before_does_not_end_the_outage() {
    let mut world = World::calm();
    world.hear(Input::Restarts);
    world.hear(Input::Answered);
    world.hear(Input::List(true));
    assert_eq!(world.says(), "down");
    world.hear(Input::Began);
    world.hear(Input::List(true));
    world.hear(Input::Answered);
    assert_eq!(world.says(), "people");
}

/// The start may hang, or be cut short.
#[test]
fn without_a_word_of_the_new_sync_any_answer_counts_after_a_while() {
    let mut world = World::calm();
    world.hear(Input::Restarts);
    world.wait(seconds(10) - 2 * MOMENT);
    let number = world.rules.session.outage;
    world.hear(Input::Answered);
    assert_eq!(world.rules.session.outage, number);
    world.hear(Input::Answered);
    assert_eq!(world.rules.session.outage, number + 1);
}

/// The first message long after an outage, in a room that nobody has written in since: the server
/// may still not have said who logged in meanwhile.
#[test]
fn a_room_is_asked_about_with_its_first_message_after_an_outage_however_late_that_is() {
    let mut world = World::calm();
    world.is_sent();
    world.hear(Input::NetworkGone);
    world.hear(Input::Answered);
    world.wait(seconds(3600));
    world.hear(Input::Wrote(here()));
    assert_eq!(world.says(), "people");
    world.people_are_known();
    world.is_sent();
    // And not with the next one.
    world.hear(Input::Wrote(here()));
    assert!(world.is_on(&here()));
    assert_eq!(world.asked, []);
}

/// Four seconds from the question on, and not from the end of the outage.
#[test]
fn the_time_for_the_devices_begins_with_the_question() {
    let mut world = World::calm();
    world.hear(Input::Restarts);
    world.hear(Input::Began);
    world.hear(Input::Answered);
    // The list takes longer than that.
    world.wait(seconds(6));
    assert!(world.asked_for_devices().is_empty(), "not yet");
    world.hear(Input::List(true));
    assert_eq!(world.asked_for_devices().len(), 1);
    world.wait(ANSWER - MOMENT);
    assert_eq!(world.says(), "people");
    world.wait(MOMENT);
    assert!(world.is_on(&here()), "it goes without an answer");
}

/// The server has not answered in time: the others need not find that out once more.
#[test]
fn after_a_question_without_an_answer_nobody_else_is_asked_for_in_that_outage() {
    let mut world = after_an_outage();
    world.wait(ANSWER);
    assert!(world.is_on(&here()));
    world.hear(Input::Wrote(there()));
    world.members_were_looked_at();
    assert!(world.is_on(&there()));
    world.hear(Input::NetworkGone);
    world.hear(Input::Answered);
    assert_eq!(world.says(), "people");
}

/// Asked again at once it would fail again at once, and again.
#[test]
fn a_question_that_did_not_get_out_is_asked_again_only_with_the_next_message() {
    let mut world = after_an_outage();
    world.devices_are(Devices::NoNetwork);
    world.wait(ANSWER / 2);
    assert_eq!(world.says(), "people");
    assert_eq!(world.asked, []);
    world.wait(ANSWER / 2);
    assert!(world.is_on(&here()));
    world.is_sent();
    world.hear(Input::Wrote(here()));
    assert_eq!(world.says(), "people", "nobody knows of its devices yet");
}

#[test]
fn a_question_that_did_not_get_out_is_asked_again_after_the_outage() {
    let mut world = after_an_outage();
    world.devices_are(Devices::NoNetwork);
    world.hear(Input::NetworkGone);
    world.hear(Input::Answered);
    assert_eq!(world.asked_for_devices().len(), 1);
}

/// Its answer is not kept, so the devices are not known, and it is not the server's fault. Nobody asks
/// before the fence is down.
#[test]
fn a_question_that_the_write_fence_cut_short_is_asked_again_once_it_is_down() {
    for up_for in [Duration::ZERO, ANSWER * 2] {
        let mut world = after_an_outage();
        let (number, rooms) = world.asked_for_devices().remove(0);
        world.fenced = !up_for.is_zero();
        world.hear(Input::Devices {
            number,
            rooms: rooms.clone(),
            answer: Devices::Fenced,
        });
        if world.fenced {
            world.wait(up_for);
            assert_eq!(world.asked, []);
            world.fenced = false;
            world.turn();
        }
        assert_eq!(world.says(), "people");
        assert_eq!(world.asked_for_devices(), [(number, rooms)]);
        assert!(world.rules.session.waits_for_devices());
    }
}

/// Whoever has asked may say so long after the time of the question: a frozen page does nothing, and
/// looks at no clock either. The owner has heard of the fence before that, or hears of it once it is
/// down again.
#[test]
fn a_question_from_before_the_page_was_frozen_is_asked_again_however_long_that_was() {
    for is_heard in [true, false] {
        for comes_late in [Duration::ZERO, ANSWER * 2] {
            let mut world = after_an_outage();
            let (number, rooms) = world.asked_for_devices().remove(0);
            world.fenced = true;
            if is_heard {
                world.turn();
            }
            world.now += ANSWER * 2;
            if !is_heard {
                world.turn();
            }
            world.fenced = false;
            world.turn();
            // The next question would be lost to the answer of this one.
            world.wait(comes_late);
            assert_eq!(world.asked, []);
            assert_eq!(world.says(), "people");
            world.hear(Input::Devices {
                number,
                rooms: rooms.clone(),
                answer: Devices::Fenced,
            });
            assert!(world.rules.session.waits_for_devices());
            assert_eq!(world.says(), "people");
            assert_eq!(world.asked_for_devices(), [(number, rooms)]);
            world.wait(ANSWER);
            assert_eq!(world.says(), "goes", "it has a time of its own");
        }
    }
}

/// The answer says so after the time of the question, and nobody has heard of the fence before that.
#[test]
fn a_question_that_was_cut_short_is_no_silence_however_late_that_is_heard() {
    for late in [Duration::ZERO, ANSWER, ANSWER * 2] {
        let mut world = after_an_outage();
        let (number, rooms) = world.asked_for_devices().remove(0);
        world.now += late;
        world.hear(Input::Devices {
            number,
            rooms: rooms.clone(),
            answer: Devices::Fenced,
        });
        assert!(world.rules.session.waits_for_devices(), "{late:?}");
        assert_eq!(world.says(), "people");
        assert_eq!(world.asked_for_devices(), [(number, rooms)]);
        world.wait(ANSWER);
        assert_eq!(world.says(), "goes", "the next one has a time of its own");
    }
}

/// It had been told before the fence went up, and nobody says it a second time. The network may be back
/// by the time that the page goes on.
#[test]
fn a_question_that_did_not_get_out_is_asked_again_after_the_fence() {
    for is_told_first in [true, false] {
        let mut world = after_an_outage();
        let (number, rooms) = world.asked_for_devices().remove(0);
        let answer = Input::Devices {
            number,
            rooms: rooms.clone(),
            answer: Devices::NoNetwork,
        };
        if is_told_first {
            world.hear(answer.clone());
            assert_eq!(world.asked, []);
        }
        world.fenced = true;
        world.turn();
        world.fenced = false;
        if is_told_first {
            world.turn();
        } else {
            world.hear(answer);
        }
        assert_eq!(world.asked_for_devices(), [(number, rooms)]);
    }
}

/// One room may have been answered by then.
#[test]
fn a_question_that_was_cut_short_takes_back_no_answer() {
    let mut world = after_an_outage();
    let (number, rooms) = world.asked_for_devices().remove(0);
    for answer in [Devices::Known, Devices::Fenced] {
        world.hear(Input::Devices {
            number,
            rooms: rooms.clone(),
            answer,
        });
        assert!(world.is_on(&here()), "{answer:?}");
    }
}

/// A thousand people are asked for at once, and no more.
#[test]
fn a_room_that_was_left_out_goes_on_without_an_answer() {
    let mut world = after_an_outage();
    world.devices_are(Devices::LeftOut);
    assert!(world.is_on(&here()));
    world.is_sent();
    world.hear(Input::Wrote(here()));
    assert_eq!(world.says(), "people");
}

/// No sync tells of either then. But to have the members asked for costs everybody new keys, so once
/// has to do for them.
#[test]
fn in_an_outage_every_message_has_the_devices_asked_for_and_the_first_the_members() {
    let mut world = World::calm();
    world.is_sent();
    world.hear(Input::Restarts);
    world.wait(seconds(10));
    for message in 0..3 {
        world.hear(Input::Wrote(here()));
        assert_eq!(world.says(), "people");
        assert_eq!(
            world.asked_for_blindly(),
            vec![true; usize::from(message == 0)]
        );
        assert!(world.asks_for_devices());
        world.people_are_known();
        world.is_sent();
    }
    // After it both are out of date.
    world.hear(Input::Began);
    world.hear(Input::Answered);
    world.hear(Input::List(true));
    world.hear(Input::Wrote(here()));
    assert_eq!(world.asked_for_blindly(), [false]);
    assert!(world.asks_for_devices());
}

/// With the sync down it has both to be asked, and no time to ask one after the other.
#[test]
fn a_room_that_goes_off_has_everything_asked_for_at_once() {
    let mut world = World::calm();
    world.hear(Input::NoAnswer);
    world.people_are_known();
    assert!(world.is_on(&here()));
    world.hear(Input::MembersUnsure);
    assert!(!world.is_on(&here()));
    assert_eq!(world.asked_for_members().len(), 1);
    assert_eq!(world.asked_for_devices().len(), 1);
}

#[test]
fn members_are_looked_at_again_once_the_list_is_old_or_news_of_them_were_lost() {
    for (input, says) in [
        (Input::MembersUnsure, "people"),
        (Input::List(false), "list"),
    ] {
        let mut world = World::calm();
        world.hear(input);
        assert_eq!(world.says(), says);
        world.hear(Input::List(true));
        assert_eq!(world.asked_for_members().len(), 1);
        assert!(world.asked_for_devices().is_empty());
        assert_eq!(world.says(), "people");
    }
}

/// While nobody tells who comes, it proves nothing that the number of members is the same.
#[test]
fn the_members_are_looked_at_blindly_while_nobody_tells_of_them() {
    for (inputs, blind) in [
        (vec![Input::MembersUnsure], false),
        (vec![Input::NoAnswer], true),
        (vec![Input::NetworkGone], true),
        (vec![Input::Slept], true),
        (vec![Input::List(false)], true),
        (vec![Input::NetworkGone, Input::Answered], false),
        (vec![Input::Paused, Input::Resumed], true),
        (vec![Input::Paused, Input::Resumed, Input::Answered], false),
    ] {
        let mut world = World::calm();
        for input in inputs {
            world.hear(input);
        }
        world.wait(LIST_PATIENCE);
        assert_eq!(world.asked_for_blindly(), [blind]);
    }
}

/// It has no answer then. Nobody waits for the rest of its time as the app goes on.
#[test]
fn a_look_that_a_pause_has_cut_short_is_had_again_as_soon_as_it_is_over() {
    let mut world = World::calm();
    world.hear(Input::MembersUnsure);
    let before = world.asked_for_members();
    world.hear(Input::Paused);
    world.hear(Input::Resumed);
    world.hear(Input::Answered);
    let again = world.asked_for_members();
    assert!(again.len() == 1 && again[0].0 > before[0].0);
    assert_eq!(again[0].1, [here()]);
}

/// The news were lost while the members were looked at.
#[test]
fn a_look_at_the_members_from_before_does_not_count() {
    let mut world = World::calm();
    world.hear(Input::MembersUnsure);
    let looks = world.asked_for_members();
    world.hear(Input::MembersUnsure);
    for (number, rooms) in looks {
        world.hear(Input::Members { number, rooms });
    }
    assert_eq!(world.says(), "people");
    world.members_were_looked_at();
    assert!(world.is_on(&here()));
}

#[test]
fn the_first_question_is_what_waits_from_before() {
    let mut world = World::new();
    world.turn();
    let [
        Question::Waiting {
            number,
            everywhere: true,
            ..
        },
    ] = world.asked[..]
    else {
        panic!("{:?}", world.asked);
    };
    world.hear(Input::Waiting {
        number,
        found: Some(BTreeMap::from([
            (here(), Queue::Ready),
            (there(), Queue::Blocked),
        ])),
        still: vec![],
    });
    world.hear(Input::Answered);
    world.hear(Input::List(true));
    world.people_are_known();
    assert_eq!(world.on, BTreeSet::from([here()]));
}

#[test]
fn after_lost_news_every_room_is_asked_about() {
    let mut world = World::calm();
    world.hear(Input::Refused(there()));
    world.asked.clear();
    world.hear(Input::NewsLost);
    let [
        Question::Waiting {
            rooms,
            on,
            everywhere: true,
            ..
        },
    ] = &world.asked[..]
    else {
        panic!("{:?}", world.asked);
    };
    assert_eq!(rooms, &[here(), there()]);
    assert_eq!(on, &[here()]);
}

/// The SDK has switched it off because a message failed, and the news of that were lost.
#[test]
fn a_room_that_stands_still_in_the_sdk_waits_for_the_longest_pause() {
    let mut world = World::calm();
    world.hear(Input::NewsLost);
    let (number, rooms) = world.asked_what_waits().remove(0);
    world.hear(Input::Waiting {
        number,
        found: Some(rooms.into_iter().map(|id| (id, Queue::Ready)).collect()),
        still: vec![here()],
    });
    assert_eq!(world.says(), "failed");
    assert!(!world.is_on(&here()));
    world.wait(seconds(59));
    world.hear(Input::Answered);
    assert_eq!(world.says(), "failed");
    world.wait(seconds(1));
    assert!(world.is_on(&here()));
}

/// The SDK does not always say so when it switches a room off.
#[test]
fn a_room_that_is_on_is_looked_at_every_minute() {
    let mut world = World::calm();
    world.wait(LOOK - MOMENT);
    assert_eq!(world.asked, []);
    world.wait(MOMENT);
    world.is_looked_up(Queue::Ready);
    assert_eq!(world.asked, []);
    world.wait(LOOK);
    let (number, _) = world.asked_what_waits().remove(0);
    // It is off by the time this comes, and on again: that says nothing about now.
    world.hear(Input::MembersUnsure);
    world.people_are_known();
    assert!(world.is_on(&here()));
    world.hear(Input::Waiting {
        number,
        found: Some(BTreeMap::from([(here(), Queue::Ready)])),
        still: vec![here()],
    });
    assert!(world.is_on(&here()));
}

#[test]
fn a_store_that_cannot_be_read_is_asked_again_after_a_minute() {
    let mut world = World::calm();
    world.hear(Input::Changed(here()));
    let (number, _) = world.asked_what_waits().remove(0);
    let look = |found| Input::Waiting {
        number,
        found,
        still: vec![],
    };
    world.hear(look(None));
    assert!(world.is_on(&here()), "nothing says that it is empty");
    world.wait(LOOK - MOMENT);
    assert_eq!(world.asked, []);
    world.wait(MOMENT);
    world.is_looked_up(Queue::Ready);
    assert_eq!(world.asked, []);
    // Too late.
    world.hear(look(Some(BTreeMap::new())));
    assert!(world.is_on(&here()));
}

/// The look for one room came to nothing, and was then no longer needed. Meanwhile another room was
/// on for a minute.
#[test]
fn somebody_is_woken_for_a_look_that_had_to_wait() {
    let mut world = World::calm();
    world.wait(LOOK / 2);
    world.hear(Input::Changed(there()));
    let (number, _) = world.asked_what_waits().remove(0);
    world.hear(Input::Waiting {
        number,
        found: None,
        still: vec![],
    });
    world.hear(Input::Refused(there()));
    world.wait(LOOK / 2 + seconds(1));
    assert_eq!(world.asked, []);
    let next = world.next().expect("a moment");
    world.wait(next - world.now);
    let looks = world.asked_what_waits();
    assert_eq!(looks.len(), 1);
    assert_eq!(looks[0].1, [here()]);
}

#[test]
fn nobody_is_asked_while_all_is_held() {
    let mut world = World::calm();
    world.hear(Input::Paused);
    world.hear(Input::Changed(here()));
    world.fenced = true;
    world.hear(Input::Resumed);
    world.hear(Input::MembersUnsure);
    world.hear(Input::NewsLost);
    assert_eq!(world.asked, []);
    world.fenced = false;
    world.turn();
    assert!(!world.asked.is_empty());
}

/// Each time costs everybody in the room new keys. In an outage the list may get out of date and up
/// to date again, and that is no reason: nobody has heard anything since.
#[test]
fn in_one_outage_the_members_are_asked_for_once_whatever_the_list_does() {
    let mut world = World::calm();
    world.hear(Input::NoAnswer);
    let mut blind = world.asked_for_blindly();
    world.people_are_known();
    world.is_sent();
    world.hear(Input::NetworkGone);
    for input in [Input::List(false), Input::List(true)] {
        world.hear(input);
        world.wait(LIST_PATIENCE);
        world.hear(Input::Wrote(here()));
        assert!(world.asks_for_devices());
        blind.extend(world.asked_for_blindly());
        world.people_are_known();
        world.is_sent();
    }
    assert_eq!(blind, [true]);
    world.hear(Input::Answered);
    world.hear(Input::Wrote(here()));
    assert_eq!(world.asked_for_blindly(), [false]);
}

/// The sync was stopped meanwhile. What the list says is from before the pause.
#[test]
fn after_a_pause_the_rooms_wait_as_after_any_other_outage() {
    for before in [None, Some(Input::Restarts)] {
        let mut world = World::calm();
        if let Some(before) = before {
            world.hear(before);
            world.wait(seconds(30));
        }
        world.hear(Input::Paused);
        world.wait(seconds(60));
        world.asked.clear();
        world.hear(Input::Resumed);
        assert_eq!(world.says(), "down");
        world.wait(LIST_PATIENCE - MOMENT);
        assert_eq!(world.says(), "down");
        world.wait(MOMENT);
        assert_eq!(world.says(), "people");
        assert_eq!(world.asked_for_blindly(), [true]);
    }
}

#[test]
fn a_pause_that_never_was_has_no_end() {
    let mut world = World::calm();
    world.hear(Input::Resumed);
    assert_eq!(world.says(), "goes");
}

/// A big account, and a store that has a lot to write at the moment.
#[test]
fn a_look_into_the_queues_counts_however_long_it_takes() {
    let mut world = World::new();
    world.hear(Input::Began);
    world.hear(Input::Answered);
    world.hear(Input::List(true));
    let (number, _) = world.asked_what_waits().remove(0);
    world.wait(seconds(300));
    assert_eq!(world.asked_what_waits(), [], "one after the other");
    world.hear(Input::Waiting {
        number,
        found: Some(BTreeMap::from([(here(), Queue::Ready)])),
        still: vec![],
    });
    world.people_are_known();
    assert!(world.is_on(&here()));
}

/// The first look is still under way when news are lost. What it says of a room that nobody knew
/// until then may be out of date: here the message that was refused has been thrown away since.
#[test]
fn a_room_that_only_an_older_look_knows_of_is_looked_at_again() {
    let mut world = World::new();
    world.hear(Input::Began);
    world.hear(Input::Answered);
    world.hear(Input::List(true));
    for (queue, asked) in [(Queue::Blocked, vec![]), (Queue::Ready, vec![here()])] {
        let (number, rooms) = world.asked_what_waits().remove(0);
        assert_eq!(rooms, asked);
        if queue == Queue::Blocked {
            world.hear(Input::NewsLost);
        }
        world.hear(Input::Waiting {
            number,
            found: Some(BTreeMap::from([(here(), queue)])),
            still: vec![],
        });
    }
    world.people_are_known();
    assert!(world.is_on(&here()));
}

#[test]
fn a_room_that_stands_still_with_nothing_that_could_go_has_no_pause() {
    for (queue, says) in [(Queue::Empty, "empty"), (Queue::Blocked, "blocked")] {
        let mut world = World::calm();
        world.hear(Input::NewsLost);
        let (number, _) = world.asked_what_waits().remove(0);
        world.hear(Input::Waiting {
            number,
            found: Some(BTreeMap::from([(here(), queue)])),
            still: vec![here()],
        });
        assert_eq!(world.says(), says);
        assert!(!world.is_on(&here()));
    }
}

/// The user has thrown the message away meanwhile.
#[test]
fn a_question_has_its_end_also_where_nothing_waits_any_more() {
    let mut world = World::calm();
    world.hear(Input::MembersUnsure);
    let asked = world.now;
    world.hear(Input::Changed(here()));
    world.is_looked_up(Queue::Empty);
    assert_eq!(world.next(), Some(asked + ANSWER));
}

/// The rooms where something waits from before the start are not known yet.
#[test]
fn a_first_look_that_came_to_nothing_is_had_again_for_every_room() {
    let mut world = World::new();
    world.hear(Input::Began);
    let (number, _) = world.asked_what_waits().remove(0);
    world.hear(Input::Waiting {
        number,
        found: None,
        still: vec![],
    });
    world.wait(LOOK);
    let is_for_all =
        |asked: &Question| matches!(asked, Question::Waiting { everywhere, .. } if *everywhere);
    assert!(world.asked.iter().any(is_for_all));
}

impl World {
    /// The user throws away what waits in the room.
    fn is_thrown_away(&mut self) {
        self.hear(Input::Changed(here()));
        self.is_looked_up(Queue::Empty);
    }
}

/// What was asked for is asked for this message. Where it never goes, that is not to be taken for an
/// answer to the next one, which may be written hours later.
#[test]
fn a_question_without_an_answer_does_not_count_for_a_message_after_the_one_that_was_thrown_away() {
    let mut world = World::calm();
    world.hear(Input::NetworkGone);
    world.wait(LIST_PATIENCE);
    assert_eq!(world.asked_for_members().len(), 1);
    world.is_thrown_away();
    assert!(world.rules.rooms.contains_key(&here()), "it is asked about");
    world.wait(ANSWER);
    assert!(world.rules.rooms.is_empty());
    world.hear(Input::Wrote(here()));
    assert_eq!(world.says(), "people");
    assert_eq!(world.asked_for_members().len(), 1);
}

#[test]
fn a_room_that_was_left_out_is_asked_for_again_if_its_message_never_went() {
    let ways: [(Step, Step); 2] = [
        (
            |world| world.is_thrown_away(),
            |world| world.hear(Input::Wrote(here())),
        ),
        (
            |world| world.hear(Input::Refused(here())),
            |world| {
                world.hear(Input::TryAgain(here()));
                world.is_looked_up(Queue::Ready);
            },
        ),
    ];
    for (stops, goes_on) in ways {
        let mut world = World::calm();
        world.hear(Input::NetworkGone);
        world.hear(Input::Answered);
        world.devices_are(Devices::LeftOut);
        assert_eq!(world.says(), "people");
        stops(&mut world);
        world.members_were_looked_at();
        goes_on(&mut world);
        assert_eq!(world.says(), "people");
        assert!(world.asks_for_devices());
    }
}

/// Nobody tells of a new device meanwhile.
#[test]
fn without_the_sync_devices_do_not_count_for_a_message_after_the_one_that_was_thrown_away() {
    let mut world = World::calm();
    world.hear(Input::NoAnswer);
    world.devices_are_known();
    world.is_thrown_away();
    world.members_were_looked_at();
    world.wait(seconds(60));
    world.hear(Input::Wrote(here()));
    assert_eq!(world.says(), "people");
    assert!(world.asks_for_devices());
    assert_eq!(world.asked_for_members(), [], "once in an outage has to do");
}

/// The fence comes up at the very moment when the room would have gone on.
#[test]
fn a_question_without_an_answer_does_not_count_after_the_fence() {
    let mut world = World::calm();
    world.hear(Input::MembersUnsure);
    assert_eq!(world.asked_for_members().len(), 1);
    world.now += ANSWER;
    world.fenced = true;
    world.turn();
    world.now += seconds(60);
    world.fenced = false;
    world.turn();
    assert_eq!(world.says(), "people");
    assert_eq!(world.asked_for_members().len(), 1);
}

/// It would be asked for again and again until the members were looked at.
#[test]
fn a_room_that_was_left_out_is_asked_for_only_once_while_it_waits_for_its_members() {
    let mut world = World::calm();
    world.hear(Input::NetworkGone);
    world.hear(Input::Answered);
    world.devices_are(Devices::LeftOut);
    for _ in 0..3 {
        world.wait(seconds(1));
        world.hear(Input::Wrote(here()));
        assert_eq!(world.says(), "people");
        assert_eq!(world.asked_for_devices(), []);
    }
    world.members_were_looked_at();
    assert!(world.is_on(&here()));
}

/// Nobody had a turn between the end of the question and the message.
#[test]
fn a_message_at_the_moment_when_the_time_of_an_older_question_is_up_has_one_of_its_own() {
    let mut world = World::calm();
    world.hear(Input::MembersUnsure);
    let asked = world.now;
    assert_eq!(world.asked_for_members().len(), 1);
    world.is_thrown_away();
    world.now = asked + ANSWER;
    world.hear_at_once(Input::Wrote(here()));
    assert_eq!(world.says(), "people");
    assert_eq!(world.asked_for_members().len(), 1);
}

/// The time of the question is up at the very moment when nothing waits for it any more.
#[test]
fn a_refusal_at_the_moment_when_the_time_of_the_question_is_up_leaves_no_answer_behind() {
    let mut world = World::calm();
    world.hear(Input::MembersUnsure);
    world.now += ANSWER;
    world.hear_at_once(Input::Refused(here()));
    assert!(matches!(world.hold(), Some(Hold::People { .. })));
}

#[test]
fn a_room_that_is_empty_at_the_moment_when_the_time_of_its_question_is_up_is_forgotten() {
    let mut world = World::calm();
    world.hear(Input::NetworkGone);
    world.wait(LIST_PATIENCE);
    let asked = world.now;
    assert!(world.asks_for_devices());
    world.hear(Input::Changed(here()));
    let (number, _) = world.asked_what_waits().remove(0);
    world.now = asked + ANSWER;
    world.hear_at_once(Input::Waiting {
        number,
        found: Some(BTreeMap::new()),
        still: vec![],
    });
    assert!(world.rules.rooms.is_empty());
    assert!(matches!(world.hold(), Some(Hold::People { .. })));
}
