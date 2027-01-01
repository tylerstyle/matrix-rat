mod aside;

use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::action::{Action, Pane};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, Queued};
use crate::model::{Message, Room, RoomKind};

const REASON: &str = "Could not edit: no answer";

fn message(n: usize, own: bool) -> Message {
    Message {
        id: format!("t1-{n}"),
        item: Some(ItemRef::Event(format!("$e{n}"))),
        body: format!("line {n}"),
        own,
        ..Message::default()
    }
}

/// Two rooms. In the first, which is open, the second message is ours.
fn connected() -> (App, UnboundedReceiver<MatrixCmd>) {
    let mut app = App::demo();
    let (handle, commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    let mut alpha = Room::new("!a", "Alpha", RoomKind::Room);
    alpha.messages = vec![message(0, false), message(1, true), message(2, true)];
    app.rooms = vec![alpha, Room::new("!b", "Beta", RoomKind::Room)];
    app.active = 0;
    app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    app.perform(Action::Focus(Pane::Composer));
    (app, commands)
}

/// The changes sent so far: their numbers, the messages, and the texts.
fn edits(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<(u64, ItemRef, String)> {
    let mut seen = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if let MatrixCmd::Edit {
            send,
            item,
            message: crate::format::Outgoing::Text { plain, .. },
            ..
        } = command
        {
            seen.push((send, item, plain));
        }
    }
    seen
}

/// The user changes the message at `index` into `text`, and presses Enter: the number of that.
fn changes(
    app: &mut App,
    commands: &mut UnboundedReceiver<MatrixCmd>,
    index: usize,
    text: &str,
) -> u64 {
    app.edit_message(index);
    app.composer.set_text(text);
    app.perform(Action::Send);
    let sent = edits(commands);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].2, text);
    sent[0].0
}

fn noted(send: u64) -> NotedEdit {
    NotedEdit {
        send,
        room_id: "!a".to_owned(),
        message: "n1".to_owned(),
        change: format!("change {send}"),
    }
}

/// The change stands beside the send queue, and the SDK may still drop it.
fn is_noted(app: &mut App, send: u64) {
    app.on_matrix(MatrixEvent::EditNoted(noted(send)));
}

/// The change has a number in the send queue, too, and goes out from there.
fn went(send: u64) -> MatrixEvent {
    MatrixEvent::MessageWent {
        number: noted(send).change,
        event_id: "$changed".to_owned(),
    }
}

fn not_sent(app: &mut App, send: u64) {
    app.on_matrix(MatrixEvent::EditNotSent {
        send,
        reason: REASON.to_owned(),
    });
}

fn toast(app: &App) -> &str {
    app.toast.as_ref().map_or("", |(text, _)| text)
}

fn box_holds(app: &App) -> (ComposeMode, &str) {
    (app.compose_mode, app.composer.text())
}

/// The texts of the changes that are kept, the first one sent first.
fn kept(app: &App) -> Vec<&str> {
    app.edits.kept.values().map(|it| it.text.as_str()).collect()
}

#[test]
fn a_change_that_was_not_sent_comes_back_as_a_change_of_that_message() {
    let (mut app, mut commands) = connected();
    app.composer.set_text("a draft");
    let send = changes(&mut app, &mut commands, 1, "better");
    app.composer.take();
    assert!(app.sends_out());
    not_sent(&mut app, send);
    assert!(!app.sends_out());
    assert_eq!(
        toast(&app),
        format!("{REASON}: it comes back into the message box")
    );
    // The user has put a phone's keyboard away by now, and it stays away.
    app.on_field_focus(false);
    app.on_tick();
    assert_eq!(box_holds(&app), (ComposeMode::Edit(1), "better"));
    assert!(!app.text_focus().unwrap().auto_focus());

    // Enter that was on its way already sends nothing the user has not seen.
    app.perform(Action::Send);
    assert_eq!(edits(&mut commands), []);
    assert!(
        toast(&app).ends_with("to send your change"),
        "{}",
        toast(&app)
    );
    app.edits.unseen = None;
    app.perform(Action::Send);
    let again = edits(&mut commands);
    assert_eq!(again.len(), 1);
    assert!(again[0].0 > send);
    let item = ItemRef::Event("$e1".to_owned());
    assert_eq!((&again[0].1, again[0].2.as_str()), (&item, "better"));
    app.on_matrix(MatrixEvent::EditQueued(again[0].0));
    assert!(!app.edits.any());
}

