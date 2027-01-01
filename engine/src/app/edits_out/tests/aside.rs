//! The changes of a message that the user deletes, where the deletion fails.

use super::*;

const ITS: usize = 1;

fn item() -> ItemRef {
    ItemRef::Event(format!("$e{ITS}"))
}

/// What is here of the message, and where, the one sent first at the front.
fn all_here(app: &App) -> Vec<(&'static str, String)> {
    let edits = &app.edits;
    let places = [
        ("out", &edits.out),
        ("noted", &edits.noted),
        ("kept", &edits.kept),
    ];
    let all = places.into_iter().flat_map(|(place, all)| {
        let of_it = all.values().filter(|change| change.item == item());
        of_it.map(move |change| (place, change.text.clone()))
    });
    all.collect()
}

#[derive(Clone, Copy, Debug)]
enum Back {
    /// The deletion never got into the send queue.
    WorkerSaysSo,
    /// The server refused it, and the user keeps the message.
    UserKeepsIt,
}

impl Back {
    fn happens(self, app: &mut App) {
        match self {
            Self::WorkerSaysSo => app.on_matrix(MatrixEvent::NotDeleted(item())),
            Self::UserKeepsIt => {
                let message = &mut app.rooms[0].messages[ITS];
                message.kind = MsgKind::Redacted;
                message.delete_error = Some("not allowed in this room".to_owned());
                app.delete_message(ITS);
            }
        }
    }
}

/// While the message is thought to be deleted, its change does not come into the message box, and no
/// question is asked for it.
#[test]
fn a_change_of_a_message_that_is_not_deleted_after_all_comes_back() {
    for back in [Back::WorkerSaysSo, Back::UserKeepsIt] {
        let (mut app, mut commands) = connected();
        let send = changes(&mut app, &mut commands, ITS, "better");
        not_sent(&mut app, send);
        app.delete_message(ITS);
        app.toast = None;
        assert!(!app.edits.any() && !app.edits.needs_room("!a"), "{back:?}");
        app.on_tick();
        assert_eq!(box_holds(&app), (ComposeMode::Normal, ""), "{back:?}");

        back.happens(&mut app);
        assert_eq!(kept(&app), ["better"], "{back:?}");
        app.on_tick();
        if matches!(back, Back::UserKeepsIt) {
            // It is shown as deleted for a moment longer, with its deletion refused or said to wait.
            for waits in [false, true] {
                let message = &mut app.rooms[0].messages[ITS];
                if waits {
                    message.delete_error = None;
                }
                message.waits.deletion = waits;
                app.on_tick();
                assert_eq!(box_holds(&app), (ComposeMode::Normal, ""));
                assert_eq!(toast(&app), "");
                assert_eq!(kept(&app), ["better"]);
            }
            app.rooms[0].messages[ITS] = message(ITS, true);
            app.on_tick();
        }
        assert_eq!(box_holds(&app), (ComposeMode::Edit(ITS), "better"));
    }
}

/// The same with the window that asks for a reason.
#[test]
fn a_change_comes_back_if_a_deletion_with_a_reason_fails() {
    let (mut app, mut commands) = connected();
    let send = changes(&mut app, &mut commands, ITS, "better");
    not_sent(&mut app, send);
    app.delete_for_a_reason("!a".to_owned(), item(), true, Some("wrong room".to_owned()));
    assert!(!app.edits.any());
    app.on_matrix(MatrixEvent::NotDeleted(item()));
    assert_eq!(kept(&app), ["better"]);
}

/// Two changes and an answer for each, in every order, and the user deletes the message somewhere in
/// between: as soon as it is there again, all is as if that had never been.
#[test]
fn what_is_answered_while_a_message_is_thought_to_be_deleted_counts() {
    let mut all = Vec::new();
    all_orders(2, &mut Vec::new(), &mut all);
    let goes = |steps: &[Step], away: Option<(usize, usize)>| {
        let (mut app, mut commands) = connected();
        let mut sent = Vec::new();
        for at in 0..=steps.len() {
            if away.is_some_and(|(from, _)| from == at) {
                app.delete_message(ITS);
                assert!(all_here(&app).is_empty());
            }
            if away.is_some_and(|(_, until)| until == at) {
                app.on_matrix(MatrixEvent::NotDeleted(item()));
            }
            match steps.get(at) {
                None => {}
                Some(Step::Changes) => {
                    let text = format!("change {}", sent.len());
                    sent.push(changes(&mut app, &mut commands, ITS, &text));
                }
                Some(Step::Answers(n, what)) => what.is_said(&mut app, sent[*n]),
            }
        }
        all_here(&app)
    };
    let mut tried = 0;
    for steps in all {
        let expected = goes(&steps, None);
        for from in 1..=steps.len() {
            // (A message that is thought to be deleted cannot be changed.)
            let away = steps[from..].iter();
            let away = away.take_while(|step| **step != Step::Changes).count();
            for until in from..=from + away {
                let what = format!("{steps:?}, deleted at {from}, there again at {until}");
                assert_eq!(goes(&steps, Some((from, until))), expected, "{what}");
                tried += 1;
            }
        }
    }
    assert!(tried > 300, "{tried}");
}

