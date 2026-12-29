use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::{MatrixEvent, MatrixHandle};
use crate::model::{ItemRef, Message, Room};

fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
}

fn message(n: usize, own: bool) -> Message {
    Message {
        id: n.to_string(),
        item: Some(ItemRef::Event(format!("$e{n}"))),
        sender: if own { "me" } else { "ann" }.to_owned(),
        body: format!("line {n}"),
        own,
        ..Message::default()
    }
}

/// Connected to a fake worker, with two rooms; the first is open and has messages
/// (the second one is ours), the composer has the focus.
fn connected() -> (App, UnboundedReceiver<MatrixCmd>) {
    let mut app = App::demo();
    let (handle, commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    let mut alpha = Room::new("!a", "Alpha", RoomKind::Room);
    alpha.messages = vec![message(0, false), message(1, true), message(2, false)];
    app.rooms = vec![alpha, Room::new("!b", "Beta", RoomKind::Room)];
    app.active = 0;
    app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    app.perform(Action::Focus(Pane::Composer));
    (app, commands)
}

/// The draft commands sent so far, with their text: `!room[ in $thread]=text`.
fn saves(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
    let mut seen = Vec::new();
    while let Ok(command) = commands.try_recv() {
        match command {
            MatrixCmd::SaveDraft { room_id, text, .. } => seen.push(format!("{room_id}={text}")),
            MatrixCmd::InThread { root, command } => {
                if let MatrixCmd::SaveDraft { room_id, text, .. } = *command {
                    seen.push(format!("{room_id} in {root}={text}"));
                }
            }
            _ => {}
        }
    }
    seen
}

fn stored(room_id: &str, text: &str) -> MatrixEvent {
    MatrixEvent::Draft {
        room_id: room_id.to_owned(),
        thread: None,
        text: text.to_owned(),
    }
}

#[test]
fn a_stored_draft_fills_the_empty_composer_of_the_open_room() {
    let (mut app, mut commands) = connected();
    app.on_matrix(stored("!a", "see you at @ann's"));
    assert_eq!(app.composer.text(), "see you at @ann's");
    // A restored `@name` is plain text.
    assert!(app.complete.marks.is_empty());

    // It is what the store holds: nothing is written back, now or when leaving.
    app.save_idle_draft(Duration::ZERO);
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(&mut commands), Vec::<String>::new());
    assert_eq!(app.composer.text(), "");
    app.perform(Action::OpenRoom(0));
    assert_eq!(app.composer.text(), "see you at @ann's");
}

/// The third way it was lost: what was typed at once took its place.
#[test]
fn a_stored_draft_goes_above_what_the_user_typed_meanwhile() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "new");
    app.on_event(key(KeyCode::Left));
    app.on_matrix(stored("!a", "old"));
    assert_eq!(app.composer.text(), "old\n\nnew");
    assert_eq!(app.composer.cursor(), "old\n\nne".len());
    assert_eq!(
        app.toast.as_ref().map(|(text, _)| text.as_str()),
        Some("Restored saved draft above your text")
    );
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=old\n\nnew"]);
}

/// The second way: a letter typed and deleted again was the user emptying the
/// composer, though they had not seen yet what was to be there.
#[test]
fn a_stored_draft_comes_into_a_composer_that_was_typed_in_and_is_empty_again() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "x");
    app.on_event(key(KeyCode::Backspace));
    assert!(app.composer.is_empty());
    app.on_matrix(stored("!a", "old"));
    assert_eq!(app.composer.text(), "old");
    nothing_is_written(&mut app, &mut commands);
    assert_eq!(app.composer.text(), "old");
}

/// Once the user has seen it, what they do counts: emptied or written over, it stays
/// gone, also when the worker was restarted and tells it again.
#[test]
fn a_stored_draft_the_user_has_seen_and_deleted_stays_gone() {
    let (mut app, mut commands) = connected();
    app.on_matrix(stored("!a", "ab"));
    app.on_event(key(KeyCode::Backspace));
    app.on_event(key(KeyCode::Backspace));
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a="]);
    app.on_matrix(stored("!a", "ab"));
    assert_eq!(app.composer.text(), "");

    type_text(&mut app, "new");
    app.on_matrix(stored("!a", "ab"));
    assert_eq!(app.composer.text(), "new");
    app.perform(Action::OpenRoom(1));
    app.on_matrix(stored("!a", "ab"));
    assert_eq!(app.rooms[0].draft, "new");
    assert_eq!(saves(&mut commands), ["!a=new"]);
}

/// Nothing was saved, by a pause in typing, by leaving the room or by quitting.
fn nothing_is_written(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>) {
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(commands), Vec::<String>::new(), "after a pause");
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(commands), Vec::<String>::new(), "on leaving");
    app.perform(Action::OpenRoom(0));
    app.shut_down_worker();
    assert_eq!(saves(commands), Vec::<String>::new(), "at quit");
}

#[test]
fn a_stored_draft_that_arrives_during_an_edit_waits_behind_it() {
    // The edit was begun (here by the edit-last action) before the worker said what is stored.
    let (mut app, mut commands) = connected();
    app.perform(Action::EditLast);
    assert_eq!(app.compose_mode, ComposeMode::Edit(1));
    app.on_matrix(stored("!a", "old"));
    assert_eq!(app.composer.text(), "line 1");
    // It is not removed from the store after a pause.
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), Vec::<String>::new());
    // It is the draft the edit gives back.
    app.perform(Action::CancelCompose);
    assert_eq!(app.composer.text(), "old");
    nothing_is_written(&mut app, &mut commands);
    assert_eq!(app.composer.text(), "old");

    // Leaving the room in the middle of the edit keeps it as well.
    let (mut app, mut commands) = connected();
    app.timeline.selected = Some(1);
    app.perform(Action::Edit);
    app.on_matrix(stored("!a", "old"));
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(&mut commands), Vec::<String>::new());
    assert_eq!(app.rooms[0].draft, "old");

    // And so does quitting.
    let (mut app, mut commands) = connected();
    app.perform(Action::EditLast);
    app.on_matrix(stored("!a", "old"));
    app.shut_down_worker();
    assert_eq!(saves(&mut commands), Vec::<String>::new());
}

#[test]
fn a_stored_draft_that_arrives_in_an_unwritten_reply_becomes_its_text() {
    let (mut app, mut commands) = connected();
    app.timeline.selected = Some(0);
    app.perform(Action::Reply);
    app.on_matrix(stored("!a", "old"));
    assert_eq!(app.composer.text(), "old");
    assert_eq!(app.compose_mode, ComposeMode::Reply(0));
    nothing_is_written(&mut app, &mut commands);
    assert_eq!(app.composer.text(), "old");
}