/// It never takes the place of what somebody writes, and never waits in the wrong conversation.
#[test]
fn a_change_waits_until_its_conversation_is_open_and_the_box_is_free() {
    let (mut app, mut commands) = connected();
    // (The first message of a thread is shown in the room and in the thread.)
    app.rooms[1].messages = vec![message(1, true)];
    let send = changes(&mut app, &mut commands, 1, "better");
    app.perform(Action::OpenRoom(1));
    not_sent(&mut app, send);
    assert_eq!(
        toast(&app),
        format!("{REASON}: it waits in its conversation")
    );
    app.on_tick();
    assert_eq!(box_holds(&app), (ComposeMode::Normal, ""));

    app.perform(Action::OpenRoom(0));
    app.composer.set_text("something new");
    app.on_tick();
    assert_eq!(box_holds(&app), (ComposeMode::Normal, "something new"));
    app.composer.take();
    app.compose_mode = ComposeMode::Reply(0);
    app.on_tick();
    assert_eq!(box_holds(&app), (ComposeMode::Reply(0), ""));
    app.compose_mode = ComposeMode::Normal;
    // A key was pressed just now: the next may be on its way.
    app.verify.last_key = Some(Instant::now());
    app.on_tick();
    assert_eq!(box_holds(&app), (ComposeMode::Normal, ""));
    app.time_passes(PAUSE);
    app.on_tick();
    assert_eq!(box_holds(&app), (ComposeMode::Edit(1), "better"));
}

#[test]
fn a_change_follows_a_message_that_goes_out_meanwhile() {
    let (mut app, mut commands) = connected();
    app.rooms[0].messages[1].item = Some(ItemRef::Transaction("n1".to_owned()));
    let send = changes(&mut app, &mut commands, 1, "better");
    not_sent(&mut app, send);
    app.on_matrix(MatrixEvent::MessageWent {
        number: "n1".to_owned(),
        event_id: "$e1".to_owned(),
    });
    app.on_tick();
    // (The timeline shows it under its old number still.)
    assert_eq!(box_holds(&app), (ComposeMode::Normal, ""));
    app.rooms[0].messages[1].item = Some(ItemRef::Event("$e1".to_owned()));
    app.on_tick();
    assert_eq!(box_holds(&app), (ComposeMode::Edit(1), "better"));
}

#[test]
fn a_change_of_a_message_that_was_deleted_goes() {
    let (mut app, mut commands) = connected();
    let send = changes(&mut app, &mut commands, 1, "better");
    not_sent(&mut app, send);
    app.rooms[0].messages[1].kind = MsgKind::Redacted;
    app.on_tick();
    assert_eq!(box_holds(&app), (ComposeMode::Normal, ""));
    assert_eq!(
        toast(&app),
        "The message was deleted, and your change of it was not sent"
    );
    assert!(!app.edits.any());

    // The user deleted it: there is nothing to say.
    let send = changes(&mut app, &mut commands, 2, "better");
    app.delete_message(2);
    app.toast = None;
    not_sent(&mut app, send);
    assert!(!app.edits.any());
    assert_eq!(toast(&app), "");
}

