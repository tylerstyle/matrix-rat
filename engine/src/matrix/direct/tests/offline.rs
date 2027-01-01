//! What the app does by itself, without a worker: nothing goes past the send queue while there is no
//! connection, and a second try gets the number of the first.

use std::path::PathBuf;

use tokio::sync::mpsc::UnboundedReceiver;

use super::stage::*;
use crate::action::Action;
use crate::app::App;
use crate::config::Config;
use crate::input::KeyCode;
use crate::matrix::spaces::fake;
use crate::matrix::{
    Attempt, DirectSend, MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary,
    SyncStatus, SyncTrouble,
};
use crate::model::Message;

fn room_summary(id: &str, name: &str) -> RoomSummary {
    RoomSummary {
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
        encrypted: false,
        call_participants: 0,
        lineage: Default::default(),
    }
}

/// An app without a worker, with a message selected that can be forwarded to "Target", and what it
/// tells the worker.
fn app_at_a_message() -> (App, UnboundedReceiver<MatrixCmd>) {
    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: fake::ME.to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        room_summary(SRC, "Source"),
        room_summary(ROOM, "Target"),
    ]));
    open_room_in_app(&mut app, SRC);
    let mut generation = 1;
    while let Ok(cmd) = commands.try_recv() {
        if let MatrixCmd::OpenRoom {
            room_id,
            generation: g,
        } = cmd
            && room_id == SRC
        {
            generation = g;
        }
    }
    app.on_matrix(MatrixEvent::Timeline {
        room_id: SRC.to_owned(),
        generation,
        messages: vec![crate::model::Message {
            id: SRC_TEXT.to_owned(),
            item: Some(crate::model::ItemRef::Event(SRC_TEXT.to_owned())),
            sender: "alice".to_owned(),
            sender_id: Some(fake::ME.to_owned()),
            body: "forward me".to_owned(),
            ..Default::default()
        }],
        reached_start: true,
        detached: None,
    });
    while commands.try_recv().is_ok() {}
    app.perform(Action::SelectOlder);
    (app, commands)
}

/// Forwarding while the connection is down (`Offline`, `Error`, or `Stopped`, with a running
/// worker) must refuse at once with a toast before the picker opens and on room choice, while
/// `NoAnswer` still opens the picker.
#[test]
fn forward_while_offline_refuses_immediately() {
    let (mut app, mut commands) = app_at_a_message();
    let down_states: [fn() -> SyncStatus; 3] = [
        || SyncStatus::Offline,
        || SyncStatus::Error("lost".to_owned()),
        || SyncStatus::Stopped,
    ];
    for make_down in down_states {
        let label = format!("{:?}", make_down());

        // Case 1: already down before opening the forward picker -> refuses with toast.
        app.toast = None;
        app.on_matrix(MatrixEvent::Sync(make_down()));
        app.perform(Action::ForwardMessage);
        assert!(
            app.modal.is_none(),
            "forward picker opened while sync was {label}"
        );
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|(text, _)| !text.trim().is_empty()),
            "refusing forward before picker showed no toast for {label}"
        );

        // Case 2: picker opened while synced, then sync goes down before choosing room.
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
        app.perform(Action::ForwardMessage);
        assert!(
            app.modal.is_some(),
            "forward picker did not open while Synced"
        );
        app.toast = None;
        app.on_matrix(MatrixEvent::Sync(make_down()));
        type_text(&mut app, "Target");
        app.on_event(key_press(KeyCode::Enter));
        let forwarded = std::iter::from_fn(|| commands.try_recv().ok())
            .filter(|cmd| matches!(cmd, MatrixCmd::Forward { .. }))
            .count();
        assert_eq!(
            forwarded, 0,
            "forward sent a command while sync was {label}"
        );
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|(text, _)| !text.trim().is_empty()),
            "refusing forward on room choice showed no toast for {label}"
        );
        app.modal = None;
    }

    // `NoAnswer` still allows opening the forward picker.
    app.on_matrix(MatrixEvent::Sync(SyncStatus::NoAnswer));
    app.perform(Action::ForwardMessage);
    assert!(
        app.modal.is_some(),
        "forward picker refused while sync was NoAnswer"
    );
}

/// The sync failed; `answered`: with an error of the server's.
fn sync_failed(app: &mut App, answered: bool) {
    app.on_matrix(MatrixEvent::SyncTrouble(SyncTrouble {
        why: "HTTP 500".to_owned(),
        at: "07:20".to_owned(),
        in_a_row: 3,
        reload: false,
        answered,
    }));
}

