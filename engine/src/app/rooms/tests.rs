//! Joining, creating, inviting, leaving, and Room info, as the user does it with keys and the
//! mouse.
//!
//! What the tests share: [`connected`], an app with an account and two rooms, a terminal to draw it
//! in and the commands that it sends; [`with_info`], which opens Room info with the [`details`] of
//! a room of four; [`answer`], what the worker says; and [`screen`], [`find`] and [`click_on`] to
//! look at what is drawn and to click on it. The tests beside `answers`, `invite`, `new_room` and
//! `subviews` use them too, which is why they can be seen from there.
//!
//! What is not about one of these four alone is here:
//!
//! | File | About |
//! |---|---|
//! | `ways_in` | the ways to these windows: mouse, palette, the title of the chat |
//! | `members` | the people in Room info: found, removed, written to, let in |
//! | `changes` | what is changed in Room info: favourite, low priority, notifications, name, topic |
//! | `leaving` | leaving a room, declining an invitation, withdrawing a request to join |
//! | `typing` | text typed and pasted into the fields |
//! | `on_screen` | how the windows are drawn, on low and narrow screens too |
//! | `without_details` | Room info before its details have come, and where they do not come |

use super::*;
use crate::app::question::About;
use crate::input::{InputEvent, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use crate::manage::NewPopup;
use crate::matrix::{
    InviteFailed, ManageEvent, MatrixEvent, MatrixHandle, PastShared, RoomCategory, RoomSummary,
};
use crate::time::given::GivenClock;
use crate::ui;
use crate::verify::GUARD;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

mod changes;
mod leaving;
mod members;
mod on_screen;
mod typing;
mod ways_in;
mod without_details;

pub(super) const ROOM: &str = "!rats:example.org";
pub(super) const CHAT: &str = "!bob:example.org";

pub(super) fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

pub(super) fn ctrl(c: char) -> InputEvent {
    InputEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

pub(super) fn click(column: u16, row: u16) -> InputEvent {
    InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

/// Enter, once what the last one opened has been read.
pub(super) fn later_enter(app: &mut App) {
    app.enter_let_go();
    app.on_event(key(KeyCode::Enter));
}

pub(super) fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
}

pub(super) fn screen(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    format!("{}", terminal.backend())
}

pub(super) fn find(text: &str, needle: &str) -> (u16, u16) {
    for (row, line) in text.lines().enumerate() {
        if let Some(byte) = line.find(needle) {
            let col = crate::text::width(&line[..byte]) - 1;
            return (col as u16, row as u16);
        }
    }
    panic!("{needle:?} not on screen:\n{text}");
}

pub(super) fn summary(id: &str, name: &str, category: RoomCategory) -> RoomSummary {
    RoomSummary {
        encrypted: false,
        id: id.into(),
        name: name.into(),
        category,
        notifications: 0,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        preview: None,
        avatar: None,
        alias: None,
        direct: category == RoomCategory::Person,
        muted: false,
        call_participants: 0,
        lineage: Default::default(),
    }
}

/// An app with an account, two rooms, and the commands it sends.
pub(super) fn connected() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
    let (handle, commands) = MatrixHandle::for_test();
    let config = crate::config::Config::default();
    let mut app = App::new(&config, std::path::PathBuf::new(), Some(handle));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        summary(CHAT, "bob", RoomCategory::Person),
    ]));
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
    (app, terminal, commands)
}

/// The room management commands sent since the last call.
pub(super) fn sent(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<ManageCmd> {
    let mut out = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if let MatrixCmd::Manage(command) = command {
            out.push(command);
        }
    }
    out
}