#[test]
fn a_stored_draft_that_arrives_during_an_upload_command_waits_behind_it() {
    let (mut app, mut commands) = connected();
    app.perform(Action::Attach);
    type_text(&mut app, "x");
    assert_eq!(app.composer.text(), "/upload x");
    app.on_matrix(stored("!a", "old"));
    assert_eq!(app.composer.text(), "/upload x");
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), Vec::<String>::new());
    // Esc gives the command up and the draft is there.
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.composer.text(), "old");
    nothing_is_written(&mut app, &mut commands);

    // Quitting with the command still typed keeps it too.
    let (mut app, mut commands) = connected();
    app.perform(Action::Attach);
    app.on_matrix(stored("!a", "old"));
    app.shut_down_worker();
    assert_eq!(saves(&mut commands), Vec::<String>::new());
}

#[test]
fn what_the_user_wrote_meanwhile_stays_below_a_late_stored_draft() {
    // Written into a reply, which it stays.
    let (mut app, mut commands) = connected();
    app.timeline.selected = Some(0);
    app.perform(Action::Reply);
    type_text(&mut app, "yes");
    app.on_matrix(stored("!a", "old"));
    assert_eq!(app.composer.text(), "old\n\nyes");
    assert_eq!(app.compose_mode, ComposeMode::Reply(0));
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=old\n\nyes"]);

    // Written before an edit was begun over it.
    let (mut app, mut commands) = connected();
    type_text(&mut app, "mine");
    app.timeline.selected = Some(1);
    app.perform(Action::Edit);
    app.on_matrix(stored("!a", "old"));
    assert_eq!(app.composer.text(), "line 1");
    app.perform(Action::CancelCompose);
    assert_eq!(app.composer.text(), "old\n\nmine");
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=old\n\nmine"]);
}

#[test]
fn what_was_typed_and_deleted_before_the_store_answered_takes_nothing_from_it() {
    // Also where the room was left before the answer.
    let (mut app, mut commands) = connected();
    type_text(&mut app, "x");
    app.on_event(key(KeyCode::Backspace));
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(&mut commands), Vec::<String>::new());
    app.on_matrix(stored("!a", "old"));
    assert_eq!(app.rooms[0].draft, "old");

    // Merely passing through a room removes nothing.
    let (mut app, mut commands) = connected();
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(&mut commands), Vec::<String>::new());
}

fn listed(id: &str) -> crate::matrix::RoomSummary {
    crate::matrix::RoomSummary {
        encrypted: false,
        id: id.to_owned(),
        name: id.to_owned(),
        category: crate::matrix::RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        call_participants: 0,
        lineage: Default::default(),
    }
}

/// The `ForgetDrafts` commands sent so far: `!room[$thread,…]`.
fn forgotten(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
    let mut seen = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if let MatrixCmd::ForgetDrafts { room_id, threads } = command {
            seen.push(format!("{room_id}[{}]", threads.join(",")));
        }
    }
    seen
}

#[test]
fn a_room_that_leaves_the_list_takes_its_drafts_along() {
    let (mut app, mut commands) = connected();
    // A draft in a thread of the first room, one in the room, and a second thread
    // whose draft is only known from the store.
    app.open_thread(0);
    type_text(&mut app, "thread words");
    app.close_thread();
    type_text(&mut app, "room words");
    app.on_matrix(MatrixEvent::Draft {
        room_id: "!a".to_owned(),
        thread: Some("$e2".to_owned()),
        text: "other thread".to_owned(),
    });
    app.perform(Action::OpenRoom(1));
    assert_eq!(app.rooms[0].draft, "room words");
    assert_eq!(forgotten(&mut commands), Vec::<String>::new());

    // The room is left (here or elsewhere): the list comes without it.
    app.on_matrix(MatrixEvent::Rooms(vec![listed("!b")]));
    assert_eq!(forgotten(&mut commands), ["!a[$e0,$e2]"]);
    assert!(app.drafts.stored.keys().all(|(room, _)| room != "!a"));

    // Rejoined later, it starts empty, and what the store says then counts.
    app.on_matrix(MatrixEvent::Rooms(vec![listed("!a"), listed("!b")]));
    assert_eq!(app.rooms[0].draft, "");
    app.perform(Action::OpenRoom(0));
    assert_eq!(app.composer.text(), "");
    app.on_matrix(stored("!a", "fresh"));
    assert_eq!(app.composer.text(), "fresh");
    // Nothing is asked to be forgotten for rooms that stay.
    assert_eq!(forgotten(&mut commands), Vec::<String>::new());
}

#[test]
fn the_open_room_leaving_the_list_takes_its_drafts_along_too() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    app.save_idle_draft(Duration::ZERO);
    app.on_matrix(MatrixEvent::Rooms(vec![listed("!b")]));
    assert_eq!(forgotten(&mut commands), ["!a[]"]);
    assert!(app.drafts.stored.is_empty());
    assert_eq!(app.room().map(|room| room.id.as_str()), Some("!b"));
    assert_eq!(app.composer.text(), "");
    // The room that is open now is not written to on account of the other.
    app.shut_down_worker();
    assert_eq!(saves(&mut commands), Vec::<String>::new());
}

#[test]
fn a_stored_draft_for_a_room_that_was_left_waits_there() {
    let (mut app, mut commands) = connected();
    app.perform(Action::OpenRoom(1));
    app.on_matrix(stored("!a", "old"));
    assert_eq!(app.composer.text(), "");
    assert_eq!(app.rooms[0].draft, "old");
    app.perform(Action::OpenRoom(0));
    assert_eq!(app.composer.text(), "old");
    assert_eq!(saves(&mut commands), Vec::<String>::new());

    // Above what was typed there before it was left, as the worker stored that.
    let (mut app, mut commands) = connected();
    type_text(&mut app, "new");
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(&mut commands), ["!a=new"]);
    app.on_matrix(stored("!a", "old"));
    assert_eq!(app.rooms[0].draft, "old\n\nnew");
    assert_eq!(saves(&mut commands), Vec::<String>::new());

    // And above a draft that waits there for another reason.
    let (mut app, mut commands) = connected();
    app.rooms[1].draft = "waiting".to_owned();
    app.on_matrix(stored("!b", "old"));
    assert_eq!(app.rooms[1].draft, "old\n\nwaiting");
    assert_eq!(saves(&mut commands), ["!b=old\n\nwaiting"]);
    // What waits there already does not wait there twice.
    let (mut app, mut commands) = connected();
    app.rooms[1].draft = "old".to_owned();
    app.on_matrix(stored("!b", "old"));
    assert_eq!(app.rooms[1].draft, "old");
    assert_eq!(saves(&mut commands), Vec::<String>::new());
}