#[test]
fn only_the_last_change_of_a_message_comes_back() {
    let (mut app, mut commands) = connected();
    let first = changes(&mut app, &mut commands, 1, "better");
    let other = changes(&mut app, &mut commands, 2, "another");
    let last = changes(&mut app, &mut commands, 1, "best");
    for send in [first, other, last] {
        not_sent(&mut app, send);
    }
    assert_eq!(kept(&app), ["another", "best"]);
    app.on_tick();
    assert_eq!(box_holds(&app), (ComposeMode::Edit(1), "best"));

    // The last one was sent: an earlier one that comes back would undo it.
    let (mut app, mut commands) = connected();
    let first = changes(&mut app, &mut commands, 1, "better");
    let last = changes(&mut app, &mut commands, 1, "best");
    not_sent(&mut app, first);
    app.on_matrix(MatrixEvent::EditQueued(last));
    assert!(!app.edits.any());
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    /// The user changes the message once more.
    Changes,
    /// The worker answers for the change of this place in the order they were made in.
    Answers(usize, What),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum What {
    Queued,
    NotSent,
    Unsure,
    /// The same, for one that was noted beside the queue first.
    NotedAndQueued,
    NotedAndNotSent,
}

impl What {
    fn is_said(self, app: &mut App, send: u64) {
        if matches!(self, Self::NotedAndQueued | Self::NotedAndNotSent) {
            is_noted(app, send);
        }
        app.on_matrix(match self {
            Self::Queued | Self::NotedAndQueued => MatrixEvent::EditQueued(send),
            Self::NotSent | Self::NotedAndNotSent => MatrixEvent::EditNotSent {
                send,
                reason: REASON.to_owned(),
            },
            Self::Unsure => MatrixEvent::EditUnsure(send),
        });
    }
}

const ANSWERS: [What; 5] = [
    What::Queued,
    What::NotSent,
    What::Unsure,
    What::NotedAndQueued,
    What::NotedAndNotSent,
];

/// Every way in which `changes` changes of a message and an answer for each can follow one another,
/// after the steps `so_far`.
fn all_orders(changes: usize, so_far: &mut Vec<Step>, all: &mut Vec<Vec<Step>>) {
    let made = so_far.iter().filter(|it| **it == Step::Changes).count();
    if so_far.len() == 2 * changes {
        all.push(so_far.clone());
        return;
    }
    let answered = |n: usize| {
        let mut steps = so_far.iter();
        steps.any(|step| matches!(step, Step::Answers(of, _) if *of == n))
    };
    let mut next = Vec::new();
    if made < changes {
        next.push(Step::Changes);
    }
    for n in (0..made).filter(|n| !answered(*n)) {
        next.extend(ANSWERS.map(|what| Step::Answers(n, what)));
    }
    for step in next {
        so_far.push(step);
        all_orders(changes, so_far, all);
        so_far.pop();
    }
}

/// Of one message the last change counts, whatever is answered, and in whichever order: it is kept
/// if it was not sent, and only then the user is told that it comes back. The change of another
/// message stays where it is.
#[test]
fn whatever_is_answered_and_when_the_last_change_of_a_message_counts() {
    let mut all = Vec::new();
    for changes in [2, 3] {
        all_orders(changes, &mut Vec::new(), &mut all);
    }
    // (3 orders of two changes with 25 answers, and 15 of three with 125.)
    assert_eq!(all.len(), 3 * 25 + 15 * 125);
    let (mut app, mut commands) = connected();
    for steps in all {
        app.edits = EditsOut::default();
        app.compose_mode = ComposeMode::Normal;
        let other = changes(&mut app, &mut commands, 2, "another");
        not_sent(&mut app, other);
        let mut sent = Vec::new();
        let mut last_is_not_sent = false;
        for step in &steps {
            app.toast = None;
            match *step {
                Step::Changes => {
                    let text = format!("change {}", sent.len());
                    let number = changes(&mut app, &mut commands, 1, &text);
                    sent.push((number, text));
                    last_is_not_sent = false;
                }
                Step::Answers(n, what) => {
                    what.is_said(&mut app, sent[n].0);
                    let last = n + 1 == sent.len();
                    let is_queued = matches!(what, What::Queued | What::NotedAndQueued);
                    last_is_not_sent |= last && !is_queued;
                    let said = match what {
                        _ if !last => String::new(),
                        What::Queued | What::NotedAndQueued => String::new(),
                        What::NotSent | What::NotedAndNotSent => {
                            format!("{REASON}: it comes back into the message box")
                        }
                        What::Unsure => {
                            format!("{MAYBE_CHANGED}: it comes back into the message box")
                        }
                    };
                    assert_eq!(toast(&app), said, "{steps:?}");
                }
            }
            let mut stays = vec!["another"];
            if last_is_not_sent && let Some((_, text)) = sent.last() {
                stays.push(text);
            }
            assert_eq!(kept(&app), stays, "{steps:?}");
        }
        assert!(!app.edits.any_out(), "{steps:?}");
    }
}

/// The SDK had noted the change beside its queue, and dropped it: until it is known the text is kept.
/// Nothing of it would be lost with the page meanwhile, as the store has it.
#[test]
fn a_change_that_the_sdk_drops_later_comes_back() {
    let (mut app, mut commands) = connected();
    let send = changes(&mut app, &mut commands, 1, "better");
    is_noted(&mut app, send);
    assert!(!app.edits.any());
    assert_eq!(app.edits.count(), 0);
    assert_eq!(app.unsent(), Queued::Something(0));
    not_sent(&mut app, send);
    assert_eq!(
        toast(&app),
        format!("{REASON}: it comes back into the message box")
    );
    app.on_tick();
    assert_eq!(box_holds(&app), (ComposeMode::Edit(1), "better"));
}

/// Whatever ends the wait for it, no later word brings it back.
#[test]
fn a_noted_change_is_forgotten_once_it_does_not_count_any_more() {
    type Ends = fn(&mut App, &mut UnboundedReceiver<MatrixCmd>, u64);
    let ends: [(&str, Ends); 6] = [
        ("it is queued", |app, _, send| {
            app.on_matrix(MatrixEvent::EditQueued(send));
        }),
        ("it went out", |app, _, send| app.on_matrix(went(send))),
        ("a later one is queued", |app, commands, _| {
            let later = changes(app, commands, 1, "best");
            app.on_matrix(MatrixEvent::EditQueued(later));
        }),
        ("a later one is noted, and queued", |app, commands, _| {
            let later = changes(app, commands, 1, "best");
            is_noted(app, later);
            app.on_matrix(MatrixEvent::EditQueued(later));
        }),
        ("the message is deleted", |app, _, _| {
            app.edits.is_deleted(&ItemRef::Event("$e1".to_owned()));
        }),
        ("the room is left", |app, _, _| app.edits.forget_room("!a")),
    ];
    for (what, ends) in ends {
        let (mut app, mut commands) = connected();
        let send = changes(&mut app, &mut commands, 1, "better");
        is_noted(&mut app, send);
        ends(&mut app, &mut commands, send);
        assert!(!app.edits.needs_room("!a"), "{what}");
        app.toast = None;
        not_sent(&mut app, send);
        assert_eq!(kept(&app), [""; 0], "{what}");
    }
}

/// The last that is heard of a change before the worker is gone, or its session.
#[derive(Clone, Copy, Debug, PartialEq)]
enum LastWord {
    Nothing,
    Queued,
    Went,
    NotSent,
    Unsure,
}

impl LastWord {
    fn is_said(self, app: &mut App, send: u64) {
        match self {
            Self::Nothing => {}
            Self::Queued => app.on_matrix(MatrixEvent::EditQueued(send)),
            Self::Went => app.on_matrix(went(send)),
            Self::NotSent => not_sent(app, send),
            Self::Unsure => app.on_matrix(MatrixEvent::EditUnsure(send)),
        }
    }

    fn is_sent(self) -> bool {
        matches!(self, Self::Queued | Self::Went)
    }
}

/// The worker is gone, or only its session, with this as its last word of the change `send`. Then the
/// next one begins. Says which changes that is asked about.
fn begins_anew(app: &mut App, crashes: bool, last: LastWord, send: u64) -> Vec<NotedEdit> {
    if crashes {
        // The tasks of the worker say theirs while it crashes.
        app.on_matrix(MatrixEvent::WorkerCrashing);
        last.is_said(app, send);
        app.on_matrix(MatrixEvent::WorkerCrashed);
    } else {
        last.is_said(app, send);
        app.on_matrix(MatrixEvent::SessionRestarting);
    }
    let (handle, mut commands) = MatrixHandle::for_test();
    match crashes {
        true => app.attach_worker(handle),
        // (It is the same worker, only its commands are read anew here.)
        false => app.matrix = Some(handle),
    }
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:localhost".to_owned(),
    });
    let mut asked = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if let MatrixCmd::WatchEdits(edits) = command {
            asked.extend(edits);
        }
    }
    asked
}

