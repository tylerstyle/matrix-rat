use std::time::Duration;

use crate::action::Action;
use crate::app::App;
use crate::app::drafts::tests::{
    all_taken, connected, key, listed_room, logged_in_to_a_and_b, nothing_is_written, queued,
    refused, saves, stored, taken, type_text,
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
    taken(&mut app, "!a");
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
    let (mut app, mut commands) = connected();
    type_text(&mut app, "important");
    app.on_event(key(KeyCode::Enter));
    assert!(app.composer.text().is_empty());
    assert!(!app.drafts_stored(), "the store has not said so yet");
    all_taken(&mut app, &mut commands);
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

/// An unacknowledged text send in flight when the worker crashes is restored into the
/// composer; only its own `TextQueued` clears it (an unrelated own message with
/// the same body in `Timeline` does NOT prematurely clear a new pending send).
#[test]
fn mid_send_worker_crash_restores_unacknowledged_text_only_until_outcome() {
    use crate::action::Action;
    use crate::config::Config;
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
    use crate::model::{ItemRef, Message, SendState};

    let (handle, _cmds) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle),
        crate::theme::ColorScheme::Dark,
    );
    app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
        id: "!a:x".to_owned(),
        name: "Room A".to_owned(),
        category: RoomCategory::Room,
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
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    }]));

    // 1. Send message -> worker crashes before outcome -> text returns to composer.
    app.composer.set_text("message sent right before panic");
    app.perform(Action::Send);
    assert!(app.composer.is_empty());
    app.on_worker_crashed(true);
    assert_eq!(
        app.composer.text(),
        "message sent right before panic",
        "unacknowledged text send must return to composer on worker crash"
    );

    // 2. An older own message with identical body in Timeline must NOT clear a new send.
    let (handle2, mut cmds2) = MatrixHandle::for_test();
    app.attach_worker(handle2);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.composer.set_text("ok");
    app.perform(Action::Send);
    let mut send_id = 0;
    while let Ok(cmd) = cmds2.try_recv() {
        if let MatrixCmd::Send { send: id, .. } = cmd {
            send_id = id;
        }
    }
    assert_ne!(send_id, 0);
    assert!(app.composer.is_empty());
    let timeline_gen = app.generation;
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a:x".to_owned(),
        generation: timeline_gen,
        messages: vec![Message {
            id: "$older".to_owned(),
            item: Some(ItemRef::Event("$older".to_owned())),
            sender: "Alice".to_owned(),
            own: true,
            state: SendState::Sent,
            body: "ok".to_owned(),
            ..Message::default()
        }],
        reached_start: true,
        detached: None,
    });
    // An unrelated sticker ActionFailed must NOT falsely restore pending text either.
    app.on_matrix(MatrixEvent::ActionFailed(
        "Could not send sticker: rejected".to_owned(),
    ));
    assert!(
        app.composer.is_empty(),
        "unrelated ActionFailed must not restore in-flight text send"
    );
    // Once its own TextQueued arrives, a later crash does NOT re-add it.
    app.on_matrix(MatrixEvent::TextQueued(send_id));
    app.on_worker_crashed(true);
    assert!(
        app.composer.is_empty(),
        "acknowledged message must NOT spuriously return to composer on a later crash"
    );
}

#[test]
fn sent_draft_is_resent_after_session_restarting_and_crash() {
    use crate::config::Config;
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let make_rooms = || {
        vec![
            RoomSummary {
                id: "!a:x".to_owned(),
                name: "Room A".to_owned(),
                category: RoomCategory::Room,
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
                encrypted: true,
                call_participants: 0,
                lineage: Default::default(),
            },
            RoomSummary {
                id: "!b:x".to_owned(),
                name: "Room B".to_owned(),
                category: RoomCategory::Room,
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
                encrypted: true,
                call_participants: 0,
                lineage: Default::default(),
            },
        ]
    };

    let (handle, mut cmds) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle),
        crate::theme::ColorScheme::Dark,
    );
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(make_rooms()));

    // Type in Room A and switch to Room B -> queues SaveDraft for Room A.
    app.composer.set_text("queued draft for room A");
    app.show_room(1);
    while cmds.try_recv().is_ok() {}

    // Session enters error backoff (where SaveDraft could have been dropped), then recovers.
    app.on_matrix(MatrixEvent::SessionRestarting);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });

    let mut resent = Vec::new();
    while let Ok(cmd) = cmds.try_recv() {
        if let MatrixCmd::SaveDraft { room_id, text, .. } = cmd {
            resent.push((room_id, text));
        }
    }
    assert!(
        resent.contains(&("!a:x".to_owned(), "queued draft for room A".to_owned())),
        "SaveDraft queued before SessionRestarting must be re-sent on LoggedIn: {resent:?}"
    );
}

