use std::time::Duration;

use crate::action::Action;
use crate::app::App;
use crate::app::drafts::tests::{
    connected, key, nothing_is_written, queued, refused, saves, stored, type_text,
};
use crate::input::KeyCode;
use crate::matrix::MatrixEvent;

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
