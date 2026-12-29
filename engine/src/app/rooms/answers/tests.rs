use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::question::About;
use crate::app::rooms::tests::{
    CHAT, ROOM, answer, answer_opened, connected, find, info, key, new_popup, public_preview,
    screen, sent, summary, type_text, with_info, with_invite,
};
use crate::input::KeyCode;
use crate::manage::{Click, Confirm, InfoRow, Stage};
use crate::matrix::{
    Change, ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, RoomCategory, RoomSummary,
};
use crate::modal::Modal;
use crate::way_out::WayOut;
use tokio::sync::mpsc::UnboundedReceiver;

/// Joining by address: Ctrl-N's "Join a room" with `address` typed, the room's
/// preview answered (a public room), and its Join pressed.
fn join_by_address(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>, address: &str) {
    app.perform(Action::Manage(Click::Stage(Stage::Browse)));
    type_text(app, address);
    app.on_event(key(KeyCode::Enter));
    // What the test had the server do before is not looked at here.
    let request = sent(commands)
        .into_iter()
        .find_map(|command| match command {
            ManageCmd::Preview { request, .. } => Some(request),
            _ => None,
        })
        .expect("the room's preview is asked for");
    answer(
        app,
        ManageEvent::Preview {
            request,
            result: Ok(Box::new(public_preview(address))),
        },
    );
    app.on_event(key(KeyCode::Enter));
}

#[test]
fn answers_without_a_popup_do_not_get_lost_or_reopen_anything() {
    let (mut app, _terminal, mut commands) = connected();
    // The form was closed while the server was still busy.
    join_by_address(&mut app, &mut commands, "#slow:example.org");
    assert!(new_popup(&app).busy.is_some());
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    sent(&mut commands);
    answer_opened(&mut app, Err("Could not join: not allowed".into()));
    assert_eq!(app.toast.as_ref().unwrap().0, "Could not join: not allowed");
    // Another popup is not closed by a late answer.
    app.perform(Action::OpenSettings);
    answer_opened(&mut app, Ok(CHAT.into()));
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
    // Nor does it take the user anywhere: the form was closed.
    assert_eq!(app.room().unwrap().id, ROOM);
    assert_eq!(
        app.toast.as_ref().unwrap().0,
        "Done: the room is in your room list"
    );
    // Nor does one popup open over another.
    app.perform(Action::NewRoom);
    app.perform(Action::RoomInfo);
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
}

#[test]
fn late_answers_touch_only_who_asked() {
    let (mut app, _terminal, mut commands) = connected();
    // A slow join whose form was closed.
    join_by_address(&mut app, &mut commands, "#slow:example.org");
    let old = app.manage.requests;
    app.on_event(key(KeyCode::Esc));
    sent(&mut commands);
    // Meanwhile the room info is busy with something else.
    with_info(&mut app, &mut commands);
    type_text(&mut app, "bob");
    app.on_event(key(KeyCode::Delete));
    app.is_seen();
    app.on_event(key(KeyCode::Delete));
    assert_eq!(info(&app).busy, Some("Removing…"));
    // The join comes through: nothing closes, nothing jumps, the wait goes on.
    answer(
        &mut app,
        ManageEvent::Opened {
            request: old,
            result: Ok("!slow:example.org".into()),
        },
    );
    assert_eq!(info(&app).busy, Some("Removing…"));
    assert!(app.manage.pending_open.is_none());
    // Or it fails: said in passing, not in the view of another room.
    answer(
        &mut app,
        ManageEvent::Opened {
            request: old,
            result: Err("Could not join: not allowed".into()),
        },
    );
    assert!(info(&app).error.is_none() && info(&app).busy.is_some());
    assert_eq!(app.toast.as_ref().unwrap().0, "Could not join: not allowed");
    // Answers about other changes or other rooms are not the one awaited.
    for (room_id, change) in [(ROOM, Change::Name), (CHAT, Change::Name)] {
        answer(
            &mut app,
            ManageEvent::Done {
                room_id: room_id.into(),
                change,
                result: Err("no".into()),
            },
        );
        assert!(info(&app).busy.is_some() && info(&app).error.is_none());
    }
    answer(
        &mut app,
        ManageEvent::Left {
            room_id: CHAT.into(),
            way: WayOut::Leave,
            result: Ok(()),
        },
    );
    assert_eq!(info(&app).busy, Some("Removing…"));
    let request = app.manage.requests;
    answer(
        &mut app,
        ManageEvent::StepDone {
            request,
            room_id: ROOM.into(),
            change: Change::Kick,
            result: Ok(()),
        },
    );
    assert!(info(&app).busy.is_none());
    // A second form does not take the first one's answer for its own.
    app.on_event(key(KeyCode::F(4)));
    join_by_address(&mut app, &mut commands, "#other:example.org");
    answer(
        &mut app,
        ManageEvent::Opened {
            request: old,
            result: Err("Could not join: not found".into()),
        },
    );
    assert!(new_popup(&app).busy.is_some() && new_popup(&app).error.is_none());
    answer_opened(&mut app, Err("Could not join: not found".into()));
    assert!(new_popup(&app).busy.is_none() && new_popup(&app).error.is_some());
}

