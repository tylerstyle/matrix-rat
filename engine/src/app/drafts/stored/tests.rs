use std::time::Duration;

use crate::action::{Action, Pane};
use crate::app::drafts::tests::{
    connected, key, listed, nothing_is_written, queued, refused, saves, stored, type_text,
};
use crate::app::{App, ComposeMode};
use crate::input::KeyCode;
use crate::matrix::{MatrixEvent, MatrixHandle};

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

/// The worker was restarted, and reads what was written below the draft. That came from two older
/// stores, so it is there twice: the user finds it once, and so does the next start.
#[test]
fn what_the_store_has_twice_below_a_draft_is_found_once() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "new");
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=new"]);
    app.on_matrix(stored("!a", "old\n\nnew\n\nnew"));
    assert_eq!(app.composer.text(), "old\n\nnew");
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(&mut commands), ["!a=old\n\nnew"]);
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