/// A server whose sync fails with an error is there, and the bar says offline all the same. Until the
/// network goes, or the sync fails for want of an answer.
#[test]
fn a_server_that_answers_the_sync_with_an_error_is_asked_all_the_same() {
    let (mut app, mut commands) = app_at_a_message();
    let opens = |app: &mut App| {
        app.perform(Action::ForwardMessage);
        app.modal.take().is_some()
    };
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Offline));
    sync_failed(&mut app, true);
    app.perform(Action::ForwardMessage);
    type_text(&mut app, "Target");
    app.on_event(key_press(KeyCode::Enter));
    let forwarded = std::iter::from_fn(|| commands.try_recv().ok())
        .any(|command| matches!(command, MatrixCmd::Forward { .. }));
    assert!(forwarded, "{:?}", app.toast);

    app.on_matrix(MatrixEvent::Sync(SyncStatus::Stopped));
    assert!(!opens(&mut app), "the sync has stopped");
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Offline));
    assert!(opens(&mut app));
    app.network_gone();
    assert!(!opens(&mut app), "the network is gone");
    sync_failed(&mut app, true);
    assert!(opens(&mut app));
    sync_failed(&mut app, false);
    assert!(!opens(&mut app), "the server did not answer");
}

/// What the server answered before its sync came through again, or before a new session began, says
/// nothing of a failure that comes after that.
#[test]
fn an_answer_of_the_server_is_old_once_the_sync_is_through_or_a_session_begins() {
    let begins = MatrixEvent::LoggedIn {
        user_id: fake::ME.to_owned(),
    };
    for news in [MatrixEvent::Sync(SyncStatus::Synced), begins] {
        let (mut app, _commands) = app_at_a_message();
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Offline));
        sync_failed(&mut app, true);
        assert!(!app.connection_lost());
        let what = format!("{news:?}");
        app.on_matrix(news);
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Offline));
        assert!(app.connection_lost(), "{what}");
    }
}

/// Such a server sends no rooms either: nobody waits for them without an end.
#[test]
fn an_account_without_rooms_does_not_wait_for_a_server_whose_sync_fails() {
    let (handle, _commands) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: fake::ME.to_owned(),
    });
    assert!(app.initial_sync_pending());
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Offline));
    sync_failed(&mut app, true);
    assert!(!app.initial_sync_pending());
}

/// The same for the end of a poll, which has no second step.
#[test]
fn a_poll_is_not_ended_while_there_is_no_connection() {
    let (mut app, mut commands) = app_at_a_message();
    app.rooms
        .iter_mut()
        .find(|room| room.id == SRC)
        .unwrap()
        .messages[0] = poll_message();
    for (status, ends) in [
        (SyncStatus::Offline, false),
        (SyncStatus::Error("lost".to_owned()), false),
        (SyncStatus::Stopped, false),
        (SyncStatus::NoAnswer, true),
        (SyncStatus::Synced, true),
    ] {
        let label = format!("{status:?}");
        app.on_matrix(MatrixEvent::Sync(status));
        while commands.try_recv().is_ok() {}
        app.toast = None;
        app.end_poll(0);
        let toast = app.toast.as_ref().map(|(text, _)| text.as_str());
        let says = match ends {
            true => "Ending the poll…",
            false => "Not connected; cannot end poll right now",
        };
        assert_eq!(toast, Some(says), "{label}");
        let ended = std::iter::from_fn(|| commands.try_recv().ok())
            .any(|command| matches!(command, MatrixCmd::EndPoll { .. }));
        assert_eq!(ended, ends, "{label}");
    }
}

fn poll_message() -> Message {
    Message {
        id: POLL.to_owned(),
        item: Some(crate::model::ItemRef::Event(POLL.to_owned())),
        sender: "alice".to_owned(),
        sender_id: Some(fake::ME.to_owned()),
        own: true,
        poll: Some(Default::default()),
        ..Default::default()
    }
}

/// A second try can come to nothing on its way to the server without a word of that: the
/// connection starts anew, the worker crashes, the room is gone. The third still has the number.
#[test]
fn a_second_try_that_nobody_hears_of_again_does_not_use_up_the_number() {
    let (mut app, mut commands) = app_at_a_message();
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    let mut forwarded = |app: &mut App| {
        app.perform(Action::ForwardMessage);
        type_text(app, "Target");
        app.on_event(key_press(KeyCode::Enter));
        let mut said = std::iter::from_fn(|| commands.try_recv().ok());
        let number = said.find_map(|command| match command {
            MatrixCmd::Forward { number, .. } => Some(number),
            _ => None,
        });
        number.expect("it is forwarded")
    };
    let attempt = || Attempt {
        send: DirectSend::Forward {
            from_room_id: SRC.to_owned(),
            event_id: SRC_TEXT.to_owned(),
            to_room_id: ROOM.to_owned(),
        },
        number: "first".to_owned(),
    };
    assert_eq!(forwarded(&mut app), None);
    app.on_matrix(MatrixEvent::TryEnded {
        attempt: attempt(),
        open: true,
    });
    for _ in 0..2 {
        assert_eq!(forwarded(&mut app).as_deref(), Some("first"));
    }
    app.on_matrix(MatrixEvent::TryEnded {
        attempt: attempt(),
        open: false,
    });
    assert_eq!(forwarded(&mut app), None);
}