#[test]
fn leaving_a_room_saves_its_draft_if_it_changed() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(&mut commands), ["!a=abc"]);

    // Unchanged: nothing to save, in either room.
    app.perform(Action::OpenRoom(0));
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(&mut commands), Vec::<String>::new());

    // Emptied: the stored draft is removed.
    app.perform(Action::OpenRoom(0));
    for _ in 0..3 {
        app.on_event(key(KeyCode::Backspace));
    }
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(&mut commands), ["!a="]);
}

#[test]
fn quitting_saves_the_open_draft_before_the_worker_is_stopped() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    app.shut_down_worker();
    let mut last = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if !matches!(command, MatrixCmd::Typing { .. }) {
            last.push(command.describe());
        }
    }
    assert_eq!(last, ["SaveDraft(!a, 3 bytes)", "Shutdown"]);
}

#[test]
fn a_pause_in_typing_saves_the_draft_once() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    // Still typing, as far as the timer knows.
    app.save_idle_draft(Duration::from_secs(3600));
    assert_eq!(saves(&mut commands), Vec::<String>::new());
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=abc"]);
    app.save_idle_draft(Duration::ZERO);
    app.on_tick();
    assert_eq!(saves(&mut commands), Vec::<String>::new());

    type_text(&mut app, "d");
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=abcd"]);
}

/// A pause of a second and a half in typing is enough for the tick to store
/// the draft, so that a crash, a kill or a closed tab loses little. Before, it took
/// three seconds.
#[test]
fn a_second_without_typing_stores_the_draft() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    app.on_tick();
    assert_eq!(saves(&mut commands), Vec::<String>::new());
    app.drafts.changed = Some(Instant::now() - Duration::from_millis(1500));
    app.on_tick();
    assert_eq!(saves(&mut commands), ["!a=abc"]);
}

/// The worker says the send queue holds the message sent last.
fn queued(app: &mut App) {
    let send = app.drafts.last_send();
    app.on_matrix(MatrixEvent::TextQueued(send));
}

#[test]
fn sending_clears_the_stored_draft_once_the_queue_holds_the_message() {
    // A restored draft is sent.
    let (mut app, mut commands) = connected();
    app.on_matrix(stored("!a", "hello"));
    app.after_a_pause();
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.composer.text(), "");
    assert_eq!(saves(&mut commands), Vec::<String>::new());
    queued(&mut app);
    assert_eq!(saves(&mut commands), ["!a="]);

    // Saved at a pause, then sent.
    let (mut app, mut commands) = connected();
    app.on_matrix(stored("!a", ""));
    type_text(&mut app, "abc");
    app.save_idle_draft(Duration::ZERO);
    app.on_event(key(KeyCode::Enter));
    queued(&mut app);
    assert_eq!(saves(&mut commands), ["!a=abc", "!a="]);

    // Typed and sent within the pause: stored before it goes, and cleared once the
    // queue holds it.
    let (mut app, mut commands) = connected();
    app.on_matrix(stored("!a", ""));
    type_text(&mut app, "abc");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(saves(&mut commands), ["!a=abc"]);
    queued(&mut app);
    assert_eq!(saves(&mut commands), ["!a="]);

    // Sent before the worker said what is stored (the fourth way that was lost):
    // cleared is only what was sent, and the stored draft is in the composer after it.
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    app.on_event(key(KeyCode::Enter));
    app.on_matrix(stored("!a", "old"));
    assert_eq!(app.composer.text(), "old");
    queued(&mut app);
    assert_eq!(saves(&mut commands), ["!a=abc", "!a=old"]);
    nothing_is_written(&mut app, &mut commands);
    assert_eq!(app.composer.text(), "old");
}

/// Until the worker says the send queue holds a message, its text stays the
/// stored draft: a pause, leaving the room or quitting never clears it, so a crash,
/// a kill or a failure meanwhile loses nothing. (Before, the draft was cleared at
/// once, while the message was still on its way to the queue.)
#[test]
fn a_sent_message_stays_the_stored_draft_until_the_queue_holds_it() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=abc"]);
    app.on_event(key(KeyCode::Enter));
    assert!(app.sends_out() && app.texts_out());
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), Vec::<String>::new());

    // Left meanwhile: still kept, and removed once the answer comes.
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(&mut commands), Vec::<String>::new());
    queued(&mut app);
    assert_eq!(saves(&mut commands), ["!a="]);
    assert!(!app.sends_out());

    // Quitting before the answer leaves it stored.
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    app.save_idle_draft(Duration::ZERO);
    app.on_event(key(KeyCode::Enter));
    app.shut_down_worker();
    assert_eq!(saves(&mut commands), ["!a=abc"]);

    // Written again meanwhile: stored below the message until the queue holds it,
    // then alone. Before, it replaced the message in the store at once.
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    app.on_event(key(KeyCode::Enter));
    type_text(&mut app, "next");
    app.save_idle_draft(Duration::ZERO);
    queued(&mut app);
    assert_eq!(
        saves(&mut commands),
        ["!a=abc", "!a=abc\n\nnext", "!a=next"]
    );
    assert_eq!(app.composer.text(), "next");
}

/// A message that never reached the send queue (the worker says so) comes
/// back above what was written since, into the composer and the store, with the
/// reason; one from a room that is not open waits there. Before, it was lost with a
/// toast.
#[test]
fn a_message_that_never_reached_the_queue_comes_back() {
    let not_sent = |app: &mut App| {
        let send = app.drafts.last_send();
        app.on_matrix(MatrixEvent::TextNotSent {
            send,
            reason: "Could not send: offline".to_owned(),
        });
    };
    let (mut app, mut commands) = connected();
    type_text(&mut app, "hello");
    app.on_event(key(KeyCode::Enter));
    type_text(&mut app, "more");
    not_sent(&mut app);
    assert_eq!(app.composer.text(), "hello\n\nmore");
    assert_eq!(
        app.toast.as_ref().map(|(text, _)| text.as_str()),
        Some("Could not send: offline. Nothing was sent: the text is back in the composer")
    );
    assert_eq!(saves(&mut commands), ["!a=hello", "!a=hello\n\nmore"]);
    assert!(!app.sends_out());
    // Answered once: a second answer changes nothing.
    not_sent(&mut app);
    assert_eq!(app.composer.text(), "hello\n\nmore");

    // Into an empty composer as it was.
    let (mut app, _commands) = connected();
    type_text(&mut app, "hello");
    app.on_event(key(KeyCode::Enter));
    not_sent(&mut app);
    assert_eq!(app.composer.text(), "hello");

    // The room was left meanwhile: the text waits there, and in the store.
    let (mut app, mut commands) = connected();
    type_text(&mut app, "hello");
    app.on_event(key(KeyCode::Enter));
    app.perform(Action::OpenRoom(1));
    let _ = saves(&mut commands);
    not_sent(&mut app);
    assert_eq!(saves(&mut commands), ["!a=hello"]);
    app.perform(Action::OpenRoom(0));
    assert_eq!(app.composer.text(), "hello");

    // Behind an edit begun meanwhile: it comes back when the edit ends.
    let (mut app, _commands) = connected();
    type_text(&mut app, "hello");
    app.on_event(key(KeyCode::Enter));
    app.timeline.selected = Some(1);
    app.perform(Action::Edit);
    not_sent(&mut app);
    assert_eq!(app.composer.text(), "line 1");
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.composer.text(), "hello");
}