/// The text of a change that was not sent comes back, once. That of one that was sent does not.
#[test]
fn no_text_is_lost_or_comes_back_twice_when_the_worker_is_gone() {
    use LastWord::{NotSent, Nothing, Queued, Unsure, Went};
    for crashes in [true, false] {
        for was_noted in [true, false] {
            for last in [Nothing, Queued, Went, NotSent, Unsure] {
                if last == Went && !was_noted {
                    continue;
                }
                for answer in [Queued, NotSent, Unsure] {
                    let what = format!("{crashes} {was_noted} {last:?} {answer:?}");
                    let (mut app, mut commands) = connected();
                    let send = changes(&mut app, &mut commands, 1, "better");
                    if was_noted {
                        is_noted(&mut app, send);
                    }
                    let asked = begins_anew(&mut app, crashes, last, send);
                    let is_open = was_noted && last == Nothing;
                    let unsure = "It is not known whether";
                    let says_so = toast(&app).contains(unsure);
                    assert_eq!(says_so, last == Unsure, "{what}: {}", toast(&app));
                    if is_open {
                        assert!(asked == [noted(send)], "{what}");
                        // That session ends as well before it has said anything.
                        assert_eq!(kept(&app), [""; 0], "{what}");
                        let again = begins_anew(&mut app, crashes, Nothing, send);
                        assert!(again == asked, "{what}");
                        answer.is_said(&mut app, send);
                    } else {
                        assert!(asked.is_empty(), "{what}");
                    }
                    let is_sent = if is_open { answer } else { last }.is_sent();
                    // A word that comes late does nothing.
                    answer.is_said(&mut app, send);
                    assert!(begins_anew(&mut app, crashes, Nothing, send).is_empty());
                    app.on_tick();
                    let there = match is_sent {
                        true => (ComposeMode::Normal, ""),
                        false => (ComposeMode::Edit(1), "better"),
                    };
                    assert_eq!(box_holds(&app), there, "{what}");
                    assert!(!app.edits.any(), "{what}");
                }
            }
        }
    }
}