pub(super) fn all_commands(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<MatrixCmd> {
    let mut out = Vec::new();
    while let Ok(command) = commands.try_recv() {
        out.push(command);
    }
    out
}

/// The answer to the request made last.
pub(super) fn answer_opened(app: &mut App, result: Result<String, String>) {
    let request = app.manage.requests;
    answer(app, ManageEvent::Opened { request, result });
}

/// The answer comes, and the user reads it.
pub(super) fn answer(app: &mut App, event: ManageEvent) {
    app.on_matrix(MatrixEvent::Manage(event));
    app.after_a_pause();
}

/// What the server says about the public room at `alias`.
pub(super) fn public_preview(alias: &str) -> crate::matrix::RoomPreview {
    crate::matrix::RoomPreview {
        room_id: format!("!{}", alias.trim_start_matches('#')),
        canonical_alias: Some(alias.to_owned()),
        name: None,
        topic: None,
        avatar: None,
        joined_members: 3,
        join_rule: crate::matrix::PreviewJoinRule::Public,
        encrypted: None,
        world_readable: false,
        membership: crate::matrix::PreviewMembership::None,
        via: Vec::new(),
        space: false,
    }
}

pub(super) fn member(name: &str, role: MemberRole, invited: bool) -> RoomMember {
    RoomMember {
        user_id: format!("@{name}:example.org"),
        name: name.to_owned(),
        role,
        power_level: match role {
            MemberRole::Admin | MemberRole::Owner => 100,
            MemberRole::Moderator => 50,
            MemberRole::User => 0,
        },
        invited,
        own: name == "me",
        removable: name != "me" && role < MemberRole::Admin,
        ..RoomMember::default()
    }
}

pub(super) fn details() -> RoomDetails {
    RoomDetails {
        name: "Rats".into(),
        topic: "All about rats, and a topic long enough that it has to wrap onto a second \
                line of the popup to be read in full."
            .into(),
        alias: Some("#rats:example.org".into()),
        encrypted: Some(true),
        direct: false,
        joined: 3,
        invited: 1,
        favourite: false,
        notify: Some(NotifyLevel::All),
        can_rename: true,
        can_set_topic: true,
        can_invite: true,
        members: vec![
            member("me", MemberRole::Admin, false),
            member("carol", MemberRole::Moderator, false),
            member("bob", MemberRole::User, false),
            member("dave", MemberRole::User, true),
        ],
        ..RoomDetails::default()
    }
}

pub(super) fn info(app: &App) -> &InfoPopup {
    match &app.modal {
        Some(Modal::RoomInfo(info)) => info,
        other => panic!("room info is not open: {other:?}"),
    }
}

fn info_mut(app: &mut App) -> &mut InfoPopup {
    match &mut app.modal {
        Some(Modal::RoomInfo(info)) => info,
        _ => panic!("room info is not open"),
    }
}

pub(super) fn new_popup(app: &App) -> &NewPopup {
    match &app.modal {
        Some(Modal::New(popup)) => popup,
        other => panic!("the new popup is not open: {other:?}"),
    }
}

/// Opens room info for the open room and delivers its details.
pub(super) fn with_info(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>) {
    app.on_event(key(KeyCode::F(4)));
    assert!(matches!(
        sent(commands).as_slice(),
        [ManageCmd::Info { room_id }] if room_id == ROOM
    ));
    answer(
        app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(details())),
        },
    );
}

/// Clicks on the first place `needle` is drawn at.
pub(super) fn click_on(app: &mut App, terminal: &mut Terminal<TestBackend>, needle: &str) {
    let text = screen(app, terminal);
    let (column, row) = find(&text, needle);
    app.clicks_apart();
    app.on_event(click(column, row));
}

/// The worker's answer to the invitation of `user_id` that the popup waits for, or to an
/// earlier one if there is none.
pub(super) fn invited(app: &mut App, user_id: &str, result: Result<PastShared, InviteFailed>) {
    let request = match &app.modal {
        Some(Modal::New(popup)) => popup.request,
        _ => None,
    };
    invited_as(app, request.unwrap_or(0), user_id, result);
}

pub(super) fn invited_as(
    app: &mut App,
    request: u64,
    user_id: &str,
    result: Result<PastShared, InviteFailed>,
) {
    answer(
        app,
        ManageEvent::Invited {
            request,
            room_id: ROOM.into(),
            user_id: user_id.into(),
            change: Change::Invite,
            result,
        },
    );
}

pub(super) const CAROL: &str = "@carol:example.org";

/// The answer to the request to join that was accepted last.
pub(super) fn accepted(app: &mut App, result: Result<PastShared, InviteFailed>) {
    let request = match info(app).pending {
        Some(Pending::Accept(request)) => request,
        other => panic!("nobody was accepted: {other:?}"),
    };
    accepted_as(app, request, result);
}

pub(super) fn accepted_as(app: &mut App, request: u64, result: Result<PastShared, InviteFailed>) {
    answer(
        app,
        ManageEvent::Invited {
            request,
            room_id: ROOM.into(),
            user_id: CAROL.into(),
            change: Change::AcceptKnock,
            result,
        },
    );
}

pub(super) fn with_invite(app: &mut App) {
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        summary(CHAT, "bob", RoomCategory::Person),
        summary("!inv:example.org", "Party", RoomCategory::Invite),
    ]));
}

pub(super) fn space(id: &str, name: &str, level: u8) -> crate::matrix::SpaceSummary {
    crate::matrix::SpaceSummary {
        id: id.into(),
        name: name.into(),
        level,
        rooms: Vec::new(),
        children: Vec::new(),
        can_edit: false,
    }
}

pub(super) fn tell(app: &mut App, details: RoomDetails) {
    answer(
        app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(details)),
        },
    );
}

pub(super) fn select(app: &mut App, row: InfoRow) {
    if let Some(Modal::RoomInfo(info)) = &mut app.modal {
        info.select(row);
        assert_eq!(info.current(), Some(row));
    }
}

pub(super) fn changed(app: &mut App, change: Change, result: Result<(), String>) {
    answer(
        app,
        ManageEvent::Done {
            room_id: ROOM.into(),
            change,
            result,
        },
    );
}