/// A draft the store refused is written again after a pause, though the UI
/// thought it stored, also when its conversation is not the open one; the user is
/// told, not more than once a minute. Before, the failure was only logged, and the
/// draft was not written again until it changed.
#[test]
fn a_draft_the_store_refused_is_written_again_after_a_pause() {
    let refused = |app: &mut App, room_id: &str| {
        app.on_matrix(MatrixEvent::DraftNotSaved {
            room_id: room_id.to_owned(),
            thread: None,
        });
    };
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=abc"]);
    refused(&mut app, "!a");
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(text, _)| text.starts_with("Could not store a draft"))
    );
    // Not before the pause, then once.
    app.save_idle_draft(Duration::from_secs(3600));
    assert_eq!(saves(&mut commands), Vec::<String>::new());
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=abc"]);
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), Vec::<String>::new());

    // Its room was left meanwhile: written from where its text waits, and the user
    // is not told again so soon.
    app.perform(Action::OpenRoom(1));
    let _ = saves(&mut commands);
    app.toast = None;
    refused(&mut app, "!a");
    assert!(app.toast.is_none());
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=abc"]);

    // A room that is gone is let go.
    refused(&mut app, "!gone");
    app.save_idle_draft(Duration::ZERO);
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), Vec::<String>::new());
}

/// The store says it could not keep a conversation's draft.
fn refused(app: &mut App, room_id: &str) {
    app.on_matrix(MatrixEvent::DraftNotSaved {
        room_id: room_id.to_owned(),
        thread: None,
    });
}

/// The browser's page loads again by itself only where its new start finds all that is
/// written: what was typed since the last save, a draft the store refused (also one of a
/// room left meanwhile), what an edit changed and the path of an `/upload` hold it back.
#[test]
fn what_is_written_counts_as_stored_only_once_the_store_has_all_of_it() {
    let (mut app, _commands) = connected();
    assert!(app.drafts_stored(), "nothing written");
    type_text(&mut app, "abc");
    assert!(!app.drafts_stored(), "typed, not saved yet");
    app.save_idle_draft(Duration::ZERO);
    assert!(app.drafts_stored());
    refused(&mut app, "!a");
    assert!(!app.drafts_stored(), "refused");
    app.save_idle_draft(Duration::ZERO);
    assert!(app.drafts_stored(), "written again");

    app.perform(Action::OpenRoom(1));
    assert!(app.drafts_stored());
    refused(&mut app, "!a");
    assert!(!app.drafts_stored(), "refused for the room left");
    app.save_idle_draft(Duration::ZERO);
    assert!(app.drafts_stored());

    let (mut app, _commands) = connected();
    app.perform(Action::EditLast);
    assert!(matches!(app.compose_mode, ComposeMode::Edit(_)));
    type_text(&mut app, " and more");
    app.save_idle_draft(Duration::ZERO);
    assert!(!app.drafts_stored(), "an edit is no draft");

    let (mut app, _commands) = connected();
    type_text(&mut app, "/upload photo");
    app.save_idle_draft(Duration::ZERO);
    assert!(!app.drafts_stored(), "neither is an upload's path");
}

/// Nor does the page load again by itself while a draft is only kept for the next worker,
/// also one of a room that was left, or one that was deleted since the connection stopped.
#[test]
fn a_draft_kept_until_there_is_a_connection_does_not_count_as_stored() {
    let (mut app, _commands) = connected();
    app.user_id = Some("@me:x".to_owned());
    app.on_matrix(MatrixEvent::SessionRestarting);
    assert!(app.drafts_stored(), "nothing written");
    type_text(&mut app, "abc");
    app.perform(Action::OpenRoom(1));
    assert_eq!(app.composer.text(), "");
    assert!(!app.drafts_stored(), "written in the room left");
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:x".to_owned(),
    });
    assert!(app.drafts_stored(), "the store has it now");

    // Stored long before the connection stopped, and deleted after that.
    let (mut app, _commands) = connected();
    app.user_id = Some("@me:x".to_owned());
    app.on_matrix(stored("!a", ""));
    type_text(&mut app, "abc");
    app.save_idle_draft(Duration::ZERO);
    app.age_sent_draft_for_test("!a", Duration::from_secs(60));
    app.on_matrix(MatrixEvent::SessionRestarting);
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    )));
    assert_eq!(app.composer.text(), "");
    assert!(!app.drafts_stored(), "the store has it still");
    app.save_idle_draft(Duration::ZERO);
    assert!(!app.drafts_stored(), "nobody has told the store");
}