#[test]
fn room_info_follows_the_room_list() {
    let (mut app, mut terminal, mut commands) = connected();
    with_invite(&mut app);
    app.perform(Action::Focus(Pane::Sidebar));
    while app.cursor_room().map(|i| app.rooms[i].id.as_str()) != Some("!inv:example.org") {
        app.perform(Action::SidebarUp);
    }
    app.on_event(key(KeyCode::F(4)));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.window_asks(), Some(About::Row(Confirm::Leave)));
    find(&screen(&mut app, &mut terminal), "Decline invitation");
    // Accepted elsewhere: it is a room now, and nothing stays armed.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        summary(CHAT, "bob", RoomCategory::Person),
        summary("!inv:example.org", "Party", RoomCategory::Room),
    ]));
    assert_eq!(app.window_asks(), None);
    assert_eq!(
        info(&app).rows(),
        [
            InfoRow::Favourite,
            InfoRow::LowPriority,
            InfoRow::Pinned,
            InfoRow::Gallery,
            InfoRow::Leave
        ]
    );
    let text = screen(&mut app, &mut terminal);
    find(&text, "Leave room");
    assert!(!text.contains("Decline invitation"));
    // Gone from the list (left on another device, or removed): the view goes too.
    sent(&mut commands);
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        summary(CHAT, "bob", RoomCategory::Person),
    ]));
    assert!(app.modal.is_none());
    assert_eq!(
        app.toast.as_ref().unwrap().0,
        "You are no longer in that room"
    );
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::StopInfo]
    ));
    // While we are leaving ourselves, the answer closes it, with the name.
    app.after_a_pause();
    app.perform(Action::OpenRoom(0));
    app.perform(Action::LeaveRoom);
    app.on_event(key(KeyCode::Enter));
    app.is_seen();
    app.on_event(key(KeyCode::Enter));
    let leaving = info(&app).room_id.clone();
    let name = info(&app).name.clone();
    let rest: Vec<RoomSummary> = [
        summary(ROOM, "Rats", RoomCategory::Room),
        summary(CHAT, "bob", RoomCategory::Person),
    ]
    .into_iter()
    .filter(|room| room.id != leaving)
    .collect();
    app.on_matrix(MatrixEvent::Rooms(rest));
    assert!(matches!(app.modal, Some(Modal::RoomInfo(_))));
    answer(
        &mut app,
        ManageEvent::Left {
            room_id: leaving,
            way: WayOut::Leave,
            result: Ok(()),
        },
    );
    assert!(app.modal.is_none());
    assert_eq!(app.toast.as_ref().unwrap().0, format!("Left {name}"));
    // The invite form goes with its room as well.
    app.perform(Action::InviteUser);
    assert_eq!(new_popup(&app).stage, Stage::Invite);
    app.on_matrix(MatrixEvent::Rooms(Vec::new()));
    assert!(app.modal.is_none());
}