/// It got into the send queue and was refused there. The user sees that before the worker has said what
/// became of it.
#[test]
fn a_refused_change_that_the_user_throws_away_does_not_come_back() {
    for is_change in [true, false] {
        for has_later in [false, true] {
            for is_answered in [true, false] {
                let what = format!("{is_change} {has_later} {is_answered}");
                let (mut app, mut commands) = connected();
                let send = changes(&mut app, &mut commands, 1, "better");
                is_noted(&mut app, send);
                let there = changes(&mut app, &mut commands, 2, "another");
                is_noted(&mut app, there);
                if has_later {
                    changes(&mut app, &mut commands, 1, "best");
                }
                let message = &mut app.rooms[0].messages[1];
                if is_change {
                    message.edit_error = Some("refused".to_owned());
                } else {
                    // Only this goes.
                    message.reactions.push(crate::model::Reaction {
                        key: "yes".to_owned(),
                        count: 1,
                        own: true,
                        failed: true,
                    });
                }
                app.delete_message(1);
                let discards = matches!(commands.try_recv(), Ok(MatrixCmd::Discard { .. }));
                assert!(discards, "{what}");

                let comes_back = is_answered && !is_change && !has_later;
                if is_answered {
                    not_sent(&mut app, send);
                    assert_eq!(!kept(&app).is_empty(), comes_back, "{what}");
                }
                let asked = begins_anew(&mut app, true, LastWord::Nothing, send);
                match is_answered || is_change {
                    true => assert!(asked == [noted(there)], "{what}"),
                    false => assert!(asked == [noted(send), noted(there)], "{what}"),
                }
                // The later one was on its way still when the worker crashed.
                let left = match (has_later, comes_back) {
                    (true, _) => vec!["best"],
                    (false, true) => vec!["better"],
                    (false, false) => vec![],
                };
                assert_eq!(kept(&app), left, "{what}");
            }
        }
    }
}

/// Its message was just being sent. Both were out before the worker had said that the change is noted.
#[test]
fn a_change_that_went_out_before_it_is_told_as_noted_is_done() {
    for crashes in [true, false] {
        let (mut app, mut commands) = connected();
        let send = changes(&mut app, &mut commands, 1, "better");
        app.on_matrix(went(send));
        is_noted(&mut app, send);
        assert!(!app.edits.needs_room("!a"));
        let asked = begins_anew(&mut app, crashes, LastWord::Nothing, send);
        assert!(asked.is_empty(), "{crashes}");
        app.on_matrix(MatrixEvent::EditUnsure(send));
        app.on_tick();
        assert_eq!(box_holds(&app), (ComposeMode::Normal, ""));
    }
}