/// What the composer has and the store never gets does not count as stored because a
/// saved draft happens to have the same words: an edit, an `/upload`, a command above a
/// draft that is kept aside.
#[test]
fn words_a_saved_draft_has_too_do_not_make_an_edit_or_a_command_stored() {
    let (mut app, _commands) = connected();
    type_text(&mut app, "hello world, see /upload photo and /me waves");
    app.save_idle_draft(Duration::ZERO);
    assert!(app.drafts_stored());
    // The draft waits while the edit is open, and stays the stored one.
    app.timeline.selected = Some(1);
    app.perform(Action::Edit);
    assert!(matches!(app.compose_mode, ComposeMode::Edit(_)));
    for text in ["hello", ""] {
        app.composer.set_text(text);
        app.save_idle_draft(Duration::ZERO);
        assert!(!app.drafts_stored(), "an edit: {text:?}");
    }

    // Begun before the rooms were there, a command has the saved draft wait beside it.
    for command in ["/upload photo", "/me waves"] {
        let mut app = App::demo();
        let (handle, _commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.rooms.clear();
        app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
        app.perform(Action::Focus(Pane::Composer));
        type_text(&mut app, command);
        app.on_matrix(MatrixEvent::Rooms(vec![listed("!a")]));
        let draft = format!("a draft with {command} in it");
        app.on_matrix(stored("!a", &draft));
        app.save_idle_draft(Duration::ZERO);
        assert_eq!(app.composer.text(), command);
        let scope = app.draft_scope().unwrap();
        assert_eq!(app.drafts.stored.get(&scope), Some(&draft));
        assert!(!app.drafts_stored(), "{command}");
    }

    // A command with no draft beside it is stored as it is.
    let (mut app, _commands) = connected();
    type_text(&mut app, "/me waves");
    app.save_idle_draft(Duration::ZERO);
    assert!(app.drafts_stored());
}

/// What was sent and is not in the send queue yet is still its room's draft.
#[test]
fn a_message_on_its_way_to_the_send_queue_is_stored_as_the_draft_it_was() {
    let (mut app, _commands) = connected();
    type_text(&mut app, "important");
    app.on_event(key(KeyCode::Enter));
    assert!(app.composer.text().is_empty());
    assert!(app.drafts_stored());
    refused(&mut app, "!a");
    assert!(!app.drafts_stored());
}

/// A draft the store refused while a send from its conversation is out (its text
/// is what the store is to keep until the send queue holds it) is written again as
/// that text, in the open conversation and in one left meanwhile. Before, the retry
/// wrote the emptied composer there, which removed the kept text from the store,
/// or nothing here.
#[test]
fn a_refused_draft_of_a_send_still_out_is_written_again_as_what_was_sent() {
    for leave in [false, true] {
        let (mut app, mut commands) = connected();
        app.on_matrix(stored("!a", ""));
        type_text(&mut app, "important");
        app.save_idle_draft(Duration::ZERO);
        app.on_event(key(KeyCode::Enter));
        if leave {
            app.perform(Action::OpenRoom(1));
        }
        assert_eq!(saves(&mut commands), ["!a=important"], "{leave}");
        refused(&mut app, "!a");
        app.save_idle_draft(Duration::ZERO);
        assert_eq!(saves(&mut commands), ["!a=important"], "{leave}");
        // Once the queue holds it, it is no draft any more.
        queued(&mut app);
        assert_eq!(saves(&mut commands), ["!a="], "{leave}");
    }
}

/// A store that keeps refusing a draft is asked again after 5 idle pauses, then 15,
/// then every 60; a change to the draft starts again from 5. Before, it was asked
/// after every pause (each second), for good.
#[test]
fn a_draft_the_store_keeps_refusing_is_tried_less_and_less_often() {
    let scope: Scope = ("!a".to_owned(), None);
    let ago = |secs: u64| {
        Instant::now()
            .checked_sub(Duration::from_secs(secs))
            .unwrap()
    };
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=abc"]);
    for (refusal, early, due) in [(1, 4, 6), (2, 14, 16), (3, 59, 61), (4, 59, 61)] {
        refused(&mut app, "!a");
        app.drafts.unsaved.insert(scope.clone(), ago(early));
        app.save_idle_draft(IDLE);
        assert_eq!(saves(&mut commands), Vec::<String>::new(), "{refusal}");
        app.drafts.unsaved.insert(scope.clone(), ago(due));
        app.save_idle_draft(IDLE);
        assert_eq!(saves(&mut commands), ["!a=abc"], "{refusal}");
    }
    type_text(&mut app, "d");
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=abcd"]);
    refused(&mut app, "!a");
    app.drafts.unsaved.insert(scope, ago(6));
    app.save_idle_draft(IDLE);
    assert_eq!(saves(&mut commands), ["!a=abcd"]);
}

/// A conversation left while a command was being written there over a saved draft
/// (kept aside meanwhile) keeps that draft: written again after a refusal, and with
/// text that comes back to it from a send that failed. Before, the command was
/// written as its draft, and the text that came back was put above the command.
#[test]
fn what_is_kept_aside_stays_with_a_conversation_that_was_left() {
    let scope: Scope = ("!a".to_owned(), None);
    let (mut app, mut commands) = connected();
    app.on_matrix(stored("!a", ""));
    type_text(&mut app, "hello");
    app.on_event(key(KeyCode::Enter));
    let send = app.drafts.last_send();
    app.composer.set_text("/topic foo");
    app.drafts.aside.insert(
        scope,
        AsideDraft {
            text: "real draft".to_owned(),
            marks: Vec::new(),
        },
    );
    app.perform(Action::OpenRoom(1));
    assert_eq!(app.rooms[0].draft, "/topic foo");
    // The message, stored before it went, stays above it until the send queue holds
    // it.
    assert_eq!(saves(&mut commands), ["!a=hello", "!a=hello\n\nreal draft"]);

    refused(&mut app, "!a");
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=hello\n\nreal draft"]);

    app.on_matrix(MatrixEvent::TextNotSent {
        send,
        reason: "Could not send".to_owned(),
    });
    assert_eq!(saves(&mut commands), ["!a=hello\n\nreal draft"]);
    assert_eq!(app.rooms[0].draft, "/topic foo");
    // Back there, the command is given up: the draft is whole again.
    app.perform(Action::OpenRoom(0));
    assert_eq!(app.composer.text(), "/topic foo");
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.composer.text(), "hello\n\nreal draft");
}

/// What the store held when a conversation was first opened never takes anything from
/// what was written there since and is refused, or is on its way to the send queue,
/// also in a conversation left meanwhile; nor does that take anything from it.
#[test]
fn a_late_answer_from_the_store_joins_what_is_not_stored_yet() {
    // Written and left; that is refused.
    let (mut app, mut commands) = connected();
    type_text(&mut app, "x");
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(&mut commands), ["!a=x"]);
    refused(&mut app, "!a");
    app.on_matrix(stored("!a", "old"));
    assert_eq!(app.rooms[0].draft, "old\n\nx");
    assert_eq!(saves(&mut commands), ["!a=old\n\nx"]);

    // Sent and left before the store answered.
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    app.on_event(key(KeyCode::Enter));
    app.perform(Action::OpenRoom(1));
    app.on_matrix(stored("!a", "old"));
    assert_eq!(app.rooms[0].draft, "old");
    queued(&mut app);
    // The message stays stored until the send queue holds it, the draft after that.
    assert_eq!(saves(&mut commands), ["!a=abc", "!a=abc\n\nold", "!a=old"]);
}

