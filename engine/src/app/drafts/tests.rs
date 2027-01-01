use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::action::{Action, Pane};
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};
use crate::model::{ItemRef, Message, Room};

pub(super) fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

pub(super) fn type_text(app: &mut App, text: &str) {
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
pub(super) fn connected() -> (App, UnboundedReceiver<MatrixCmd>) {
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
pub(super) fn saves(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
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

pub(super) fn stored(room_id: &str, text: &str) -> MatrixEvent {
    MatrixEvent::Draft {
        room_id: room_id.to_owned(),
        thread: None,
        text: text.to_owned(),
    }
}

/// Nothing was saved, by a pause in typing, by leaving the room or by quitting.
pub(super) fn nothing_is_written(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>) {
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(commands), Vec::<String>::new(), "after a pause");
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(commands), Vec::<String>::new(), "on leaving");
    app.perform(Action::OpenRoom(0));
    app.shut_down_worker();
    assert_eq!(saves(commands), Vec::<String>::new(), "at quit");
}

pub(super) fn listed(id: &str) -> crate::matrix::RoomSummary {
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
pub(super) fn forgotten(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
    let mut seen = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if let MatrixCmd::ForgetDrafts { room_id, threads } = command {
            seen.push(format!("{room_id}[{}]", threads.join(",")));
        }
    }
    seen
}

/// The worker says the send queue holds the message sent last.
pub(super) fn queued(app: &mut App) {
    let send = app.drafts.last_send();
    app.on_matrix(MatrixEvent::TextQueued(send));
}

/// The store says it could not keep a conversation's draft, as it was last handed over.
pub(super) fn refused(app: &mut App, room_id: &str) {
    let save = app.hand_over_for_test(room_id, None);
    app.on_matrix(MatrixEvent::DraftNotSaved {
        room_id: room_id.to_owned(),
        thread: None,
        save,
    });
}

/// The store says it has a conversation's draft, as it was last handed over.
pub(super) fn taken(app: &mut App, room_id: &str) {
    let save = app.hand_over_for_test(room_id, None);
    app.on_matrix(MatrixEvent::DraftSaved {
        room_id: room_id.to_owned(),
        thread: None,
        save,
    });
}

/// The store has taken every draft that was handed to it so far.
pub(super) fn all_taken(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>) {
    while let Ok(command) = commands.try_recv() {
        let (thread, command) = match command {
            MatrixCmd::InThread { root, command } => (Some(root), *command),
            command => (None, command),
        };
        if let MatrixCmd::SaveDraft { room_id, save, .. } = command {
            app.on_matrix(MatrixEvent::DraftSaved {
                room_id,
                thread,
                save,
            });
        }
    }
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
        save: 1,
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

/// A room of the list, as the worker reports it.
pub(super) fn listed_room(id: &str, name: &str) -> crate::matrix::RoomSummary {
    crate::matrix::RoomSummary {
        id: id.to_owned(),
        name: name.to_owned(),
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
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    }
}

/// An app logged in to rooms A and B, with A open, whose worker's commands are kept.
pub(super) fn logged_in_to_a_and_b() -> (
    App,
    tokio::sync::mpsc::UnboundedReceiver<crate::matrix::MatrixCmd>,
) {
    let (handle, commands) = crate::matrix::MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &crate::config::Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle),
        crate::theme::ColorScheme::Dark,
    );
    app.on_matrix(crate::matrix::MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(crate::matrix::MatrixEvent::Rooms(vec![
        listed_room("!a:x", "Room A"),
        listed_room("!b:x", "Room B"),
    ]));
    (app, commands)
}