/// The message goes out meanwhile, and is called by its id then.
#[test]
fn a_noted_change_follows_its_message() {
    let (mut app, mut commands) = connected();
    app.rooms[0].messages[1].item = Some(ItemRef::Transaction("n1".to_owned()));
    let send = changes(&mut app, &mut commands, 1, "better");
    is_noted(&mut app, send);
    app.on_matrix(MatrixEvent::MessageWent {
        number: "n1".to_owned(),
        event_id: "$e1".to_owned(),
    });
    app.rooms[0].messages[1].item = Some(ItemRef::Event("$e1".to_owned()));
    not_sent(&mut app, send);
    app.on_tick();
    assert_eq!(box_holds(&app), (ComposeMode::Edit(1), "better"));
}

/// Otherwise an old change would count as the later one, and undo the new one.
#[test]
fn the_numbers_of_the_changes_go_on_rising_over_a_restart_and_a_new_login() {
    let (mut app, mut commands) = connected();
    let mut last = changes(&mut app, &mut commands, 1, "before");
    let ends: [fn(&mut App); 3] = [
        |app| app.on_matrix(MatrixEvent::SessionRestarting),
        |app| {
            app.on_matrix(MatrixEvent::WorkerCrashing);
            app.on_worker_crashed(true);
        },
        |app| app.on_matrix(MatrixEvent::NeedLogin { reason: None }),
    ];
    for ends in ends {
        let rooms = app.rooms.clone();
        ends(&mut app);
        let (handle, new_commands) = MatrixHandle::for_test();
        commands = new_commands;
        app.attach_worker(handle);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@me:example.org".to_owned(),
        });
        app.rooms = rooms;
        app.active = 0;
        app.perform(Action::Focus(Pane::Composer));
        let kept_before = kept(&app).len();
        let next = changes(&mut app, &mut commands, 1, "after");
        assert!(next > last, "{next} after {last}");
        assert!(kept_before <= 1);
        assert_eq!(kept(&app), [""; 0]);
        last = next;
    }
}

/// None is dropped for another one: the one too many never leaves the message box.
#[test]
fn a_change_too_many_stays_in_the_message_box() {
    let (mut app, mut commands) = connected();
    app.rooms[0].messages = (0..=MOST).map(|n| message(n, true)).collect();
    let mut first = 0;
    for index in 0..MOST {
        let send = changes(&mut app, &mut commands, index, "better");
        // (Some wait with the worker, some came back.)
        if index % 2 == 0 {
            not_sent(&mut app, send);
        }
        if index == 1 {
            first = send;
        }
    }
    app.edit_message(MOST);
    app.composer.set_text("one more");
    app.perform(Action::Send);
    assert_eq!(edits(&mut commands), []);
    assert_eq!(
        toast(&app),
        "20 changes of messages wait already; this one stays in the message box"
    );
    assert_eq!(box_holds(&app), (ComposeMode::Edit(MOST), "one more"));
    // A message that has a change here already takes no more room.
    changes(&mut app, &mut commands, 0, "better still");
    app.on_matrix(MatrixEvent::EditQueued(first));
    changes(&mut app, &mut commands, MOST, "one more");
}

/// Also when it is known by its id here, and the timeline shows it by its old number still.
#[test]
fn a_message_that_just_went_out_takes_no_more_room_for_its_next_change() {
    let (mut app, mut commands) = connected();
    app.rooms[0].messages = (0..=MOST).map(|n| message(n, true)).collect();
    app.rooms[0].messages[0].item = Some(ItemRef::Transaction("n0".to_owned()));
    for index in 0..MOST {
        let send = changes(&mut app, &mut commands, index, "better");
        not_sent(&mut app, send);
    }
    app.on_matrix(MatrixEvent::MessageWent {
        number: "n0".to_owned(),
        event_id: "$e0".to_owned(),
    });
    changes(&mut app, &mut commands, 0, "better still");
}

/// It would be taken for seen with the click that closes what covers it.
#[test]
fn a_change_does_not_come_back_while_something_covers_the_chat() {
    type Covers = fn(&mut App);
    let covers: [(&str, Covers); 4] = [
        ("a window", |app| app.perform(Action::OpenPalette)),
        ("the help", |app| app.help_open = true),
        ("the room list of a narrow window", |app| {
            app.screen = ratatui::layout::Rect::new(0, 0, 40, 24);
            app.set_focus(Pane::Sidebar);
        }),
        ("the closed chat", |app| app.chat_closed = true),
    ];
    for (what, covers) in covers {
        let (mut app, mut commands) = connected();
        let send = changes(&mut app, &mut commands, 1, "better");
        covers(&mut app);
        not_sent(&mut app, send);
        app.on_tick();
        assert_eq!(box_holds(&app), (ComposeMode::Normal, ""), "{what}");
        app.modal = None;
        app.help_open = false;
        app.chat_closed = false;
        app.set_focus(Pane::Composer);
        app.on_tick();
        assert_eq!(box_holds(&app), (ComposeMode::Edit(1), "better"), "{what}");
        assert!(app.edits.unseen.is_some(), "{what}");
    }
}