#[test]
fn text_send_tracking_acknowledges_across_room_switch_ignores_stale_sending_and_restores_on_failure()
 {
    use crate::action::Action;
    use crate::config::Config;
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
    use crate::model::{ItemRef, Message, SendState};

    let make_rooms = || {
        vec![
            RoomSummary {
                id: "!a:x".to_owned(),
                name: "Room A".to_owned(),
                category: RoomCategory::Room,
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
                encrypted: true,
                call_participants: 0,
                lineage: Default::default(),
            },
            RoomSummary {
                id: "!b:x".to_owned(),
                name: "Room B".to_owned(),
                category: RoomCategory::Room,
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
                encrypted: true,
                call_participants: 0,
                lineage: Default::default(),
            },
        ]
    };

    let (handle, mut cmds) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle),
        crate::theme::ColorScheme::Dark,
    );
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(make_rooms()));
    while cmds.try_recv().is_ok() {}

    let next_send_id = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| -> u64 {
        while let Ok(cmd) = rx.try_recv() {
            if let MatrixCmd::Send { send, .. } = cmd {
                return send;
            }
        }
        panic!("expected MatrixCmd::Send");
    };

    // 1. Room switch after send + TextQueued -> NOT restored on subsequent crash.
    app.composer.set_text("sent before switch");
    app.perform(Action::Send);
    let id1 = next_send_id(&mut cmds);
    assert_ne!(id1, 0);
    app.show_room(1);
    app.on_matrix(MatrixEvent::TextQueued(id1));
    app.on_worker_crashed(true);
    assert!(
        app.rooms[0].draft.is_empty(),
        "acknowledged send before room switch must NOT be restored on crash"
    );

    let (handle2, mut cmds2) = MatrixHandle::for_test();
    app.attach_worker(handle2);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.show_room(0);
    while cmds2.try_recv().is_ok() {}

    // 2. Unrelated older Sending message MUST NOT falsely acknowledge a new pending send.
    app.composer.set_text("brand new message");
    app.perform(Action::Send);
    let _id2 = next_send_id(&mut cmds2);
    let timeline_gen = app.generation;
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a:x".to_owned(),
        generation: timeline_gen,
        messages: vec![Message {
            id: "$old".to_owned(),
            item: Some(ItemRef::Event("$old".to_owned())),
            sender: "Alice".to_owned(),
            own: true,
            state: SendState::Sending,
            body: "older stuck message".to_owned(),
            ..Message::default()
        }],
        reached_start: true,
        detached: None,
    });
    app.on_matrix(MatrixEvent::SessionRestarting);
    assert_eq!(
        app.composer.text(),
        "brand new message",
        "older Sending message must NOT falsely acknowledge new send"
    );
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t.contains("restarting") && !t.contains("restarted")),
        "SessionRestarting toast must not say 'restarted' while restarting: {:?}",
        app.toast
    );

    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.composer.take();
    while cmds2.try_recv().is_ok() {}

    // 3. Failure without echo restores text into the RIGHT room even after room switch.
    app.composer.set_text("failed send text");
    app.perform(Action::Send);
    let id3 = next_send_id(&mut cmds2);
    app.show_room(1);
    app.on_matrix(MatrixEvent::TextNotSent {
        send: id3,
        reason: "Could not send: forbidden".to_owned(),
    });
    assert_eq!(
        app.rooms[0].draft, "failed send text",
        "failed send without echo must restore text into originating room"
    );
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t.starts_with("Could not send: forbidden")),
        "{:?}",
        app.toast
    );

    // 4. Two rapid sends in the same room: neither overwrites the other on crash.
    app.rooms[0].draft.clear();
    app.show_room(0);
    while cmds2.try_recv().is_ok() {}
    app.composer.set_text("first rapid msg");
    app.perform(Action::Send);
    let _id4 = next_send_id(&mut cmds2);
    app.composer.set_text("second rapid msg");
    app.perform(Action::Send);
    let _id5 = next_send_id(&mut cmds2);
    app.on_worker_crashed(true);
    assert!(
        app.composer.text().contains("first rapid msg")
            && app.composer.text().contains("second rapid msg"),
        "both rapid unacknowledged sends must be restored: {:?}",
        app.composer.text()
    );
}