/// A conversation whose room is gone is written to no more: not after a refusal,
/// nor emptied once a send from there is queued. Before, that put its draft back
/// into the store, and into what the UI thinks is stored.
#[test]
fn a_room_that_is_gone_gets_no_draft_written_any_more() {
    let (mut app, mut commands) = connected();
    app.on_matrix(stored("!a", ""));
    type_text(&mut app, "abc");
    app.save_idle_draft(Duration::ZERO);
    app.on_event(key(KeyCode::Enter));
    app.perform(Action::OpenRoom(1));
    refused(&mut app, "!a");
    let _ = saves(&mut commands);
    app.on_matrix(MatrixEvent::Rooms(vec![listed("!b")]));
    assert_eq!(forgotten(&mut commands), ["!a[]"]);
    app.save_idle_draft(Duration::ZERO);
    queued(&mut app);
    assert_eq!(saves(&mut commands), Vec::<String>::new());
    assert!(app.drafts.stored.is_empty());
    assert!(app.drafts.unsaved.is_empty());
    assert!(app.drafts.refusals.is_empty());
}

#[test]
fn an_edit_is_not_stored_but_the_draft_behind_it_is() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "draft");
    app.timeline.selected = Some(1);
    app.perform(Action::Edit);
    type_text(&mut app, " changed");
    assert_eq!(app.composer.text(), "line 1 changed");
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=draft"]);

    // Sending the edit leaves the draft, in the composer and in the store.
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.composer.text(), "draft");
    app.shut_down_worker();
    assert_eq!(saves(&mut commands), Vec::<String>::new());
}

/// A page that stops names an open edit among what its Reload loses. The browser does not
/// ask about it, and with nothing written there is nothing to lose.
#[test]
fn an_open_edit_is_lost_by_a_reload() {
    let (mut app, _commands) = connected();
    type_text(&mut app, "draft");
    assert!(!app.reload_loses().edit);
    app.timeline.selected = Some(1);
    app.perform(Action::Edit);
    type_text(&mut app, " changed");
    let edit = crate::app::ReloadLoses {
        edit: true,
        ..Default::default()
    };
    assert_eq!(app.reload_loses(), edit);
    assert!(!app.reload_held());
    // What the stopped page's button copies is the edit's text.
    assert_eq!(app.composer_text(), "line 1 changed");
    app.composer.set_text(" ");
    assert_eq!(app.reload_loses(), Default::default());
    app.composer.set_text("line 1 changed");
    app.on_event(key(KeyCode::Enter));
    assert!(!app.reload_loses().edit);
}

#[test]
fn of_a_reply_the_text_is_stored() {
    let (mut app, mut commands) = connected();
    app.timeline.selected = Some(0);
    app.perform(Action::Reply);
    type_text(&mut app, "yes");
    app.shut_down_worker();
    assert_eq!(saves(&mut commands), ["!a=yes"]);
}

#[test]
fn an_upload_command_is_not_stored_but_the_draft_behind_it_is() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "caption");
    app.perform(Action::Attach);
    assert_eq!(app.composer.text(), "/upload ");
    type_text(&mut app, "x");
    app.shut_down_worker();
    assert_eq!(saves(&mut commands), ["!a=caption"]);
}

#[test]
fn a_thread_has_a_stored_draft_of_its_own() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "room words");
    app.open_thread(0);
    // The room's draft was saved on the way in.
    assert_eq!(saves(&mut commands), ["!a=room words"]);
    assert_eq!(app.composer.text(), "");

    // The thread's stored draft arrives.
    app.on_matrix(MatrixEvent::Draft {
        room_id: "!a".to_owned(),
        thread: Some("$e0".to_owned()),
        text: "thread words".to_owned(),
    });
    assert_eq!(app.composer.text(), "thread words");
    type_text(&mut app, "!");
    app.close_thread();
    assert_eq!(saves(&mut commands), ["!a in $e0=thread words!"]);
    assert_eq!(app.composer.text(), "room words");

    // Back in the thread the draft is the one kept in memory; quitting there
    // saves nothing new.
    app.open_thread(0);
    assert_eq!(app.composer.text(), "thread words!");
    app.shut_down_worker();
    assert_eq!(saves(&mut commands), Vec::<String>::new());
}

#[test]
fn a_stored_draft_for_the_room_behind_a_thread_or_for_a_closed_thread_waits() {
    let (mut app, _commands) = connected();
    app.open_thread(0);
    app.on_matrix(stored("!a", "room words"));
    assert_eq!(app.composer.text(), "");
    app.close_thread();
    assert_eq!(app.composer.text(), "room words");
    app.on_matrix(MatrixEvent::Draft {
        room_id: "!a".to_owned(),
        thread: Some("$e0".to_owned()),
        text: "thread words".to_owned(),
    });
    assert_eq!(app.composer.text(), "room words");
    app.open_thread(0);
    assert_eq!(app.composer.text(), "thread words");
}

#[test]
fn the_demo_stores_nothing() {
    let mut app = App::demo();
    app.perform(Action::Focus(Pane::Composer));
    type_text(&mut app, "abc");
    app.save_idle_draft(Duration::ZERO);
    app.perform(Action::OpenRoom(1));
    app.shut_down_worker();
    assert!(app.drafts.stored.is_empty());
    assert!(app.drafts.seen.is_none());
    // Drafts still stay with their room.
    app.perform(Action::OpenRoom(0));
    assert_eq!(app.composer.text(), "abc");
}

#[test]
fn drafts_are_not_printed() {
    let command = MatrixCmd::SaveDraft {
        room_id: "!a".to_owned(),
        text: "secret".to_owned(),
        below_stored: false,
        tell: false,
    };
    assert_eq!(format!("{command:?}"), "SaveDraft(6 bytes)");
    assert_eq!(format!("{:?}", stored("!a", "secret")), "Draft(6 bytes)");
    let event = MatrixEvent::Draft {
        room_id: "!a".to_owned(),
        thread: Some("$e0".to_owned()),
        text: "secret".to_owned(),
    };
    assert_eq!(format!("{event:?}"), "Draft(in a thread, 6 bytes)");
    let command = MatrixCmd::ForgetDrafts {
        room_id: "!a".to_owned(),
        threads: vec!["$e0".to_owned()],
    };
    assert_eq!(format!("{command:?}"), "ForgetDrafts(1 threads)");
}