/// The timeline shows the number a message had in the send queue for a moment after it went out.
#[test]
fn a_change_of_a_message_that_just_went_out_is_kept_for_what_it_is_now() {
    let (mut app, mut commands) = connected();
    app.rooms[0].messages[1].item = Some(ItemRef::Transaction("n1".to_owned()));
    app.on_matrix(MatrixEvent::MessageWent {
        number: "n1".to_owned(),
        event_id: "$e1".to_owned(),
    });
    let send = changes(&mut app, &mut commands, 1, "better");
    not_sent(&mut app, send);
    app.rooms[0].messages[1].item = Some(ItemRef::Event("$e1".to_owned()));
    app.on_tick();
    assert_eq!(box_holds(&app), (ComposeMode::Edit(1), "better"));

    for n in 0..2 * WENT {
        app.on_matrix(MatrixEvent::MessageWent {
            number: format!("m{n}"),
            event_id: format!("$m{n}"),
        });
    }
    assert_eq!(app.edits.went.len(), WENT);
}

/// Those that a timeline finds may be old, and many, each time a room is opened.
#[test]
fn what_a_timeline_shows_takes_no_place_among_what_just_went_out() {
    let (mut app, mut commands) = connected();
    app.rooms[0].messages[1].item = Some(ItemRef::Transaction("n1".to_owned()));
    app.on_matrix(MatrixEvent::MessageWent {
        number: "n1".to_owned(),
        event_id: "$e1".to_owned(),
    });
    let old = |n: usize| (format!("m{n}"), format!("$m{n}"));
    app.on_matrix(MatrixEvent::MessagesFound((0..2 * WENT).map(old).collect()));
    let send = changes(&mut app, &mut commands, 1, "better");
    not_sent(&mut app, send);
    app.rooms[0].messages[1].item = Some(ItemRef::Event("$e1".to_owned()));
    app.on_tick();
    assert_eq!(box_holds(&app), (ComposeMode::Edit(1), "better"));
}

/// The message goes out right before the crash, and nobody hears of it. The next worker shows it by
/// its id, and says which one it was.
#[test]
fn a_change_finds_its_message_again_after_a_crash() {
    let (mut app, mut commands) = connected();
    app.rooms[0].messages[1].item = Some(ItemRef::Transaction("n1".to_owned()));
    changes(&mut app, &mut commands, 1, "better");
    app.on_matrix(MatrixEvent::WorkerCrashing);
    app.on_matrix(MatrixEvent::WorkerCrashed);
    app.rooms[0].messages[1].item = Some(ItemRef::Event("$e1".to_owned()));
    app.on_tick();
    assert_eq!(box_holds(&app), (ComposeMode::Normal, ""));
    let found = vec![("n1".to_owned(), "$e1".to_owned())];
    app.on_matrix(MatrixEvent::MessagesFound(found));
    app.on_tick();
    assert_eq!(box_holds(&app), (ComposeMode::Edit(1), "better"));
}

/// The first change is kept for the number the message had, the second for the id it has.
#[test]
fn only_the_last_change_comes_back_also_when_the_message_got_its_id_between_them() {
    for (first, found_before) in [(true, true), (true, false), (false, true), (false, false)] {
        let (mut app, mut commands) = connected();
        app.rooms[0].messages[1].item = Some(ItemRef::Transaction("n1".to_owned()));
        let earlier = changes(&mut app, &mut commands, 1, "better");
        if first {
            not_sent(&mut app, earlier);
        }
        app.rooms[0].messages[1].item = Some(ItemRef::Event("$e1".to_owned()));
        let later = changes(&mut app, &mut commands, 1, "best");
        let found = MatrixEvent::MessagesFound(vec![("n1".to_owned(), "$e1".to_owned())]);
        if found_before {
            app.on_matrix(found);
            not_sent(&mut app, later);
        } else {
            not_sent(&mut app, later);
            app.on_matrix(found);
        }
        if !first {
            not_sent(&mut app, earlier);
        }
        assert_eq!(kept(&app), ["best"], "{first} {found_before}");
    }
}