/// Restoring a text send into a non-open room persists it: to `pending-drafts.json`
/// on quit if the worker crashed, or via `SaveDraft` immediately if the worker is live.
#[test]
fn restored_background_text_send_persists_on_crash_quit_and_live_error() {
    use crate::action::Action;
    use crate::config::Config;
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let make_rooms = || {
        vec![
            RoomSummary {
                id: "!a:x".to_owned(),
                name: "Room A".to_owned(),
                category: RoomCategory::Room,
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
                encrypted: true,
                call_participants: 0,
                lineage: Default::default(),
            },
            RoomSummary {
                id: "!b:x".to_owned(),
                name: "Room B".to_owned(),
                category: RoomCategory::Room,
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
                encrypted: true,
                call_participants: 0,
                lineage: Default::default(),
            },
        ]
    };

    // 1. Send in A, switch to B, crash, quit -> quit payload holds A's text (not "").
    let (h1, _c1) = MatrixHandle::for_test();
    let mut app1 = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h1),
        crate::theme::ColorScheme::Dark,
    );
    app1.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app1.on_matrix(MatrixEvent::Rooms(make_rooms()));
    app1.composer.set_text("important message in A");
    app1.perform(Action::Send);
    app1.show_room(1);
    app1.on_worker_crashed(false);
    assert!(
        app1.toast
            .as_ref()
            .is_some_and(|(t, _)| t.contains("unsent message was kept")),
        "stopped crash must still tell the user when unsent text was kept: {:?}",
        app1.toast
    );
    let payload = app1
        .take_unsaved_drafts_for_quit()
        .expect("restored background draft must be written on quit");
    assert!(
        payload
            .drafts
            .iter()
            .any(|d| d.room_id == "!a:x" && d.text == "important message in A"),
        "quit drafts must contain A's restored text, got {:?}",
        payload.drafts
    );

    // 2. Send in A, switch to B, error outcome while live -> SaveDraft(A, text) sent.
    let (h2, mut c2) = MatrixHandle::for_test();
    let mut app2 = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h2),
        crate::theme::ColorScheme::Dark,
    );
    app2.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app2.on_matrix(MatrixEvent::Rooms(make_rooms()));
    while c2.try_recv().is_ok() {}
    app2.composer.set_text("live failed text in A");
    app2.perform(Action::Send);
    let mut send_id = 0;
    while let Ok(cmd) = c2.try_recv() {
        if let MatrixCmd::Send { send: id, .. } = cmd {
            send_id = id;
        }
    }
    app2.show_room(1);
    while c2.try_recv().is_ok() {}
    app2.on_matrix(MatrixEvent::TextNotSent {
        send: send_id,
        reason: "Could not send: forbidden".to_owned(),
    });
    let mut saved = Vec::new();
    while let Ok(cmd) = c2.try_recv() {
        if let MatrixCmd::SaveDraft { room_id, text, .. } = cmd {
            saved.push((room_id, text));
        }
    }
    assert!(
        saved
            .iter()
            .any(|(r, t)| r == "!a:x" && t == "live failed text in A"),
        "live error restore into background room must emit SaveDraft: {saved:?}"
    );
}

