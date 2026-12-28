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
    app.on_tick();
    assert_eq!(box_holds(&app), (ComposeMode::Edit(1), "better"));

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
    let kept: Vec<&str> = app.edits.kept.iter().map(|it| it.text.as_str()).collect();
    assert_eq!(kept, ["another", "best"]);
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
        "EditsOut { out: 1, kept: 1, lost: 0, .. }"
    );
    assert!(app.reload_loses().message);
    app.edits.forget_room("!a");
    assert!(!app.edits.any());
}

/// There is no message left that they could change.
#[test]
fn the_changes_that_a_session_ended_with_are_counted_unless_the_user_logged_out() {
    let told = |by_user: bool, out: usize| {
        let (mut app, mut commands) = connected();
        for index in 1..=out {
            changes(&mut app, &mut commands, index, "better");
        }
        app.explicit_logout = by_user;
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert!(!app.edits.any());
        app.toast = None;
        app.on_tick();
        app.on_tick();
        (toast(&app).to_owned(), app.tell_later.len())
    };
    assert_eq!(told(true, 1), (String::new(), 0));
    let one = "A change of a message was not sent when the session ended";
    assert_eq!(told(false, 1), (one.to_owned(), 1));
    let two = "2 changes of messages were not sent when the session ended";
    assert_eq!(told(false, 2), (two.to_owned(), 1));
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