#[test]
fn stored_draft_merges_with_early_typed_text_on_auto_switch() {
    // 1. Startup with empty rooms -> early text typed -> first `Rooms` batch
    //    auto-opens `!a` -> stored draft arrives after `OpenRoom`: both are kept,
    //    cursor stays in the typed text, a toast explains, and idle save writes both.
    let mut app = App::demo();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.rooms.clear();
    app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    app.perform(Action::Focus(Pane::Composer));
    type_text(&mut app, "early");
    // Put cursor between "ear" and "ly" (offset 3).
    app.on_event(key(KeyCode::Left));
    app.on_event(key(KeyCode::Left));
    assert_eq!(app.composer.cursor(), 3);

    app.on_matrix(MatrixEvent::Rooms(vec![listed("!a")]));
    assert_eq!(app.room().map(|r| r.id.as_str()), Some("!a"));
    app.on_matrix(stored("!a", "stored"));
    assert_eq!(app.composer.text(), "stored\n\nearly");
    assert_eq!(app.composer.cursor(), "stored".len() + 2 + 3);
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(msg, _)| msg.contains("saved draft")),
        "toast: {:?}",
        app.toast.as_ref().map(|(m, _)| m)
    );
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=stored\n\nearly"]);

    // 2. Startup with a pending invite -> early text typed -> auto-switch to real
    //    room `!a` -> stored draft arrives with a mention in the early text.
    let mut app = App::demo();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.rooms.clear();
    app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    app.perform(Action::Focus(Pane::Composer));
    let mut invite = listed("!i");
    invite.category = crate::matrix::RoomCategory::Invite;
    app.on_matrix(MatrixEvent::Rooms(vec![invite.clone()]));
    type_text(&mut app, "hi Alice");
    app.complete
        .marks
        .push(crate::complete::MentionMark::user("Alice", "@alice:example.org").with_at(Some(3)));
    app.on_matrix(MatrixEvent::Rooms(vec![invite, listed("!a")]));
    assert_eq!(app.room().map(|r| r.id.as_str()), Some("!a"));
    app.on_matrix(stored("!a", "Alice left a note"));
    assert_eq!(app.composer.text(), "Alice left a note\n\nhi Alice");
    let outgoing = app.format_outgoing(app.composer.text());
    let crate::format::Outgoing::Text {
        html: Some(html),
        mentions: Some(mentions),
        ..
    } = outgoing
    else {
        panic!("expected linked text with mentions, got {outgoing:?}");
    };
    assert!(mentions.user_ids.iter().any(|u| u == "@alice:example.org"));
    assert!(
        html.contains("<p>Alice left a note</p>")
            && html.contains("hi <a href=\"https://matrix.to/#/@alice:example.org\">Alice</a>"),
        "mention must stay at the shifted offset in typed text, got: {html}"
    );
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=Alice left a note\n\nhi Alice"]);
}

#[test]
fn aside_draft_is_not_lost_when_command_becomes_plain_text_on_leave_quit_or_send() {
    let setup_aside = || {
        let mut app = App::demo();
        let (handle, mut commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.rooms.clear();
        app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
        app.perform(Action::Focus(Pane::Composer));
        type_text(&mut app, "/topic x");
        app.on_matrix(MatrixEvent::Rooms(vec![listed("!a"), listed("!b")]));
        app.on_matrix(stored("!a", "remember milk"));
        assert_eq!(app.composer.text(), "/topic x");
        let _ = saves(&mut commands);
        (app, commands)
    };

    // 1. Leave: deleting `/` turns the command into plain text; switching rooms must
    //    keep both the aside draft and the typed text in the store and on the room.
    let (mut app, mut commands) = setup_aside();
    app.on_event(key(KeyCode::Home));
    app.on_event(key(KeyCode::Delete));
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(&mut commands), ["!a=remember milk\n\ntopic x"]);
    assert_eq!(app.rooms[0].draft, "remember milk\n\ntopic x");
    app.perform(Action::OpenRoom(0));
    assert_eq!(app.composer.text(), "remember milk\n\ntopic x");

    // 2. Quit: deleting `/` and quitting saves both instead of overwriting with "topic x".
    let (mut app, mut commands) = setup_aside();
    app.on_event(key(KeyCode::Home));
    app.on_event(key(KeyCode::Delete));
    app.shut_down_worker();
    assert_eq!(saves(&mut commands), ["!a=remember milk\n\ntopic x"]);

    // 3a. Send after deleting `/` via keyboard: the aside draft was already merged
    //     visibly into the composer, so sending sends both (nothing silently lost).
    let (mut app, mut commands) = setup_aside();
    app.on_event(key(KeyCode::Home));
    app.on_event(key(KeyCode::Delete));
    assert_eq!(app.composer.text(), "remember milk\n\ntopic x");
    app.after_a_pause();
    app.on_event(key(KeyCode::Enter));
    let mut sent_plain = None;
    while let Ok(cmd) = commands.try_recv() {
        if let MatrixCmd::Send {
            message: crate::format::Outgoing::Text { plain, .. },
            ..
        } = cmd
        {
            sent_plain = Some(plain);
        }
    }
    assert_eq!(sent_plain.as_deref(), Some("remember milk\n\ntopic x"));

    // 3b. Direct send while aside is still held restores the aside draft into the
    //     composer without clearing the stored draft.
    let (mut app, mut commands) = setup_aside();
    app.composer.set_text("topic x");
    app.perform(Action::Send);
    let mut sent_plain = None;
    let mut cleared = false;
    while let Ok(cmd) = commands.try_recv() {
        match cmd {
            MatrixCmd::Send {
                message: crate::format::Outgoing::Text { plain, .. },
                ..
            } => sent_plain = Some(plain),
            MatrixCmd::SaveDraft { text, .. } if text.is_empty() => cleared = true,
            _ => {}
        }
    }
    assert_eq!(sent_plain.as_deref(), Some("topic x"));
    assert!(!cleared, "sending must not wipe the aside draft");
    assert_eq!(app.composer.text(), "remember milk");
}

#[test]
fn stored_draft_merges_into_existing_upload_stash_on_auto_switch() {
    let mut app = App::demo();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.rooms.clear();
    app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    app.perform(Action::Focus(Pane::Composer));
    type_text(&mut app, "early caption");
    app.on_matrix(MatrixEvent::Rooms(vec![listed("!a")]));
    // Begin `/upload` before the worker reports `!a`'s stored draft.
    app.perform(Action::Attach);
    assert_eq!(app.composer.text(), "/upload ");
    assert_eq!(
        app.attach.stashed(&("!a".to_owned(), None)),
        "early caption"
    );

    app.on_matrix(stored("!a", "stored"));
    assert_eq!(
        app.attach.stashed(&("!a".to_owned(), None)),
        "stored\n\nearly caption"
    );
    assert_eq!(
        app.toast.as_ref().map(|(msg, _)| msg.as_str()),
        Some("Saved draft added to the waiting caption")
    );
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=stored\n\nearly caption"]);
    // Esc cancels `/upload ` and brings back both texts.
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.composer.text(), "stored\n\nearly caption");
}