/// A text sent in one room comes back into it after a crash while another room is
/// open whose stored draft has not been reported yet: that open room's draft is
/// neither erased on reconnect nor written as empty at a quit while down.
#[test]
fn restoring_a_send_into_a_background_room_never_erases_the_open_rooms_unseen_draft() {
    use crate::action::Action;
    use crate::config::Config;
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let room = |id: &str, name: &str| RoomSummary {
        id: id.to_owned(),
        name: name.to_owned(),
        category: RoomCategory::Room,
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
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    };
    let crashed_in_b = || {
        let (h1, _c1) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h1),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![
            room("!a:x", "Room A"),
            room("!b:x", "Room B"),
        ]));
        app.composer.set_text("on my way");
        app.perform(Action::Send);
        // B opens; its stored draft would come with the worker's answer, which the
        // crash cuts off. The main loop's next tick looks at B's empty composer, as
        // it does after everything the user does.
        app.show_room(1);
        app.on_tick();
        app.on_worker_crashed(true);
        assert_eq!(app.room_id().as_deref(), Some("!b:x"));
        assert!(app.composer.is_empty());
        app
    };

    // Reconnect: A's text is saved again, B's unseen draft is left alone.
    let mut app = crashed_in_b();
    let (h2, mut c2) = MatrixHandle::for_test();
    app.attach_worker(h2);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    let mut saves = Vec::new();
    while let Ok(cmd) = c2.try_recv() {
        if let MatrixCmd::SaveDraft { room_id, text, .. } = cmd {
            saves.push((room_id, text));
        }
    }
    assert!(
        saves.contains(&("!a:x".to_owned(), "on my way".to_owned())),
        "the restored text must be saved for A: {saves:?}"
    );
    assert!(
        !saves.iter().any(|(room_id, _)| room_id == "!b:x"),
        "B's stored draft was never seen, so nothing may be saved over it: {saves:?}"
    );

    // A quit while down writes A's text and nothing for B.
    let mut app = crashed_in_b();
    let payload = app
        .take_unsaved_drafts_for_quit()
        .expect("the restored text must be written at quit");
    assert!(
        payload
            .drafts
            .iter()
            .any(|d| d.room_id == "!a:x" && d.text == "on my way"),
        "{:?}",
        payload.drafts
    );
    assert!(
        !payload.drafts.iter().any(|d| d.room_id == "!b:x"),
        "an empty draft for B would erase its stored one at the next start: {:?}",
        payload.drafts
    );
}

/// Logged in with rooms A and B, A open: files go out in A, one send for each of
/// `captions` (with it as their caption), then `after` runs, then the worker crashes.
fn files_sent_in_a(captions: &[&str], after: &dyn Fn(&mut App)) -> App {
    use crate::config::Config;
    use crate::matrix::{MatrixEvent, MatrixHandle};
    use crate::upload::{Chosen, Source};

    let (h1, _c1) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h1),
        crate::theme::ColorScheme::Dark,
    );
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        listed_room("!a:x", "Room A"),
        listed_room("!b:x", "Room B"),
    ]));
    for (n, caption) in captions.iter().enumerate() {
        let name = format!("venue-{n}.jpg");
        app.composer.set_text(caption);
        app.attach_files(vec![Chosen {
            source: Source::Bytes {
                name: name.clone(),
                mime: "image/jpeg".to_owned(),
                data: vec![1, 2, 3, u8::try_from(n).unwrap()].into(),
                small: None,
                video: None,
            },
            name,
            size: 4,
        }]);
        assert!(app.send_attachments());
        assert!(app.composer.is_empty(), "the caption went with the files");
    }
    after(&mut app);
    app.on_worker_crashed(false);
    app
}

