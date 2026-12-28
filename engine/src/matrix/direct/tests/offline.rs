//! Nothing is forwarded while there is no connection: the app says so at once.

use std::path::PathBuf;

use super::stage::*;
use crate::action::Action;
use crate::app::App;
use crate::config::Config;
use crate::input::KeyCode;
use crate::matrix::spaces::fake;
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary, SyncStatus};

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

/// Forwarding while the connection is down (`Offline`, `Error`, or `Stopped`, with a running
/// worker) must refuse at once with a toast before the picker opens and on room choice, while
/// `NoAnswer` still opens the picker.
#[test]
#[ignore = "the app does not look at the connection before a forward yet"]
fn forward_while_offline_refuses_immediately() {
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