#[test]
fn double_slash_escape_stays_aside_until_sent_and_saves_both_on_leave_and_quit() {
    let setup_escaped = || {
        let mut app = App::demo();
        let (handle, mut commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.rooms.clear();
        app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
        app.perform(Action::Focus(Pane::Composer));
        type_text(&mut app, "/topic x");
        app.on_matrix(MatrixEvent::Rooms(vec![listed("!a"), listed("!b")]));
        app.on_matrix(stored("!a", "remember milk"));
        assert_eq!(app.composer.text(), "/topic x");
        let _ = saves(&mut commands);
        // Turn `/topic x` into `//topic x` (escaped literal leading `/`).
        app.on_event(key(KeyCode::Home));
        app.on_event(key(KeyCode::Char('/')));
        app.on_event(key(KeyCode::End));
        (app, commands)
    };

    // 1. Send: `//topic x` stays unmerged so `//` is stripped to literal `/topic x`,
    //    and the aside draft returns to the composer afterwards.
    let (mut app, mut commands) = setup_escaped();
    assert_eq!(app.composer.text(), "//topic x");
    app.perform(Action::Send);
    let mut sent_plain = None;
    let mut cleared = false;
    while let Ok(cmd) = commands.try_recv() {
        match cmd {
            MatrixCmd::Send {
                message: crate::format::Outgoing::Text { plain, .. },
                ..
            } => sent_plain = Some(plain),
            MatrixCmd::SaveDraft { text, .. } if text.is_empty() => cleared = true,
            _ => {}
        }
    }
    assert_eq!(sent_plain.as_deref(), Some("/topic x"));
    assert!(!cleared, "sending //escape must not wipe the aside draft");
    assert_eq!(app.composer.text(), "remember milk");

    // 2. Leave: store keeps both texts, while returning still has `//topic x` ready.
    let (mut app, mut commands) = setup_escaped();
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(&mut commands), ["!a=remember milk\n\n//topic x"]);
    app.perform(Action::OpenRoom(0));
    assert_eq!(app.composer.text(), "//topic x");

    // 3. Quit: store keeps both texts.
    let (mut app, mut commands) = setup_escaped();
    app.shut_down_worker();
    assert_eq!(saves(&mut commands), ["!a=remember milk\n\n//topic x"]);

    // 4. Esc on `//topic x` does not wipe the typed message (normal Esc behaviour,
    //    and the saved draft stays aside until the escaped message is sent).
    let (mut app, _commands) = setup_escaped();
    app.esc_closes_chat = false;
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.composer.text(), "//topic x");
    app.perform(Action::Send);
    assert_eq!(app.composer.text(), "remember milk");

    let (mut app, mut commands) = setup_escaped();
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed);
    assert_eq!(saves(&mut commands), ["!a=remember milk\n\n//topic x"]);
    app.perform(Action::OpenRoom(0));
    assert_eq!(app.composer.text(), "//topic x");
}

#[test]
fn flush_draft_saves_dirty_draft_immediately_and_skips_unchanged_or_logged_out() {
    let (mut app, mut commands) = connected();
    // Clean empty composer: flush does nothing.
    app.flush_draft();
    assert!(saves(&mut commands).is_empty());

    // Dirty typed draft: flush emits SaveDraft at once without waiting for IDLE.
    type_text(&mut app, "halfway");
    app.flush_draft();
    assert_eq!(saves(&mut commands), ["!a=halfway"]);

    // Second flush without edits is deduplicated.
    app.flush_draft();
    assert!(saves(&mut commands).is_empty());

    // After logout, flush stays silent.
    type_text(&mut app, " more");
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    app.flush_draft();
    assert!(saves(&mut commands).is_empty());
}

#[test]
fn stash_draft_for_command_preserves_double_slash_and_slash_drafts_across_esc() {
    // 1. `"//literal"` is stashed by `stash_draft_for_command("/goto ")` and restored on Esc.
    let (mut app, _commands) = connected();
    app.composer.set_text("//literal");
    app.stash_draft_for_command("/goto ");
    assert_eq!(app.composer.text(), "/goto ");
    app.perform(Action::Back);
    assert_eq!(app.composer.text(), "//literal");

    // 2. `"/topic long text"` is stashed by `stash_draft_for_command("/goto ")` and restored on Esc.
    let (mut app, _commands) = connected();
    app.composer.set_text("/topic long text");
    app.stash_draft_for_command("/goto ");
    assert_eq!(app.composer.text(), "/goto ");
    app.perform(Action::Back);
    assert_eq!(app.composer.text(), "/topic long text");

    // 3. Replacing one carried `/command` when `aside` already exists keeps `aside` intact.
    let mut app = App::demo();
    let (handle, _commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.rooms.clear();
    app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    app.perform(Action::Focus(Pane::Composer));
    type_text(&mut app, "/topic x");
    app.on_matrix(MatrixEvent::Rooms(vec![listed("!a")]));
    app.on_matrix(stored("!a", "remember milk"));
    app.stash_draft_for_command("/goto ");
    assert_eq!(app.composer.text(), "/goto ");
    app.perform(Action::Back);
    assert_eq!(app.composer.text(), "remember milk");

    // 4. Typing `"//literal"` while `aside` already holds a draft preserves both on stash.
    let mut app = App::demo();
    let (handle, _commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.rooms.clear();
    app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    app.perform(Action::Focus(Pane::Composer));
    type_text(&mut app, "//literal");
    app.on_matrix(MatrixEvent::Rooms(vec![listed("!a")]));
    app.on_matrix(stored("!a", "remember milk"));
    app.stash_draft_for_command("/goto ");
    assert_eq!(app.composer.text(), "/goto ");
    app.perform(Action::Back);
    assert_eq!(app.composer.text(), "remember milk\n\n//literal");
}

#[test]
fn abandon_worker_arms_fence_and_sends_abandon_without_saving_draft() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "unsent draft text");
    let handle = app.matrix.clone().expect("matrix handle");
    assert!(!handle.is_write_fenced());

    app.abandon_worker();
    assert!(app.matrix.is_none());
    assert!(handle.is_write_fenced());

    let mut sent = Vec::new();
    while let Ok(cmd) = commands.try_recv() {
        sent.push(cmd);
    }
    assert!(
        !sent
            .iter()
            .any(|c| matches!(c, MatrixCmd::SaveDraft { .. })),
        "abandon_worker must NOT queue SaveDraft: {sent:?}"
    );
    assert!(
        matches!(sent.last(), Some(MatrixCmd::Abandon)),
        "abandon_worker must send MatrixCmd::Abandon: {sent:?}"
    );
}