/// The caption of files handed to the worker comes back with them after a crash,
/// also when their room is no longer open (its draft keeps it: a reconnect saves it,
/// a quit while down writes it) and when the user has typed in it again (merged).
#[test]
fn a_crash_returns_a_file_sends_caption_to_a_room_not_open_or_typed_in() {
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};

    const CAPTION: &str = "the venue, from the north side";
    let sent_in_a = |after: &dyn Fn(&mut App)| files_sent_in_a(&[CAPTION], after);
    let open_b = |app: &mut App| {
        app.show_room(1);
        app.on_tick();
    };

    // A is no longer open: a quit while down writes the caption as A's draft.
    let mut app = sent_in_a(&open_b);
    let payload = app
        .take_unsaved_drafts_for_quit()
        .expect("the caption must be written at quit");
    assert!(
        payload
            .drafts
            .iter()
            .any(|d| d.room_id == "!a:x" && d.text == CAPTION),
        "{:?}",
        payload.drafts
    );

    // A is no longer open: a reconnect saves the caption as A's draft.
    let mut app = sent_in_a(&open_b);
    let (h2, mut c2) = MatrixHandle::for_test();
    app.attach_worker(h2);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    let mut saves = Vec::new();
    while let Ok(cmd) = c2.try_recv() {
        if let MatrixCmd::SaveDraft { room_id, text, .. } = cmd {
            saves.push((room_id, text));
        }
    }
    assert!(
        saves.contains(&("!a:x".to_owned(), CAPTION.to_owned())),
        "the caption must be saved for A: {saves:?}"
    );

    // A stays open and the user typed in it again: the caption is merged in.
    let app = sent_in_a(&|app: &mut App| {
        app.composer.set_text("and the car park");
        app.note_draft();
    });
    assert_eq!(app.room_id().as_deref(), Some("!a:x"));
    assert!(
        app.composer.text().contains(CAPTION) && app.composer.text().contains("and the car park"),
        "{:?}",
        app.composer.text()
    );
}

/// A caption that comes back while an edit is under way in its room goes where the
/// draft the edit put aside waits, not into the edit: it is kept as the room's draft,
/// and ending the edit brings it back to the composer.
#[test]
fn a_crash_during_an_edit_keeps_a_file_sends_caption_for_after_the_edit() {
    use crate::app::ComposeMode;

    const CAPTION: &str = "the venue, from the north side";
    const EDITED: &str = "see you at eight";
    let editing = |app: &mut App| app.begin_edit(0, EDITED);

    let app = files_sent_in_a(&[CAPTION], &editing);
    assert!(matches!(app.compose_mode, ComposeMode::Edit(_)));
    assert_eq!(app.composer.text(), EDITED, "the edit is left as it was");

    // A quit while down writes the caption as A's draft.
    let mut quitting = files_sent_in_a(&[CAPTION], &editing);
    let payload = quitting
        .take_unsaved_drafts_for_quit()
        .expect("the caption must be written at quit");
    assert!(
        payload
            .drafts
            .iter()
            .any(|d| d.room_id == "!a:x" && d.text == CAPTION),
        "{:?}",
        payload.drafts
    );

    // Ending the edit brings it back.
    let mut app = app;
    app.perform(Action::CancelCompose);
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert_eq!(app.composer.text(), CAPTION);
}

/// During an edit begun over a command, a returned caption waits where a stored draft
/// would: behind `/upload`, as the caption of the file it asks for; behind another
/// command, kept aside until the command is sent or given up. Either way it is the
/// room's draft meanwhile, and the command comes back as it was when the edit ends.
#[test]
fn a_crash_during_an_edit_over_a_command_keeps_a_file_sends_caption_aside() {
    const CAPTION: &str = "the venue, from the north side";
    for command in ["/upload ", "/me waves"] {
        let editing_over = |app: &mut App| {
            app.composer.set_text(command);
            app.begin_edit(0, "see you at eight");
        };
        let scope = ("!a:x".to_owned(), None);

        let mut app = files_sent_in_a(&[CAPTION], &editing_over);
        assert_eq!(app.draft_text(&scope), CAPTION, "behind {command:?}");
        if command.starts_with("/upload") {
            assert_eq!(app.attach.stashed(&scope), CAPTION);
        }
        let payload = app
            .take_unsaved_drafts_for_quit()
            .expect("the caption must be written at quit");
        assert!(
            payload
                .drafts
                .iter()
                .any(|d| d.room_id == "!a:x" && d.text == CAPTION),
            "behind {command:?}: {:?}",
            payload.drafts
        );

        let mut app = files_sent_in_a(&[CAPTION], &editing_over);
        app.perform(Action::CancelCompose);
        assert_eq!(app.composer.text(), command);
        assert_eq!(app.draft_text(&scope), CAPTION, "behind {command:?}");
    }
}