/// The changes that the worker is asked to look after, by their numbers.
fn asked_for(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
    let mut asked = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if let MatrixCmd::WatchEdits(edits) = command {
            asked.extend(edits.into_iter().map(|edit| edit.change));
        }
    }
    asked
}

/// It is in the store, and nobody has looked after it meanwhile.
#[test]
fn a_change_that_is_only_noted_is_asked_for_when_its_message_is_there_again() {
    let (mut app, mut commands) = connected();
    let send = changes(&mut app, &mut commands, ITS, "better");
    app.delete_message(ITS);
    is_noted(&mut app, send);
    assert!(asked_for(&mut commands).is_empty());
    app.on_matrix(MatrixEvent::NotDeleted(item()));
    assert_eq!(asked_for(&mut commands), [noted(send).change]);
    assert_eq!(all_here(&app), [("noted", "better".to_owned())]);
}

/// The others are watched as they were, and what is known of them would be lost if they were asked for
/// once more.
#[test]
fn only_the_changes_that_are_back_are_asked_for() {
    let (mut app, mut commands) = connected();
    let other = changes(&mut app, &mut commands, 2, "another");
    is_noted(&mut app, other);
    let send = changes(&mut app, &mut commands, ITS, "better");
    is_noted(&mut app, send);
    app.delete_message(ITS);
    assert!(asked_for(&mut commands).is_empty());
    app.on_matrix(MatrixEvent::NotDeleted(item()));
    assert_eq!(asked_for(&mut commands), [noted(send).change]);

    // Nothing is back here.
    app.on_matrix(MatrixEvent::NotDeleted(item()));
    assert!(asked_for(&mut commands).is_empty());
}

/// The change was noted when the message was deleted, and got into the send queue after that. There it
/// is refused, and the user throws it away: before it is known that the deletion fails, too, or after.
#[test]
fn a_change_that_the_user_threw_away_does_not_come_back_with_its_message() {
    let sent = |commands: &mut UnboundedReceiver<MatrixCmd>| {
        let mut sent = Vec::new();
        while let Ok(command) = commands.try_recv() {
            sent.push(match command {
                MatrixCmd::Discard { .. } => "discard",
                MatrixCmd::WatchEdits(_) => "look after a change",
                _ => "something else",
            });
        }
        sent
    };
    for deletion_failed in [true, false] {
        let (mut app, mut commands) = connected();
        let send = changes(&mut app, &mut commands, ITS, "better");
        is_noted(&mut app, send);
        app.delete_message(ITS);
        let message = &mut app.rooms[0].messages[ITS];
        message.kind = MsgKind::Redacted;
        message.edit_error = Some("too large".to_owned());
        if deletion_failed {
            message.delete_error = Some("not allowed in this room".to_owned());
        } else {
            message.waits.deletion = true;
        }
        sent(&mut commands);
        app.delete_message(ITS);
        assert_eq!(sent(&mut commands), ["discard"], "{deletion_failed}");
        if !deletion_failed {
            let message = &mut app.rooms[0].messages[ITS];
            message.edit_error = None;
            message.waits.deletion = false;
            message.delete_error = Some("not allowed in this room".to_owned());
            app.delete_message(ITS);
            assert_eq!(sent(&mut commands), ["discard"], "{deletion_failed}");
        }
        assert!(all_here(&app).is_empty(), "{deletion_failed}");
        assert!(!app.edits.needs_room("!a"), "{deletion_failed}");
    }
}

/// Of one that was not sent, the worker may still say something that it had said before. That changes
/// nothing, whether the message is thought to be deleted or not.
#[test]
fn a_late_word_takes_nothing_from_a_change_that_was_not_sent() {
    type IsSaid = fn(&mut App, u64);
    let words: [(&str, IsSaid); 2] = [
        ("noted", is_noted),
        ("queued", |app, send| {
            app.on_matrix(MatrixEvent::EditQueued(send));
        }),
    ];
    for (word, is_said) in words {
        for is_away in [false, true] {
            let (mut app, mut commands) = connected();
            let send = changes(&mut app, &mut commands, ITS, "better");
            if is_away {
                app.delete_message(ITS);
            }
            not_sent(&mut app, send);
            is_said(&mut app, send);
            app.on_matrix(MatrixEvent::NotDeleted(item()));
            let here = [("kept", "better".to_owned())];
            assert_eq!(all_here(&app), here, "{word}, {is_away}");
        }
    }
}