/// No answer comes from a worker that is gone.
#[test]
fn a_restart_and_a_crash_keep_the_changes_that_were_out() {
    let (mut app, mut commands) = connected();
    changes(&mut app, &mut commands, 1, "better");
    app.on_matrix(MatrixEvent::SessionRestarting);
    assert!(!app.sends_out());
    app.on_tick();
    assert_eq!(box_holds(&app), (ComposeMode::Edit(1), "better"));

    let (mut app, mut commands) = connected();
    let send = changes(&mut app, &mut commands, 1, "better");
    app.on_matrix(MatrixEvent::WorkerCrashing);
    app.on_matrix(MatrixEvent::EditUnsure(send));
    app.on_matrix(MatrixEvent::WorkerCrashed);
    assert!(toast(&app).contains("It is not known"), "{}", toast(&app));
    assert_eq!(app.edits.kept.len(), 1);
}

#[test]
fn a_change_that_may_have_been_sent_says_so_and_comes_back() {
    let (mut app, mut commands) = connected();
    let send = changes(&mut app, &mut commands, 1, "better");
    app.on_matrix(MatrixEvent::EditUnsure(send));
    assert!(toast(&app).starts_with(MAYBE_CHANGED), "{}", toast(&app));
    app.on_tick();
    assert_eq!(box_holds(&app), (ComposeMode::Edit(1), "better"));
}

#[test]
fn no_change_stays_after_its_room_or_the_login_is_gone_nor_shows_in_the_log() {
    let (mut app, mut commands) = connected();
    for index in [1, 2] {
        let send = changes(&mut app, &mut commands, index, "a secret");
        not_sent(&mut app, send);
    }
    changes(&mut app, &mut commands, 1, "a secret");
    assert_eq!(
        format!("{:?}", app.edits),
        "EditsOut { out: 1, noted: 0, kept: 1, .. }"
    );
    assert!(app.reload_loses().message);
    app.edits.forget_room("!a");
    assert!(!app.edits.any());
}

/// There is no message left that they could change.
#[test]
fn the_changes_that_a_session_ended_with_are_counted_unless_the_user_logged_out() {
    let lost = |by_user: bool, out: usize| {
        let (mut app, mut commands) = connected();
        app.user_id = Some("@me:x".into());
        for index in 1..=out {
            changes(&mut app, &mut commands, index, "better");
        }
        app.explicit_logout = by_user;
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert!(!app.edits.any());
        app.ended.of("@me:x").changes
    };
    assert_eq!(lost(true, 1), 0);
    assert_eq!(lost(false, 1), 1);
    assert_eq!(lost(false, 2), 2);
}

/// A logout ends what is kept here, too.
#[test]
fn the_question_before_a_logout_knows_of_a_change_that_was_not_sent() {
    let (mut app, mut commands) = connected();
    app.on_matrix(MatrixEvent::Queued {
        request: None,
        queued: Queued::Nothing,
        drafts: Vec::new(),
    });
    assert_eq!(app.unsent(), Queued::Nothing);
    let send = changes(&mut app, &mut commands, 1, "better");
    assert_eq!(app.unsent(), Queued::Something(0));
    not_sent(&mut app, send);
    assert_eq!(app.unsent(), Queued::Something(0));
}

/// Nor is it forgotten once it is in the send queue, until the worker has looked there.
#[test]
fn a_change_that_goes_over_into_the_queue_is_never_missing() {
    let (mut app, mut commands) = connected();
    app.on_matrix(MatrixEvent::Queued {
        request: None,
        queued: Queued::Nothing,
        drafts: Vec::new(),
    });
    let send = changes(&mut app, &mut commands, 1, "better");
    app.on_matrix(MatrixEvent::EditQueued(send));
    assert!(!app.edits.any());
    assert_eq!(app.unsent(), Queued::Something(0));
    app.ask_queued();
    app.on_matrix(MatrixEvent::Queued {
        request: app.queued_request(),
        queued: Queued::Nothing,
        drafts: Vec::new(),
    });
    assert_eq!(app.unsent(), Queued::Nothing);
}