/// Captions of several sends come back in the order the text of sends does: the
/// oldest on top.
#[test]
fn a_crash_returns_the_captions_of_several_sends_oldest_first() {
    const FIRST: &str = "the venue, from the north side";
    const SECOND: &str = "and the car park behind it";

    let app = files_sent_in_a(&[FIRST, SECOND], &|_: &mut App| {});
    assert_eq!(app.composer.text(), format!("{FIRST}\n\n{SECOND}"));
    let names: Vec<&str> = app
        .attachments()
        .iter()
        .map(|file| file.name.as_str())
        .collect();
    assert_eq!(
        names,
        ["venue-0.jpg", "venue-1.jpg"],
        "the files keep their order"
    );

    // Two text sends in flight come back the same way.
    let (h1, _c1) = crate::matrix::MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &crate::config::Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h1),
        crate::theme::ColorScheme::Dark,
    );
    app.on_matrix(crate::matrix::MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(crate::matrix::MatrixEvent::Rooms(vec![listed_room(
        "!a:x", "Room A",
    )]));
    for text in [FIRST, SECOND] {
        app.composer.set_text(text);
        app.perform(Action::Send);
        assert!(app.composer.is_empty());
    }
    app.on_worker_crashed(false);
    assert_eq!(app.composer.text(), format!("{FIRST}\n\n{SECOND}"));
}

/// The number of the last message handed to the worker.
fn last_text_send(
    commands: &mut tokio::sync::mpsc::UnboundedReceiver<crate::matrix::MatrixCmd>,
) -> u64 {
    let mut last = None;
    while let Ok(command) = commands.try_recv() {
        if let crate::matrix::MatrixCmd::Send { send, .. } = command {
            last = Some(send);
        }
    }
    last.expect("a message was handed to the worker")
}

/// A message and the caption of files sent before or after it come back in the order
/// they were sent, whichever kind each is: the oldest on top.
#[test]
fn a_crash_returns_messages_and_captions_in_the_order_they_were_sent() {
    use crate::upload::{Chosen, Source};
    const MESSAGE: &str = "we meet at the venue";
    const CAPTION: &str = "the venue, from the north side";

    let send_message = |app: &mut App| {
        app.composer.set_text(MESSAGE);
        app.perform(Action::Send);
    };
    let send_files = |app: &mut App| {
        app.composer.set_text(CAPTION);
        app.attach_files(vec![Chosen {
            source: Source::Bytes {
                name: "venue.jpg".to_owned(),
                mime: "image/jpeg".to_owned(),
                data: vec![1, 2, 3].into(),
                small: None,
                video: None,
            },
            name: "venue.jpg".to_owned(),
            size: 3,
        }]);
        assert!(app.send_attachments());
    };

    let (mut app, _commands) = logged_in_to_a_and_b();
    send_message(&mut app);
    send_files(&mut app);
    assert!(app.composer.is_empty());
    app.on_worker_crashed(false);
    assert_eq!(app.composer.text(), format!("{MESSAGE}\n\n{CAPTION}"));

    let (mut app, _commands) = logged_in_to_a_and_b();
    send_files(&mut app);
    send_message(&mut app);
    assert!(app.composer.is_empty());
    app.on_worker_crashed(false);
    assert_eq!(app.composer.text(), format!("{CAPTION}\n\n{MESSAGE}"));
}

/// Files sent together, of which the first was in the send queue with the caption
/// when the worker crashed: the others come back to the composer, and the caption
/// does not (it went with the first). The answer of the stopped send comes before
/// the crash is told. Before, they were let go, and the toast that told of them was
/// hidden by the crash's.
#[test]
fn a_crash_part_way_through_a_send_of_files_gives_back_only_those_not_sent() {
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use crate::upload::{Chosen, Source};

    let (mut app, mut commands) = logged_in_to_a_and_b();
    app.composer.set_text("the venue, from the north side");
    app.attach_files(
        (0..3u8)
            .map(|n| Chosen {
                source: Source::Bytes {
                    name: format!("venue-{n}.jpg"),
                    mime: "image/jpeg".to_owned(),
                    data: vec![1, 2, 3, n].into(),
                    small: None,
                    video: None,
                },
                name: format!("venue-{n}.jpg"),
                size: 4,
            })
            .collect(),
    );
    assert!(app.send_attachments());
    let mut sends = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if let MatrixCmd::SendFiles { send, .. } = command {
            sends.push(send);
        }
    }
    let [send] = sends.try_into().expect("one send of the files");

    app.on_matrix(MatrixEvent::WorkerCrashing);
    app.on_matrix(MatrixEvent::FilesPartlySent {
        send,
        from: 1,
        reason: "The connection stopped before it was sent".to_owned(),
    });
    app.on_matrix(MatrixEvent::WorkerCrashed);

    let names: Vec<&str> = app
        .attachments()
        .iter()
        .map(|file| file.name.as_str())
        .collect();
    assert_eq!(names, ["venue-1.jpg", "venue-2.jpg"]);
    assert_eq!(app.composer.text(), "", "the caption went with the first");
    assert_eq!(
        app.toast.as_ref().map(|(text, _)| text.as_str()),
        Some("Connection stopped; attached files were returned to the composer")
    );
}