/// The old room left the list as nothing of the user's was on its way there any more. A change that is
/// back has to have a conversation to come back in.
#[test]
fn a_room_that_was_replaced_is_listed_again_for_a_change_that_is_back() {
    use crate::app::tests::summary;
    use crate::matrix::{RoomCategory, RoomSummary};
    use crate::replaced::Lineage;
    let listed = |id: &str, lineage: Lineage| RoomSummary {
        lineage,
        ..summary(id, id, RoomCategory::Room, 0)
    };
    let (mut app, mut commands) = connected();
    let send = changes(&mut app, &mut commands, ITS, "better");
    app.on_matrix(MatrixEvent::Rooms(vec![
        listed(
            "!a",
            Lineage {
                tombstoned: true,
                successor: Some("!new".to_owned()),
                ..Lineage::default()
            },
        ),
        listed(
            "!new",
            Lineage {
                predecessor: Some("!a".to_owned()),
                ..Lineage::default()
            },
        ),
        listed("!b", Lineage::default()),
    ]));
    let opens = |app: &mut App, id: &str| {
        let at = app.rooms.iter().position(|room| room.id == id);
        app.perform(Action::OpenRoom(at.expect("it is listed")));
        app.on_tick();
    };
    opens(&mut app, "!b");
    assert!(!app.is_left_out("!a"));
    opens(&mut app, "!a");
    app.rooms[app.active].messages = vec![message(0, false), message(1, true)];
    app.delete_message(ITS);
    opens(&mut app, "!b");
    assert!(app.is_left_out("!a"));

    not_sent(&mut app, send);
    app.on_matrix(MatrixEvent::NotDeleted(item()));
    assert_eq!(kept(&app), ["better"]);
    assert!(!app.is_left_out("!a"));
    assert!(app.rooms.iter().any(|room| room.id == "!a"));
    assert_eq!(app.rooms[app.active].id, "!b");
}

/// It has gone out, or its message has, by which it is known then.
#[test]
fn what_goes_out_meanwhile_is_followed() {
    let (mut app, mut commands) = connected();
    let send = changes(&mut app, &mut commands, ITS, "better");
    is_noted(&mut app, send);
    app.delete_message(ITS);
    app.on_matrix(went(send));
    app.on_matrix(MatrixEvent::NotDeleted(item()));
    assert!(all_here(&app).is_empty());

    let number = "n1".to_owned();
    app.rooms[0].messages[ITS].item = Some(ItemRef::Transaction(number.clone()));
    let send = changes(&mut app, &mut commands, ITS, "better");
    not_sent(&mut app, send);
    app.delete_message(ITS);
    let ItemRef::Event(event_id) = item() else {
        unreachable!()
    };
    app.on_matrix(MatrixEvent::MessageWent { number, event_id });
    app.on_matrix(MatrixEvent::NotDeleted(item()));
    assert_eq!(all_here(&app), [("kept", "better".to_owned())]);
}

/// The worker that had it is gone, and answers nothing.
#[test]
fn a_change_that_was_out_over_a_restart_is_kept_when_its_message_is_there_again() {
    for crashes in [true, false] {
        let (mut app, mut commands) = connected();
        let send = changes(&mut app, &mut commands, ITS, "better");
        app.delete_message(ITS);
        begins_anew(&mut app, crashes, LastWord::Nothing, send);
        app.on_matrix(MatrixEvent::NotDeleted(item()));
        assert_eq!(all_here(&app), [("kept", "better".to_owned())], "{crashes}");
    }
}

#[test]
fn no_more_than_the_last_ones_are_kept_of_deleted_messages_and_none_of_a_room_that_is_gone() {
    let (mut app, mut commands) = connected();
    app.rooms[0].messages = (0..30).map(|n| message(n, true)).collect();
    for index in 0..30 {
        changes(&mut app, &mut commands, index, "better");
        app.delete_message(index);
    }
    let all: Vec<_> = (0..30).map(|n| ItemRef::Event(format!("$e{n}"))).collect();
    let mut edits = std::mem::take(&mut app.edits);
    for item in &all[..25] {
        edits.is_not_deleted(item);
    }
    let first = edits.out.values().next().map(|change| change.item.clone());
    assert_eq!((edits.out.len(), first), (15, Some(all[10].clone())));

    edits.forget_room("!a");
    for item in &all[25..] {
        edits.is_not_deleted(item);
    }
    assert!(!edits.any());
}

/// Two changes of one message, and there is room for only one more: the later one counts.
#[test]
fn of_the_changes_of_one_message_the_oldest_goes_first() {
    let (mut app, mut commands) = connected();
    app.rooms[0].messages = (0..30).map(|n| message(n, true)).collect();
    let earlier = changes(&mut app, &mut commands, ITS, "better");
    is_noted(&mut app, earlier);
    changes(&mut app, &mut commands, ITS, "best");
    app.delete_message(ITS);
    for index in 2..21 {
        changes(&mut app, &mut commands, index, "another");
        app.delete_message(index);
    }
    app.on_matrix(MatrixEvent::NotDeleted(item()));
    assert_eq!(all_here(&app), [("out", "best".to_owned())]);
}