/// A message given back at a crash comes back once: the answer the stopped worker
/// still gives for it (that it was not sent) finds nothing to give back.
#[test]
fn a_message_given_back_at_a_crash_is_not_given_back_again_by_a_late_answer() {
    use crate::matrix::MatrixEvent;
    const MESSAGE: &str = "we meet at the venue";

    let (mut app, mut commands) = logged_in_to_a_and_b();
    app.composer.set_text(MESSAGE);
    app.perform(Action::Send);
    let send = last_text_send(&mut commands);
    app.on_worker_crashed(true);
    assert_eq!(app.composer.text(), MESSAGE);
    // The user writes it anew.
    const ANEW: &str = "we meet at the station";
    app.composer.set_text(ANEW);

    app.on_matrix(MatrixEvent::TextNotSent {
        send,
        reason: "Could not send: not connected".to_owned(),
    });
    assert_eq!(app.composer.text(), ANEW, "given back once");
    let (handle, _commands) = crate::matrix::MatrixHandle::for_test();
    app.attach_worker(handle);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_worker_crashed(false);
    assert_eq!(app.composer.text(), ANEW, "nor at the next crash");
}

/// A message out when the session ends in a soft logout is kept for after it once,
/// also where the store was last given it with the draft (it was written there until
/// the send queue held it).
#[test]
fn a_message_out_at_a_soft_logout_is_kept_once() {
    use crate::matrix::{MatrixEvent, ReauthKind, ReauthTarget};
    const MESSAGE: &str = "we meet at the venue";

    let (mut app, _commands) = logged_in_to_a_and_b();
    app.composer.set_text(MESSAGE);
    app.perform(Action::Send);
    // Room A left: the store is given A's draft, the message above nothing.
    app.show_room(1);
    app.on_matrix(MatrixEvent::NeedReauth {
        target: ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: "@alice:x".into(),
            device_id: "DEV1".into(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        reason: "session expired".into(),
    });
    let kept = app
        .take_unsaved_drafts_for_quit()
        .expect("the message must be kept");
    let in_a: Vec<&str> = kept
        .drafts
        .iter()
        .filter(|draft| draft.room_id == "!a:x")
        .map(|draft| draft.text.as_str())
        .collect();
    assert_eq!(in_a, [MESSAGE]);
}

/// A message out at a soft logout is kept above what is being written in its
/// conversation, also when that begins with the message's words: the composer's text
/// never holds the message.
#[test]
fn a_message_out_at_a_soft_logout_is_kept_above_a_draft_that_begins_with_it() {
    use crate::matrix::{MatrixEvent, ReauthKind, ReauthTarget};

    let (mut app, _commands) = logged_in_to_a_and_b();
    app.composer.set_text("ok");
    app.perform(Action::Send);
    app.composer.set_text("ok, and bring the keys");
    app.on_matrix(MatrixEvent::NeedReauth {
        target: ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: "@alice:x".into(),
            device_id: "DEV1".into(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        reason: "session expired".into(),
    });
    let kept = app
        .take_unsaved_drafts_for_quit()
        .expect("the message must be kept");
    let in_a: Vec<&str> = kept
        .drafts
        .iter()
        .filter(|draft| draft.room_id == "!a:x")
        .map(|draft| draft.text.as_str())
        .collect();
    assert_eq!(in_a, ["ok\n\nok, and bring the keys"]);
}
