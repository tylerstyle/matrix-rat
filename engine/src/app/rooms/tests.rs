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

#[test]
fn keys_typed_into_a_member_filter_that_nobody_matches_never_change_the_room() {
    let (mut app, _terminal, mut commands) = connected();
    with_info(&mut app, &mut commands);
    let select = |app: &mut App, row: InfoRow| {
        if let Some(Modal::RoomInfo(info)) = &mut app.modal {
            info.settings_open = true;
            info.select(row);
        }
        assert_eq!(info(app).current(), Some(row));
    };
    let direct = InfoRow::Setting(RoomSetting::Direct);
    // Nobody is called "zed": the selection stays on the setting, and the space
    // is part of the filter.
    select(&mut app, direct);
    type_text(&mut app, "zed q");
    assert_eq!(info(&app).filter.as_str(), "zed q");
    assert_eq!(info(&app).current(), Some(direct));
    assert!(sent(&mut commands).is_empty());
    app.on_event(key(KeyCode::Esc));
    assert!(info(&app).filter.is_empty());
    // So on the line of the settings, where the arrows move in the filter too, as
    // they do on the notification level.
    for row in [InfoRow::SettingsToggle, InfoRow::Notify] {
        select(&mut app, row);
        type_text(&mut app, "zz z");
        app.on_event(key(KeyCode::Left));
        app.on_event(key(KeyCode::Right));
        assert_eq!(info(&app).filter.as_str(), "zz z");
        assert!(info(&app).settings_open);
        assert!(sent(&mut commands).is_empty(), "{row:?}");
        app.on_event(key(KeyCode::Esc));
    }
    // A member's row takes Del only without Ctrl or Alt.
    select(&mut app, InfoRow::Member(2));
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Delete,
        KeyModifiers::CONTROL,
    )));
    assert_eq!(app.window_asks(), None);
    assert!(sent(&mut commands).is_empty());

    // Enter does not run a row that is out of view: not Leave, not a setting.
    for row in [InfoRow::Leave, direct, InfoRow::Favourite] {
        select(&mut app, row);
        type_text(&mut app, "zed");
        assert!(info(&app).typing_blind());
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.window_asks(), None, "{row:?}");
        assert_eq!(info(&app).filter.as_str(), "zed");
        assert!(sent(&mut commands).is_empty(), "{row:?}");
        app.on_event(key(KeyCode::Esc));
    }
    // Up from the first row while it is out of view brings it into view.
    if let Some(Modal::RoomInfo(info)) = &mut app.modal {
        info.selected = 0;
    }
    type_text(&mut app, "zed");
    assert!(info(&app).typing_blind());
    app.on_event(key(KeyCode::Up));
    assert!(!info(&app).typing_blind());
    assert!(info(&app).reveal && info(&app).selected == 0);
    app.on_event(key(KeyCode::Esc));

    // Chosen with the arrows, a row is in view again, however low the window.
    let mut short = Terminal::new(TestBackend::new(100, 18)).unwrap();
    select(&mut app, direct);
    type_text(&mut app, "zed");
    assert!(info(&app).typing_blind());
    find(&screen(&mut app, &mut short), "⌕ zed");
    for _ in 0..20 {
        if info(&app).current() == Some(InfoRow::Leave) {
            break;
        }
        app.on_event(key(KeyCode::Up));
    }
    assert!(!info(&app).typing_blind());
    find(&screen(&mut app, &mut short), "Leave room");
}

/// Clicks on the first place `needle` is drawn at.
pub(super) fn click_on(app: &mut App, terminal: &mut Terminal<TestBackend>, needle: &str) {
    let text = screen(app, terminal);
    let (column, row) = find(&text, needle);
    app.clicks_apart();
    app.on_event(click(column, row));
}

/// The wheel over the room info, once it is drawn: its last member comes into view.
fn wheel_down(app: &mut App, terminal: &mut Terminal<TestBackend>) {
    screen(app, terminal);
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 50,
        row: 15,
        modifiers: KeyModifiers::NONE,
    }));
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

#[test]
fn leaving_asks_first() {
    let (mut app, mut terminal, mut commands) = connected();
    app.perform(Action::LeaveRoom);
    sent(&mut commands);
    // Selected, not armed: one Enter only asks.
    assert_eq!(info(&app).current(), Some(InfoRow::Leave));
    assert_eq!(app.window_asks(), None);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.window_asks(), Some(About::Row(Confirm::Leave)));
    find(&screen(&mut app, &mut terminal), "Enter again to leave");
    assert!(sent(&mut commands).is_empty());
    // Esc takes the question back, moving away does too.
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.window_asks(), None);
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Down));
    assert_eq!(app.window_asks(), None);
    assert!(sent(&mut commands).is_empty());
    app.on_event(key(KeyCode::Enter));
    app.is_seen();
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Leave { room_id }] if room_id == ROOM
    ));
    // A failure stays on screen; success closes the view.
    answer(
        &mut app,
        ManageEvent::Left {
            room_id: ROOM.into(),
            way: WayOut::Leave,
            result: Err("Could not leave: the server could not be reached".into()),
        },
    );
    find(&screen(&mut app, &mut terminal), "could not be reached");
    app.on_event(key(KeyCode::Enter));
    app.is_seen();
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    answer(
        &mut app,
        ManageEvent::Left {
            room_id: ROOM.into(),
            way: WayOut::Leave,
            result: Ok(()),
        },
    );
    assert!(app.modal.is_none());
    assert_eq!(app.toast.as_ref().unwrap().0, "Left Rats");
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::StopInfo]
    ));
    // The list without the room: another one is shown.
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        CHAT,
        "bob",
        RoomCategory::Person,
    )]));
    assert_eq!(app.room().unwrap().id, CHAT);
}

#[test]
fn the_words_are_of_declining_an_invitation_and_of_withdrawing_a_request_to_join() {
    // What is shown while it is under way, and in the end.
    let gave_up = |way, answered: &dyn Fn(&mut App)| {
        let (mut app, _terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary(ROOM, "Rats", RoomCategory::Room),
            summary("!inv:example.org", "Party", RoomCategory::Invite),
            summary("!ask:example.org", "Party", RoomCategory::Knock),
        ]));
        let id = match way {
            WayOut::Decline => "!inv:example.org",
            WayOut::Withdraw => "!ask:example.org",
            WayOut::Leave => ROOM,
        };
        let at = app.rooms.iter().position(|room| room.id == id).unwrap();
        app.perform(Action::OpenRoom(at));
        app.perform(Action::LeaveRoom);
        app.on_event(key(KeyCode::Enter));
        app.is_seen();
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(
            sent(&mut commands).last(),
            Some(ManageCmd::Leave { room_id }) if room_id == id
        ));
        let busy = info(&app).busy.unwrap();
        answered(&mut app);
        answer(
            &mut app,
            ManageEvent::Left {
                room_id: id.into(),
                way,
                result: Ok(()),
            },
        );
        assert!(app.modal.is_none());
        (busy, app.toast.take().unwrap().0)
    };
    let closes = |app: &mut App| app.on_event(key(KeyCode::Esc));
    // The window was closed, and the list has dropped the room before the answer came.
    let gone = |app: &mut App| {
        app.on_event(key(KeyCode::Esc));
        app.on_matrix(MatrixEvent::Rooms(Vec::new()));
    };
    for (way, busy, named, nameless) in [
        (WayOut::Leave, "Leaving…", "Left Rats", "Left the room"),
        (
            WayOut::Decline,
            "Declining…",
            "Declined Party",
            "Invitation declined",
        ),
        (
            WayOut::Withdraw,
            "Withdrawing…",
            "Join request withdrawn: Party",
            "Join request withdrawn",
        ),
    ] {
        assert_eq!(gave_up(way, &|_| {}), (busy, named.to_owned()));
        assert_eq!(gave_up(way, &closes), (busy, named.to_owned()));
        assert_eq!(gave_up(way, &gone), (busy, nameless.to_owned()));
    }
}

#[test]
fn wording_fits_chats_and_invitations() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        summary(CHAT, "bob", RoomCategory::Person),
        summary("!inv:example.org", "Party", RoomCategory::Invite),
    ]));
    app.perform(Action::OpenRoom(1));
    app.perform(Action::LeaveRoom);
    find(&screen(&mut app, &mut terminal), "Leave this chat");
    app.on_event(key(KeyCode::Esc));
    // The room under the cursor of the room list, not the open one.
    app.perform(Action::Focus(Pane::Sidebar));
    app.perform(Action::SidebarUp);
    app.perform(Action::SidebarUp);
    app.perform(Action::LeaveRoom);
    assert_eq!(info(&app).room_id, "!inv:example.org");
    assert_eq!(info(&app).rows(), [InfoRow::Leave]);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Decline invitation");
    app.on_event(key(KeyCode::Enter));
    find(&screen(&mut app, &mut terminal), "Enter again to decline");
    app.on_event(key(KeyCode::Enter));
    assert!(
        sent(&mut commands)
            .iter()
            .any(|c| matches!(c, ManageCmd::Leave { room_id } if room_id == "!inv:example.org"))
    );
    // Nobody is invited to an invitation.
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.focus, Pane::Sidebar);
    app.perform(Action::InviteUser);
    assert!(app.modal.is_none());
}

/// As in the room list: a phone's keyboard puts a space after every word that it offers.
#[test]
fn spaces_around_what_is_typed_for_a_member_are_not_looked_for() {
    let (mut app, _terminal, mut commands) = connected();
    with_info(&mut app, &mut commands);
    let rows = |app: &App| info(app).rows();
    let all = rows(&app);
    type_text(&mut app, "bob");
    let found = rows(&app);
    assert!(found.len() < all.len());
    type_text(&mut app, " ");
    assert_eq!(info(&app).filter, "bob ");
    assert_eq!(rows(&app), found);
    assert_eq!(info(&app).selected_member().unwrap().name, "bob");
    app.on_event(ctrl('u'));
    type_text(&mut app, " ");
    assert_eq!(info(&app).filter, " ");
    assert_eq!(rows(&app), all);
}

/// Only spaces look for nobody: what was highlighted stays highlighted.
#[test]
fn only_spaces_in_the_member_filter_leave_the_highlight_where_it_is() {
    let (mut app, _terminal, mut commands) = connected();
    with_info(&mut app, &mut commands);
    if let Some(Modal::RoomInfo(info)) = &mut app.modal {
        info.select(InfoRow::Notify);
    }
    type_text(&mut app, " ");
    assert_eq!(info(&app).filter, " ");
    assert_eq!(info(&app).current(), Some(InfoRow::Notify));
}

/// Nobody was looked for with them, and so nobody is missed while the members are on their way.
#[test]
fn only_spaces_in_the_member_filter_miss_nobody_while_the_members_load() {
    let (mut app, mut terminal, mut commands) = connected();
    with_info(&mut app, &mut commands);
    let mut on_their_way = details();
    on_their_way.members.clear();
    on_their_way.members_loading = true;
    let result = Ok(Box::new(on_their_way));
    let room_id = ROOM.into();
    answer(&mut app, ManageEvent::Info { room_id, result });
    let mut missed = |typed: &str| {
        type_text(&mut app, typed);
        let text = screen(&mut app, &mut terminal);
        find(&text, "loading…");
        let said = text.contains("no member matches");
        (said, info(&app).typing_blind())
    };
    assert_eq!(missed(" "), (false, false));
    assert_eq!(missed("zed"), (true, true));
}

#[test]
fn members_filter_chat_and_removal() {
    let (mut app, mut terminal, mut commands) = connected();
    with_info(&mut app, &mut commands);
    let text = screen(&mut app, &mut terminal);
    for needle in ["@carol:example.org", "moderator", "admin", "invited"] {
        find(&text, needle);
    }
    // Typing narrows the list and selects the first match.
    type_text(&mut app, "bo");
    assert_eq!(info(&app).selected_member().unwrap().name, "bob");
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains("@carol:example.org"));
    // Removing needs a second Del, and the right to do it.
    app.on_event(key(KeyCode::Delete));
    assert!(sent(&mut commands).is_empty());
    assert!(matches!(
        app.window_asks(),
        Some(About::Row(Confirm::Remove(_)))
    ));
    find(&screen(&mut app, &mut terminal), "Del again to remove");
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.window_asks(), None);
    assert_eq!(info(&app).filter, "bo");
    app.on_event(key(KeyCode::Delete));
    app.is_seen();
    app.on_event(key(KeyCode::Delete));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Kick { room_id, user_id, reason: None, .. }]
            if room_id == ROOM && user_id == "@bob:example.org"
    ));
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
    // Ourselves and those above us cannot be removed, however often Del is hit.
    app.on_event(ctrl('u'));
    type_text(&mut app, "@me");
    app.on_event(key(KeyCode::Delete));
    app.is_seen();
    app.on_event(key(KeyCode::Delete));
    assert!(info(&app).error.is_some());
    assert!(sent(&mut commands).is_empty());
    // Self has no direct-chat button; Enter on another member opens User Info
    // while " chat " starts a direct chat immediately.
    assert!(!screen(&mut app, &mut terminal).contains(" chat "));
    app.on_event(ctrl('u'));
    type_text(&mut app, "carol");
    click_on(&mut app, &mut terminal, " chat ");
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::DirectChat { user_id, .. }] if user_id == "@carol:example.org"
    ));
    answer_opened(&mut app, Ok(CHAT.into()));
    assert!(app.modal.is_none());
    assert_eq!(app.room().unwrap().id, CHAT);
}

#[test]
fn member_buttons_by_mouse() {
    let (mut app, mut terminal, mut commands) = connected();
    with_info(&mut app, &mut commands);
    wheel_down(&mut app, &mut terminal);
    click_on(&mut app, &mut terminal, "@bob:example.org");
    // Selecting a member does nothing by itself.
    assert!(sent(&mut commands).is_empty());
    assert_eq!(info(&app).selected_member().unwrap().name, "bob");
    click_on(&mut app, &mut terminal, " remove ");
    assert!(sent(&mut commands).is_empty());
    click_on(&mut app, &mut terminal, " remove ");
    assert_eq!(sent(&mut commands).len(), 1);
    let request = app.manage.requests;
    answer(
        &mut app,
        ManageEvent::StepDone {
            request,
            room_id: ROOM.into(),
            change: Change::Kick,
            result: Err("Could not remove: not allowed".into()),
        },
    );
    // The failure asks for fresh details.
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Info { .. }]
    ));
    find(
        &screen(&mut app, &mut terminal),
        "Could not remove: not allowed",
    );
    // No remove button where we may not remove.
    click_on(&mut app, &mut terminal, "@me:example.org");
    assert!(!screen(&mut app, &mut terminal).contains(" remove "));
    // Clicking beside the popup closes it.
    app.on_event(click(1, 1));
    assert!(app.modal.is_none());
}

#[test]
fn favourite_notifications_name_and_topic() {
    let (mut app, mut terminal, mut commands) = connected();
    with_info(&mut app, &mut commands);
    assert_eq!(info(&app).current(), Some(InfoRow::Favourite));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetFavourite { room_id, on: true }] if room_id == ROOM
    ));
    // Locked until the answer is there.
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    answer(
        &mut app,
        ManageEvent::Done {
            room_id: ROOM.into(),
            change: Change::Favourite(true),
            result: Ok(()),
        },
    );
    assert!(info(&app).details.as_ref().unwrap().favourite);
    // Low priority is mutually exclusive with favourite.
    app.on_event(key(KeyCode::Down));
    assert_eq!(info(&app).current(), Some(InfoRow::LowPriority));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetLowPriority { room_id, on: true }] if room_id == ROOM
    ));
    {
        let d = info(&app).details.as_ref().unwrap();
        assert!(d.low_priority && !d.favourite);
    }
    answer(
        &mut app,
        ManageEvent::Done {
            room_id: ROOM.into(),
            change: Change::LowPriority(true),
            result: Ok(()),
        },
    );
    // Notifications (after Pinned messages and Media and files): arrows step
    // through the three modes.
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    assert_eq!(info(&app).current(), Some(InfoRow::Notify));
    app.on_event(key(KeyCode::Right));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetNotify {
            level: NotifyLevel::Mentions,
            ..
        }]
    ));
    find(&screen(&mut app, &mut terminal), "Mentions only");
    answer(
        &mut app,
        ManageEvent::Done {
            room_id: ROOM.into(),
            change: Change::Notify,
            result: Ok(()),
        },
    );
    app.on_event(key(KeyCode::Left));
    app.on_event(key(KeyCode::Left));
    // Busy after the first; only one went out.
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetNotify {
            level: NotifyLevel::All,
            ..
        }]
    ));
    answer(
        &mut app,
        ManageEvent::Done {
            room_id: ROOM.into(),
            change: Change::Notify,
            result: Ok(()),
        },
    );
    // Name: edited in place; typing does not filter the members meanwhile.
    app.on_event(key(KeyCode::Down));
    assert_eq!(info(&app).current(), Some(InfoRow::Name));
    app.on_event(key(KeyCode::Enter));
    type_text(&mut app, "!");
    assert_eq!(info(&app).filter, "");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetName { name, .. }] if name == "Rats!"
    ));
    answer(
        &mut app,
        ManageEvent::Done {
            room_id: ROOM.into(),
            change: Change::Name,
            result: Ok(()),
        },
    );
    // An empty name is refused here; Esc leaves the edit, not the view.
    app.on_event(key(KeyCode::Enter));
    app.on_event(ctrl('u'));
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    assert!(info(&app).error.is_some());
    app.on_event(key(KeyCode::Esc));
    assert!(info(&app).on_top.field().is_none());
    // Topic: may be emptied.
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    app.on_event(ctrl('u'));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetTopic { topic, .. }] if topic.is_empty()
    ));
    // New details replace the old ones while the view is open.
    let mut changed = details();
    changed.name = "Rats!".into();
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(changed)),
        },
    );
    assert_eq!(info(&app).name, "Rats!");
    assert_eq!(info(&app).current(), Some(InfoRow::Topic));
    // Details of another room are not ours.
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: CHAT.into(),
            result: Ok(Box::new(RoomDetails::default())),
        },
    );
    assert_eq!(info(&app).name, "Rats!");
    // F4 closes what F4 opened.
    app.on_event(key(KeyCode::F(4)));
    assert!(app.modal.is_none());
}

#[test]
fn without_rights_there_is_nothing_to_edit() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_event(key(KeyCode::F(4)));
    sent(&mut commands);
    let mut plain = details();
    plain.can_rename = false;
    plain.can_set_topic = false;
    plain.can_invite = false;
    for member in &mut plain.members {
        member.removable = false;
    }
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(plain)),
        },
    );
    let text = screen(&mut app, &mut terminal);
    for absent in ["Rename", "Change topic", "Invite someone"] {
        assert!(!text.contains(absent), "{absent}");
    }
    type_text(&mut app, "bob");
    app.on_event(key(KeyCode::Delete));
    app.is_seen();
    app.on_event(key(KeyCode::Delete));
    assert!(sent(&mut commands).is_empty());
}

#[test]
fn mouse_entry_points() {
    let (mut app, mut terminal, mut commands) = connected();
    // The + in the room list's title.
    let text = screen(&mut app, &mut terminal);
    let (column, row) = find(&text, " + ");
    assert_eq!(row, 0);
    app.on_event(click(column + 1, row));
    assert_eq!(new_popup(&app).stage, Stage::Choose);
    click_on(&mut app, &mut terminal, "Create a room");
    assert_eq!(new_popup(&app).stage, Stage::Create);
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Esc));
    // The room's name above the messages.
    let text = screen(&mut app, &mut terminal);
    let (column, row) = find(&text, "#Rats");
    app.on_event(click(column, row));
    assert_eq!(info(&app).room_id, ROOM);
    assert_eq!(sent(&mut commands).len(), 1);
    // The wheel scrolls the view without touching what is behind it.
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 50,
        row: 15,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(info(&app).scroll, 2);
    assert_eq!(app.timeline.scroll, 0);
}

#[test]
fn palette_entries_lead_to_the_same_places() {
    let (mut app, _terminal, mut commands) = connected();
    for (query, check) in [
        ("join a room", Stage::Browse),
        ("browse public rooms", Stage::Browse),
        ("direct chat", Stage::Direct),
        ("create a room", Stage::Create),
        ("invite", Stage::Invite),
        ("new chat", Stage::Choose),
    ] {
        app.on_event(ctrl('p'));
        type_text(&mut app, query);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(new_popup(&app).stage, check, "{query}");
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none(), "{query}");
    }
    app.on_event(ctrl('p'));
    type_text(&mut app, "leave room");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(info(&app).current(), Some(InfoRow::Leave));
    assert_eq!(app.window_asks(), None);
    app.on_event(key(KeyCode::Esc));
    app.on_event(ctrl('p'));
    type_text(&mut app, "room info");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(info(&app).current(), Some(InfoRow::Favourite));
    app.on_event(key(KeyCode::Esc));
    sent(&mut commands);
    app.on_event(ctrl('p'));
    type_text(&mut app, "favourite");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetFavourite { on: true, .. }]
    ));
    answer(
        &mut app,
        ManageEvent::Done {
            room_id: ROOM.into(),
            change: Change::Favourite(true),
            result: Ok(()),
        },
    );
    assert_eq!(app.toast.as_ref().unwrap().0, "Added to favourites");
}

#[test]
fn the_room_info_shows_the_pinned_messages_of_its_own_room_with_no_chat_open() {
    let mut app = App::demo();
    for _ in 0..3 {
        app.on_event(key(KeyCode::Esc));
    }
    assert!(app.chat_closed());
    // Another room than the one that was left.
    app.on_event(key(KeyCode::Down));
    let under_cursor = app.rooms[app.cursor_room().unwrap()].id.clone();
    app.perform(Action::RoomInfo);
    assert!(info(&app).rows().contains(&InfoRow::Pinned));
    app.info_activate(InfoRow::Pinned, 1);
    let Some(Modal::Pinned(pinned)) = &app.modal else {
        panic!("the pinned messages did not open");
    };
    assert_eq!(pinned.room_id, under_cursor);
    assert!(app.chat_closed());
}

#[test]
fn the_demo_explains_itself() {
    let mut app = App::demo();
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    app.perform(Action::RoomInfo);
    let text = screen(&mut app, &mut terminal);
    find(&text, "@alice:example.org");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(info(&app).error.as_deref(), Some(NO_ACCOUNT));
    app.on_event(key(KeyCode::Esc));
    app.perform(Action::Manage(Click::Stage(Stage::Browse)));
    type_text(&mut app, "#rust:matrix.org");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(new_popup(&app).stage, Stage::Browse);
    assert_eq!(new_popup(&app).dir_error.as_deref(), Some(NO_ACCOUNT));
    assert!(new_popup(&app).busy.is_none());
    find(&screen(&mut app, &mut terminal), NO_ACCOUNT);
}

#[test]
fn text_from_the_network_cannot_reach_the_terminal_raw() {
    // The worker makes names and topics safe; errors pass through the same
    // helpers. What is typed is validated before it is sent anywhere.
    let (mut app, mut terminal, mut commands) = connected();
    app.perform(Action::Manage(Click::Stage(Stage::Browse)));
    all_commands(&mut commands);
    app.on_event(InputEvent::Paste("#room:example.org\u{1b}[2J".into()));
    app.on_event(key(KeyCode::Enter));
    for command in all_commands(&mut commands) {
        match command {
            MatrixCmd::SearchDirectory { query, .. } => assert!(!query.contains('\u{1b}')),
            MatrixCmd::CancelDirectorySearch => {}
            other => panic!("{other:?}"),
        }
    }
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains('\u{1b}'));
}

#[test]
fn snapshots() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_event(ctrl('n'));
    insta::assert_snapshot!("new_chooser", screen(&mut app, &mut terminal));
    app.on_event(key(KeyCode::Char('3')));
    type_text(&mut app, "Rat plans");
    insta::assert_snapshot!("new_create", screen(&mut app, &mut terminal));
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Esc));
    with_info(&mut app, &mut commands);
    insta::assert_snapshot!("room_info", screen(&mut app, &mut terminal));
    type_text(&mut app, "bo");
    app.on_event(key(KeyCode::Delete));
    insta::assert_snapshot!("room_info_filtered", screen(&mut app, &mut terminal));
    let mut small = Terminal::new(TestBackend::new(46, 14)).unwrap();
    insta::assert_snapshot!("room_info_small", screen(&mut app, &mut small));
}

fn chat_request(command: &ManageCmd) -> (u64, String, bool) {
    match command {
        ManageCmd::DirectChat {
            request,
            user_id,
            create,
        } => (*request, user_id.clone(), *create),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_new_chat_from_a_member_row_asks_first() {
    let clock = GivenClock::start();
    let (mut app, mut terminal, mut commands) = connected();
    with_info(&mut app, &mut commands);
    type_text(&mut app, "carol");
    // What Enter does is on the border and on the bottom line.
    let text = screen(&mut app, &mut terminal);
    find(&text, "Enter info");
    find(&text, "Enter: user info");
    // Enter on a member opens User Info; inside it, Direct chat asks first.
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        &app.modal,
        Some(Modal::UserInfo(popup)) if popup.user_id == "@carol:example.org"
    ));
    assert!(sent(&mut commands).is_empty());
    // The first Enter on Direct chat only looks for a chat that exists. (It comes a moment
    // later: the one that opened the window does nothing there.)
    app.after_a_pause();
    app.on_event(key(KeyCode::Enter));
    let asked = sent(&mut commands);
    let (request, user, create) = chat_request(&asked[0]);
    assert_eq!((user.as_str(), create), ("@carol:example.org", false));
    // There is none: nothing was made, and the question is on screen.
    answer(
        &mut app,
        ManageEvent::NoDirectChat {
            request,
            user_id: user.clone(),
        },
    );
    let Modal::UserInfo(popup) = app.modal.as_ref().unwrap() else {
        panic!("user info closed");
    };
    assert_eq!(
        app.window_asks(),
        Some(About::Row(Confirm::NewChat(user.clone())))
    );
    assert!(popup.busy.is_none());
    find(
        &screen(&mut app, &mut terminal),
        "Enter again to start one, Esc to stay",
    );
    assert!(sent(&mut commands).is_empty());
    // Esc, or walking away, withdraws it: the next Enter asks afresh.
    app.on_event(key(KeyCode::Esc));
    assert!(
        matches!(app.modal, Some(Modal::UserInfo(_))),
        "user info closed on confirm cancel"
    );
    assert_eq!(app.window_asks(), None);
    app.on_event(key(KeyCode::Enter));
    let (request, _, create) = chat_request(&sent(&mut commands)[0]);
    assert!(!create);
    answer(
        &mut app,
        ManageEvent::NoDirectChat {
            request,
            user_id: user.clone(),
        },
    );
    // The second Enter makes the chat, once the question was there for a moment.
    app.is_seen();
    clock.pass(GUARD);
    app.on_event(key(KeyCode::Enter));
    let (_, made_for, create) = chat_request(&sent(&mut commands)[0]);
    assert!(create && made_for == user);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Starting the chat…");
    find(&text, "@carol:example.org");
    // The first message to them can be written meanwhile, and goes along.
    type_text(&mut app, "hello");
    find(&screen(&mut app, &mut terminal), "hello");
    answer_opened(&mut app, Ok(CHAT.into()));
    assert!(app.modal.is_none());
    assert_eq!(app.room().unwrap().id, CHAT);
    assert_eq!(app.composer.text(), "hello");
}

#[test]
fn the_chat_button_asks_first_too_and_the_question_finds_its_row() {
    let clock = GivenClock::start();
    let (mut app, mut terminal, mut commands) = connected();
    with_info(&mut app, &mut commands);
    wheel_down(&mut app, &mut terminal);
    click_on(&mut app, &mut terminal, "@bob:example.org");
    click_on(&mut app, &mut terminal, " chat ");
    let (request, user, create) = chat_request(&sent(&mut commands)[0]);
    assert!(!create);
    // The selection wanders off while the answer is on its way.
    app.on_event(key(KeyCode::Up));
    answer(
        &mut app,
        ManageEvent::NoDirectChat {
            request,
            user_id: user.clone(),
        },
    );
    assert_eq!(info(&app).selected_member().unwrap().user_id, user);
    app.is_seen();
    clock.pass(GUARD);
    click_on(&mut app, &mut terminal, " chat ");
    // (The room's window went, and with it what the worker watched for it.)
    assert!(chat_request(sent(&mut commands).last().unwrap()).2);
    // It cannot be made: whom it was for, what was written meanwhile and the error are
    // in the window, for another try.
    type_text(&mut app, "hello");
    answer_opened(
        &mut app,
        Err("Could not start the chat: not allowed".into()),
    );
    let text = screen(&mut app, &mut terminal);
    find(&text, "@bob:example.org");
    find(&text, "hello");
    find(&text, "not allowed");
    assert!(new_popup(&app).single, "Esc closes the window");
    app.on_event(key(KeyCode::Esc));
    assert_eq!(&*new_popup(&app).message, "hello", "it asks first");
    app.is_seen();
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    // An answer about someone who is no longer listed asks nothing.
    with_info(&mut app, &mut commands);
    wheel_down(&mut app, &mut terminal);
    click_on(&mut app, &mut terminal, "@bob:example.org");
    sent(&mut commands);
    click_on(&mut app, &mut terminal, " chat ");
    let (request, _, _) = chat_request(&sent(&mut commands)[0]);
    answer(
        &mut app,
        ManageEvent::NoDirectChat {
            request,
            user_id: "@gone:example.org".into(),
        },
    );
    assert_eq!(app.window_asks(), None);
    assert!(info(&app).busy.is_none());
}

pub(super) fn with_invite(app: &mut App) {
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        summary(CHAT, "bob", RoomCategory::Person),
        summary("!inv:example.org", "Party", RoomCategory::Invite),
    ]));
}

/// Title and whether it can be run, of the palette entry starting with `start`.
fn entry(app: &App, start: &str) -> (String, bool) {
    let Some(Modal::Palette(palette)) = &app.modal else {
        panic!("the palette is not open");
    };
    let entry = palette
        .entries
        .iter()
        .find(|entry| entry.title.starts_with(start))
        .unwrap_or_else(|| panic!("no entry starts with {start:?}"));
    (entry.title.clone(), entry.enabled)
}

#[test]
fn the_palette_names_the_room_its_entries_act_on() {
    let (mut app, _terminal, mut commands) = connected();
    with_invite(&mut app);
    // Rats is open; the cursor of the focused room list is on the invitation.
    app.perform(Action::Focus(Pane::Sidebar));
    while app.cursor_room().map(|i| app.rooms[i].id.as_str()) != Some("!inv:example.org") {
        app.perform(Action::SidebarUp);
    }
    assert_eq!(app.room().unwrap().id, ROOM);
    app.on_event(ctrl('p'));
    assert_eq!(
        entry(&app, "Decline"),
        ("Decline the invitation to Party…".to_owned(), true)
    );
    assert!(!entry(&app, "Invite someone to Party").1);
    assert!(!entry(&app, "Favourite on/off for Party").1);
    assert!(entry(&app, "Room info").1);
    // Running it acts on that room, as it says.
    type_text(&mut app, "decline the invitation");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(info(&app).room_id, "!inv:example.org");
    assert_eq!(info(&app).current(), Some(InfoRow::Leave));
    app.on_event(key(KeyCode::Esc));
    sent(&mut commands);

    // The other way round: an invitation is open, the cursor is on a room.
    app.perform(Action::SidebarOpen);
    assert_eq!(app.room().unwrap().id, "!inv:example.org");
    app.perform(Action::Focus(Pane::Sidebar));
    app.perform(Action::SidebarDown);
    let under_cursor = app.rooms[app.cursor_room().unwrap()].clone();
    assert_ne!(under_cursor.id, "!inv:example.org");
    app.on_event(ctrl('p'));
    let (title, enabled) = entry(&app, "Leave");
    assert_eq!(title, format!("Leave {}…", under_cursor.name));
    assert!(enabled && entry(&app, "Invite someone to").1);
    type_text(&mut app, "leave room");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(info(&app).room_id, under_cursor.id);
    app.on_event(key(KeyCode::Esc));

    // With the composer focused it is the open room, by name.
    app.perform(Action::OpenRoom(
        app.rooms.iter().position(|r| r.id == ROOM).unwrap(),
    ));
    app.on_event(ctrl('p'));
    assert_eq!(entry(&app, "Leave"), ("Leave Rats…".to_owned(), true));
    assert_eq!(
        entry(&app, "Invite someone"),
        ("Invite someone to Rats…".to_owned(), true)
    );
    app.on_event(key(KeyCode::Esc));

    // A room list filtered down to nothing has no room to act on: the entries
    // say so by being off, instead of failing when run.
    app.perform(Action::FocusRoomFilter);
    type_text(&mut app, "zzzz");
    assert!(app.cursor_room().is_none());
    app.on_event(ctrl('p'));
    for start in ["Leave", "Invite someone", "Favourite on/off", "Room info"] {
        assert!(!entry(&app, start).1, "{start}");
    }
    type_text(&mut app, "room info");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(app.modal, Some(Modal::Palette(_))));
}

#[test]
fn the_title_opens_the_open_rooms_info_whatever_has_the_focus() {
    let (mut app, mut terminal, mut commands) = connected();
    with_invite(&mut app);
    app.perform(Action::Focus(Pane::Sidebar));
    while app.cursor_room().map(|i| app.rooms[i].id.as_str()) != Some("!inv:example.org") {
        app.perform(Action::SidebarUp);
    }
    let text = screen(&mut app, &mut terminal);
    let (column, row) = find(&text, "#Rats");
    app.on_event(click(column, row));
    assert_eq!(info(&app).room_id, ROOM);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Info { room_id }] if room_id == ROOM
    ));
    app.on_event(key(KeyCode::Esc));
    // F4 in the room list is about the room under the cursor.
    app.on_event(key(KeyCode::F(4)));
    assert_eq!(info(&app).room_id, "!inv:example.org");
}

#[test]
fn the_inline_name_edits_stop_at_what_a_server_takes_and_the_topic_does_not() {
    let (mut app, _terminal, mut commands) = connected();
    with_info(&mut app, &mut commands);
    for row in [InfoRow::Name, InfoRow::Topic] {
        info_mut(&mut app).select(row);
        assert_eq!(info(&app).current(), Some(row));
        app.on_event(key(KeyCode::Enter));
        app.on_event(InputEvent::Paste("y".repeat(FIELD_MAX + 10)));
        let typed = info(&app).on_top.field().unwrap().1.len();
        assert_eq!(
            typed,
            if row == InfoRow::Name {
                NAME_MAX
            } else {
                FIELD_MAX
            }
        );
        app.on_event(key(KeyCode::Esc));
        assert!(info(&app).on_top.field().is_none());
    }
}

#[test]
fn rights_lost_and_failed_updates_show_while_the_view_is_open() {
    let (mut app, mut terminal, mut commands) = connected();
    with_info(&mut app, &mut commands);
    // In the middle of renaming, the right to do so is taken away.
    for _ in 0..5 {
        app.on_event(key(KeyCode::Down));
    }
    assert_eq!(info(&app).current(), Some(InfoRow::Name));
    app.on_event(key(KeyCode::Enter));
    type_text(&mut app, "!");
    assert!(info(&app).on_top.field().is_some());
    let mut plain = details();
    plain.can_rename = false;
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(plain)),
        },
    );
    assert!(info(&app).on_top.field().is_none());
    find(&screen(&mut app, &mut terminal), "no longer allowed");
    // Enter, meant to save the name, does nothing: the row is gone, and no other one is
    // highlighted for it.
    app.on_event(key(KeyCode::Enter));
    assert!(info(&app).on_top.field().is_none());
    assert!(
        sent(&mut commands)
            .iter()
            .all(|c| !matches!(c, ManageCmd::SetName { .. }))
    );
    // A failed update keeps what was shown and says so.
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Err("This room is not known yet.".into()),
        },
    );
    assert_eq!(info(&app).details.as_ref().unwrap().members.len(), 4);
    find(
        &screen(&mut app, &mut terminal),
        "This room is not known yet.",
    );
    // A member list that could not be brought up to date is flagged, not emptied.
    let mut stale = details();
    stale.members_error = Some("Could not load the member list: not allowed".into());
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(stale)),
        },
    );
    info_mut(&mut app).error = None;
    type_text(&mut app, "bob");
    let text = screen(&mut app, &mut terminal);
    find(&text, "may be out of date");
    find(&text, "Could not load the member list");
    find(&text, "@bob:example.org");
    // Too large to list completely: said next to the heading.
    let mut partial = details();
    partial.members_partial = true;
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(partial)),
        },
    );
    find(&screen(&mut app, &mut terminal), "only the 4 known here");
}

fn info_mut(app: &mut App) -> &mut InfoPopup {
    match &mut app.modal {
        Some(Modal::RoomInfo(info)) => info,
        _ => panic!("room info is not open"),
    }
}

#[test]
fn the_demo_changes_nothing_ahead_of_an_answer_that_cannot_come() {
    let mut app = App::demo();
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    app.perform(Action::RoomInfo);
    let before = info(&app).details.clone().unwrap();
    // Favourite, Low priority, skip Pinned messages and Media and files,
    // Notifications in both directions, then leaving.
    app.on_event(key(KeyCode::Enter));
    for _ in 0..4 {
        app.on_event(key(KeyCode::Down));
    }
    assert_eq!(info(&app).current(), Some(InfoRow::Notify));
    app.on_event(key(KeyCode::Right));
    app.on_event(key(KeyCode::Left));
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    app.is_seen();
    app.on_event(key(KeyCode::Enter));
    assert!(info(&app).details.as_ref() == Some(&before));
    assert!(info(&app).busy.is_none() && app.window_asks().is_none());
    assert_eq!(info(&app).error.as_deref(), Some(NO_ACCOUNT));
    find(&screen(&mut app, &mut terminal), NO_ACCOUNT);
}

#[test]
fn typed_and_pasted_text_is_made_safe_on_the_way_in() {
    let nasty = "a\u{1b}[31mb\u{7}\u{202e}c\u{9b}d\te";
    let clean = "a[31mbcd    e";
    let (mut app, mut terminal, mut commands) = connected();
    // Every one-line input of the forms, by paste and by key.
    for stage in [Stage::Browse, Stage::Direct, Stage::Create] {
        app.perform(Action::Manage(Click::Stage(stage)));
        app.on_event(InputEvent::Paste(format!("{nasty}\nsecond line")));
        for c in nasty.chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        let popup = new_popup(&app);
        let field = match stage {
            Stage::Browse => &popup.dir_query,
            Stage::Direct => &popup.user,
            _ => &popup.name,
        };
        assert_eq!(*field, format!("{clean}{clean}"), "{stage:?}");
        // Before Enter, as it is typed: nothing raw reaches the screen.
        let text = screen(&mut app, &mut terminal);
        assert!(
            !text.contains(['\u{1b}', '\u{7}', '\u{202e}', '\u{9b}']),
            "{stage:?}"
        );
        app.on_event(key(KeyCode::Esc));
    }
    // What is sent as a name and topic is text as well.
    app.perform(Action::Manage(Click::Stage(Stage::Create)));
    {
        let Some(Modal::New(popup)) = &mut app.modal else {
            panic!()
        };
        // However it got into the form.
        popup.name.set(" Rat\u{1b}[2J plans\u{202e} ");
        popup.topic.set("what\u{7} next");
        popup.focus = NewPopup::BUTTON;
    }
    app.on_event(key(KeyCode::Enter));
    match sent(&mut commands).as_slice() {
        [ManageCmd::Create { name, topic, .. }] => {
            assert_eq!(name, "Rat[2J plans");
            assert_eq!(topic.as_deref(), Some("what next"));
        }
        other => panic!("{other:?}"),
    }
    app.on_event(key(KeyCode::Esc));

    // The room info: the member filter and the name while it is edited.
    with_info(&mut app, &mut commands);
    app.on_event(InputEvent::Paste(nasty.into()));
    assert_eq!(info(&app).filter, clean);
    app.on_event(ctrl('u'));
    info_mut(&mut app).select(InfoRow::Name);
    assert_eq!(info(&app).current(), Some(InfoRow::Name));
    app.on_event(key(KeyCode::Enter));
    app.on_event(InputEvent::Paste(nasty.into()));
    for c in nasty.chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
    assert_eq!(
        info(&app).on_top.field().unwrap().1.as_str(),
        format!("Rats{clean}{clean}")
    );
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains(['\u{1b}', '\u{7}', '\u{202e}', '\u{9b}']));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetName { name, .. }] if *name == format!("Rats{clean}{clean}")
    ));
    // No input grows without bound.
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Esc));
    app.perform(Action::Manage(Click::Stage(Stage::Browse)));
    for _ in 0..40 {
        app.on_event(InputEvent::Paste("x".repeat(100)));
    }
    assert_eq!(new_popup(&app).dir_query.len(), FIELD_MAX);
}

#[test]
fn a_hostile_room_id_is_not_drawn_raw() {
    let (mut app, mut terminal, mut commands) = connected();
    let id = "!bad\u{1b}[31m\u{202e}id:example.org";
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        id,
        "Odd",
        RoomCategory::Room,
    )]));
    app.on_event(key(KeyCode::F(4)));
    sent(&mut commands);
    for with_details in [false, true] {
        if with_details {
            answer(
                &mut app,
                ManageEvent::Info {
                    room_id: id.into(),
                    result: Ok(Box::new(details())),
                },
            );
        }
        let text = screen(&mut app, &mut terminal);
        find(&text, "!bad[31mid:example.org");
        assert!(!text.contains(['\u{1b}', '\u{202e}']));
    }
}

#[test]
fn a_low_window_can_be_scrolled_back_to_the_top() {
    let (mut app, _terminal, mut commands) = connected();
    with_info(&mut app, &mut commands);
    let mut small = Terminal::new(TestBackend::new(46, 14)).unwrap();
    // Down into the members and all the way back up.
    for _ in 0..9 {
        app.on_event(key(KeyCode::Down));
    }
    let text = screen(&mut app, &mut small);
    assert!(!text.contains("Address"));
    for _ in 0..9 {
        app.on_event(key(KeyCode::Up));
    }
    assert_eq!(info(&app).selected, 0);
    let text = screen(&mut app, &mut small);
    // The first row is selected, but what stands above it is still out of view…
    assert!(!text.contains("│ Rats "), "{text}");
    // …until Up is pressed further.
    for _ in 0..12 {
        app.on_event(key(KeyCode::Up));
    }
    let text = screen(&mut app, &mut small);
    find(&text, "│ Rats ");
    find(&text, "Address");
    assert_eq!(info(&app).scroll, 0);
    // Home does it in one, from anywhere; Down brings the selection back in.
    app.on_event(key(KeyCode::End));
    screen(&mut app, &mut small);
    app.on_event(key(KeyCode::Home));
    find(&screen(&mut app, &mut small), "│ Rats ");
    app.on_event(key(KeyCode::Down));
    find(&screen(&mut app, &mut small), "› Low priority");
    app.on_event(key(KeyCode::Down));
    find(&screen(&mut app, &mut small), "› Pinned messages");
    app.on_event(key(KeyCode::Down));
    find(&screen(&mut app, &mut small), "› Media and files");
    app.on_event(key(KeyCode::Down));
    find(&screen(&mut app, &mut small), "› Notifications");
}

#[test]
fn a_question_that_cannot_be_read_is_not_open() {
    let (mut app, mut terminal, mut commands) = connected();
    app.perform(Action::LeaveRoom);
    sent(&mut commands);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.window_asks(), Some(About::Row(Confirm::Leave)));
    // Says what else leaving does.
    find(
        &screen(&mut app, &mut terminal),
        "this device forgets the room",
    );
    // Too low and narrow for the question beside its row: withdrawn, so that a second
    // Enter is a first one again.
    let mut small = Terminal::new(TestBackend::new(22, 6)).unwrap();
    screen(&mut app, &mut small);
    assert_eq!(app.window_asks(), None);
    app.on_event(key(KeyCode::Enter));
    screen(&mut app, &mut small);
    app.on_event(key(KeyCode::Enter));
    screen(&mut app, &mut small);
    assert!(sent(&mut commands).is_empty());
    // As low, but wide enough: it stands on the list.
    let mut low = Terminal::new(TestBackend::new(60, 7)).unwrap();
    app.on_event(key(KeyCode::Enter));
    let text = screen(&mut app, &mut low);
    find(&text, "Enter again to leave, Esc to stay");
    find(&text, "› Leave room");
    assert_eq!(app.window_asks(), Some(About::Row(Confirm::Leave)));
    // As narrow, but high enough: on more lines.
    let mut narrow = Terminal::new(TestBackend::new(22, 20)).unwrap();
    let text = screen(&mut app, &mut narrow);
    find(&text, "Enter again to");
    find(&text, "leave, Esc to");
    find(&text, "› Leave room");
    assert_eq!(app.window_asks(), Some(About::Row(Confirm::Leave)));
    // The explanation is what gets cut.
    let mut tight = Terminal::new(TestBackend::new(46, 20)).unwrap();
    let text = screen(&mut app, &mut tight);
    find(&text, "Enter again to leave, Esc to stay");
    assert_eq!(app.window_asks(), Some(About::Row(Confirm::Leave)));
    // An error that arrives meanwhile does not push the question off the screen.
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Err("This room is not known yet.".into()),
        },
    );
    find(
        &screen(&mut app, &mut tight),
        "Enter again to leave, Esc to stay",
    );
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
}

/// The words in the window of `screen`, whose lines wrap: of each line the longest part.
fn in_the_window(screen: &str) -> String {
    let lines = screen.lines().map(|line| {
        let parts = line.split('│').map(str::trim);
        parts.max_by_key(|part| part.chars().count()).unwrap_or("")
    });
    let words: Vec<&str> = lines.flat_map(str::split_whitespace).collect();
    words.join(" ")
}

/// `/leave` asks before the room's details are there: an Enter that answers that does not
/// leave older versions of which nothing was said.
#[test]
fn a_question_to_leave_is_asked_again_when_older_versions_turn_out_to_go_along() {
    const OLDER: &str = "· its older versions are left, too ·";
    for older_rooms in [false, true] {
        let clock = GivenClock::start();
        let (mut app, mut terminal, mut commands) = connected();
        app.focus = Pane::Composer;
        app.composer.set_text("/leave");
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(
            sent(&mut commands).as_slice(),
            [ManageCmd::Info { .. }]
        ));
        let words = in_the_window(&screen(&mut app, &mut terminal));
        assert!(words.contains("again to leave, Esc to stay"), "{words}");
        assert!(!words.contains(OLDER), "{words}");
        let details = RoomDetails {
            older_rooms,
            ..details()
        };
        answer(
            &mut app,
            ManageEvent::Info {
                room_id: ROOM.into(),
                result: Ok(Box::new(details)),
            },
        );
        screen(&mut app, &mut terminal);
        clock.pass(GUARD);
        app.on_event(key(KeyCode::Enter));
        // Where nothing else is left than was said, that was the answer.
        assert_eq!(sent(&mut commands).len(), usize::from(!older_rooms));
        if older_rooms {
            let words = in_the_window(&screen(&mut app, &mut terminal));
            assert!(words.contains(OLDER), "{words}");
            assert_eq!(app.window_asks(), Some(About::Row(Confirm::Leave)));
            app.on_event(key(KeyCode::Enter));
            assert!(matches!(
                sent(&mut commands).as_slice(),
                [ManageCmd::Leave { .. }]
            ));
        }
    }
}

/// Only where there are such versions, and whole in the smallest window.
#[test]
fn the_question_before_leaving_says_that_older_versions_go_along() {
    const OLDER: &str = "· its older versions are left, too ·";
    for (width, height) in [(41, 12), (80, 24)] {
        for (older_rooms, space) in [(false, false), (true, false), (false, true), (true, true)] {
            let (mut app, _terminal, mut commands) = connected();
            with_info(&mut app, &mut commands);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            if let Some(Modal::RoomInfo(info)) = &mut app.modal {
                info.space = space;
            }
            let details = RoomDetails {
                older_rooms,
                ..details()
            };
            answer(
                &mut app,
                ManageEvent::Info {
                    room_id: ROOM.into(),
                    result: Ok(Box::new(details)),
                },
            );
            if let Some(Modal::RoomInfo(info)) = &mut app.modal {
                info.select(InfoRow::Leave);
            }
            screen(&mut app, &mut terminal);
            app.on_event(key(KeyCode::Enter));
            let text = screen(&mut app, &mut terminal);
            let what = format!("{width}x{height}, {older_rooms}, {space}: {text}");
            assert_eq!(
                app.window_asks(),
                Some(About::Row(Confirm::Leave)),
                "{what}"
            );
            let words = in_the_window(&text);
            assert!(
                words.contains("Enter again to leave, Esc to stay ·"),
                "{what}"
            );
            assert_eq!(words.contains(OLDER), older_rooms, "{what}");
            let more = if space {
                "the rooms in it are not left"
            } else {
                "this device forgets the room"
            };
            assert!(words.contains(more), "{what}");
        }
    }
}

#[test]
fn long_filters_and_narrow_rows_stay_inside_the_popup() {
    let (mut app, _terminal, mut commands) = connected();
    with_info(&mut app, &mut commands);
    let mut list = details();
    list.members[1].invited = true;
    list.topic = "x".repeat(74 * 9);
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(list)),
        },
    );
    for (width, height) in [(100, 30), (46, 14), (30, 12), (22, 8)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        app.on_event(ctrl('u'));
        let text = screen(&mut app, &mut terminal);
        // A cut topic ends in one sign, not two.
        assert!(!text.contains("……"), "{width}x{height}");
        type_text(&mut app, &"é".repeat(90));
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        let cursor = terminal.get_cursor_position().unwrap();
        let popup = width.min(74 + 2);
        let (left, right) = ((width - popup.min(width)) / 2, (width + popup) / 2);
        assert!(
            cursor.x >= left && cursor.x < right.min(width),
            "{width}x{height}: cursor at {}",
            cursor.x
        );
        // The end of the filter is what shows, with the cursor right behind it.
        let text = format!("{}", terminal.backend());
        let line = text.lines().nth(cursor.y as usize).unwrap_or_default();
        assert!(line.contains("éé"), "{width}x{height}: {line}");
    }
}

#[test]
fn manage_forms_and_room_info_edit_mid_text_and_click_to_place() {
    let (mut app, mut terminal, mut commands) = connected();
    let ctrl_key = |code: KeyCode| InputEvent::Key(KeyEvent::new(code, KeyModifiers::CONTROL));
    let alt = |c: char| InputEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT));

    // 1. NewPopup (Stage::Create): mid-text edit and click-to-place incl. #alias offset.
    app.on_event(ctrl('n'));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter)); // Create stage
    assert_eq!(new_popup(&app).stage, Stage::Create);
    type_text(&mut app, "rats👍🏽 club");
    app.on_event(ctrl_key(KeyCode::Left)); // before "club"
    app.on_event(key(KeyCode::Left)); // before ' ' -> after 👍🏽
    app.on_event(key(KeyCode::Backspace)); // removes whole 👍🏽, keeping the space
    app.on_event(alt('f')); // after "club"
    app.on_event(ctrl('w')); // removes "club"
    app.on_event(alt('b'));
    app.on_event(ctrl('k'));
    assert_eq!(new_popup(&app).name, "");
    app.on_event(ctrl('u'));
    type_text(&mut app, "rats 👍🏽 club");
    app.on_event(ctrl_key(KeyCode::Left)); // before "club"
    app.on_event(key(KeyCode::Left)); // before ' '
    app.on_event(key(KeyCode::Backspace)); // removes whole 👍🏽 -> "rats  club"
    assert_eq!(new_popup(&app).name, "rats  club");
    app.on_event(ctrl('k')); // removes " club" after cursor
    assert_eq!(new_popup(&app).name, "rats ");

    // Switch to public and edit alias; click on 'b' after "#alpha-".
    app.on_event(key(KeyCode::Tab)); // Topic
    app.on_event(key(KeyCode::Tab)); // Access
    app.on_event(key(KeyCode::Char(' '))); // public = true
    app.on_event(key(KeyCode::Tab)); // Address / alias
    type_text(&mut app, "alpha-beta");
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, "#alpha-beta");
    app.on_event(click(col + 1 + 6, row)); // right at 'b' (skip '#' + "alpha-")
    app.on_event(key(KeyCode::Delete));
    assert_eq!(new_popup(&app).alias, "alpha-eta");
    app.on_event(key(KeyCode::End));
    app.on_event(ctrl('w')); // removes "eta" from the right end
    assert_eq!(new_popup(&app).alias, "alpha-");
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Esc));

    // 2. InfoPopup editing + filter collision policy + click-to-place.
    with_info(&mut app, &mut commands);
    // Move to Rename row and enter inline editing.
    let rename_pos = info(&app)
        .rows()
        .iter()
        .position(|r| *r == InfoRow::Name)
        .unwrap();
    for _ in 0..rename_pos {
        app.on_event(key(KeyCode::Down));
    }
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        info(&app).on_top.field(),
        Some((InfoRow::Name, _))
    ));
    app.on_event(ctrl('u'));
    type_text(&mut app, "Big Rats");
    app.on_event(ctrl('a'));
    app.on_event(key(KeyCode::Char('*')));
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, "*Big Rats");
    app.on_event(click(col + 4, row)); // after "Big" in "*Big Rats" -> before ' '
    app.on_event(key(KeyCode::Delete));
    assert_eq!(
        info(&app).on_top.field().map(|(_, t)| t.as_str()),
        Some("*BigRats")
    );
    app.on_event(key(KeyCode::Esc)); // close inline edit

    // Collision policy for InfoPopup.filter:
    // (a) On Notify row: plain Left/Right change Notify level; Ctrl-Left/Ctrl-E edit filter.
    type_text(&mut app, "qq");
    let notify_pos = info(&app)
        .rows()
        .iter()
        .position(|r| *r == InfoRow::Notify)
        .unwrap();
    app.on_event(key(KeyCode::Home));
    for _ in 0..notify_pos {
        app.on_event(key(KeyCode::Down));
    }
    assert_eq!(info(&app).current(), Some(InfoRow::Notify));
    let _ = sent(&mut commands);
    app.on_event(key(KeyCode::Right));
    assert!(!sent(&mut commands).is_empty());
    answer(
        &mut app,
        ManageEvent::Done {
            room_id: ROOM.into(),
            change: Change::Notify,
            result: Ok(()),
        },
    );
    assert_eq!(info(&app).filter, "qq");
    assert_eq!(info(&app).filter.cursor(), 2);
    app.on_event(ctrl_key(KeyCode::Left));
    assert_eq!(info(&app).filter.cursor(), 0);
    app.on_event(ctrl('e'));
    app.on_event(key(KeyCode::Char('z')));
    assert_eq!(info(&app).filter, "qqz");

    // (b) On Favourite row (index 0): Home/End step rows, while Delete/Left/Right edit filter.
    app.on_event(key(KeyCode::End));
    let last_idx = info(&app).rows().len() - 1;
    assert_eq!(info(&app).selected, last_idx);
    app.on_event(key(KeyCode::Home));
    assert_eq!(info(&app).selected, 0);
    app.on_event(key(KeyCode::Left)); // "qq|z"
    app.on_event(key(KeyCode::Delete)); // "qq"
    assert_eq!(info(&app).filter, "qq");

    // (c) Click rendered filter text (HitId::Input(InfoFilter)) places filter cursor.
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, "qq");
    app.on_event(click(col + 1, row)); // q|q
    app.on_event(key(KeyCode::Char('Y')));
    assert_eq!(info(&app).filter, "qYq");

    // (d) On Member(_) row: Delete confirms member removal instead of editing filter.
    app.on_event(ctrl('u'));
    type_text(&mut app, "bo"); // matches member bob
    app.on_event(key(KeyCode::End)); // lands on bob (last visible row)
    assert!(matches!(info(&app).current(), Some(InfoRow::Member(_))));
    app.on_event(key(KeyCode::Delete));
    assert!(app.window_asks().is_some());
    assert_eq!(info(&app).filter, "bo");
}

#[test]
fn low_priority_section_order_toggles_and_mutual_exclusion() {
    assert_eq!(
        RoomKind::SECTIONS,
        [
            RoomKind::Invite,
            RoomKind::Knock,
            RoomKind::Favourite,
            RoomKind::Person,
            RoomKind::Room,
            RoomKind::LowPriority,
        ]
    );
    assert_eq!(RoomKind::LowPriority.title(), "Low priority");

    let (mut app, mut terminal, mut commands) = connected();
    let mut dm = summary("!dm:example.org", "Dan", RoomCategory::Person);
    dm.direct = true;
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        dm,
        summary("!fav:example.org", "Fav", RoomCategory::Favourite),
        summary("!inv:example.org", "Invited", RoomCategory::Invite),
    ]));
    sent(&mut commands);

    // Sidebar places Low priority after Rooms when synced, and direct DM keeps `@` prefix.
    let mut low_dm = summary("!dm:example.org", "Dan", RoomCategory::LowPriority);
    low_dm.direct = true;
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        low_dm,
        summary("!fav:example.org", "Fav", RoomCategory::Favourite),
        summary("!inv:example.org", "Invited", RoomCategory::Invite),
    ]));
    assert_eq!(app.rooms[1].kind, RoomKind::LowPriority);
    assert!(app.rooms[1].direct);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Low priority");
    let order: Vec<_> = app
        .visible_rooms()
        .into_iter()
        .map(|i| app.rooms[i].name.as_str())
        .collect();
    assert_eq!(order, ["Invited", "Fav", "Rats", "Dan"]);

    // Room info toggles LowPriority <-> Favourite cleanly (mutually exclusive).
    app.open_room(0); // Rats
    app.on_event(key(KeyCode::F(4)));
    sent(&mut commands);
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(details())),
        },
    );
    // Select Favourite and turn it on.
    app.on_event(key(KeyCode::Enter));
    assert!(info(&app).details.as_ref().unwrap().favourite);
    assert!(!info(&app).details.as_ref().unwrap().low_priority);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetFavourite { room_id, on: true }] if room_id == ROOM
    ));
    answer(
        &mut app,
        ManageEvent::Done {
            room_id: ROOM.into(),
            change: Change::Favourite(true),
            result: Ok(()),
        },
    );
    // Step down to Low priority and turn it on -> Favourite clears optimistically.
    app.on_event(key(KeyCode::Down));
    assert_eq!(info(&app).current(), Some(InfoRow::LowPriority));
    app.on_event(key(KeyCode::Enter));
    assert!(info(&app).details.as_ref().unwrap().low_priority);
    assert!(!info(&app).details.as_ref().unwrap().favourite);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetLowPriority { room_id, on: true }] if room_id == ROOM
    ));
    answer(
        &mut app,
        ManageEvent::Done {
            room_id: ROOM.into(),
            change: Change::LowPriority(true),
            result: Ok(()),
        },
    );
    assert_eq!(app.toast.as_ref().unwrap().0, "Marked low priority");
    app.on_event(key(KeyCode::Esc));
    sent(&mut commands); // StopInfo from closing RoomInfo

    // Server summary sync updates RoomKind::LowPriority; Command palette toggles it off.
    let mut dm2 = summary("!dm:example.org", "Dan", RoomCategory::LowPriority);
    dm2.direct = true;
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::LowPriority),
        dm2,
        summary("!fav:example.org", "Fav", RoomCategory::Favourite),
        summary("!inv:example.org", "Invited", RoomCategory::Invite),
    ]));
    assert_eq!(app.rooms[0].kind, RoomKind::LowPriority);
    app.on_event(ctrl('p'));
    type_text(&mut app, "Low priority");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetLowPriority { room_id, on: false }] if room_id == ROOM
    ));

    // Context menu on Dan (LowPriority) shows "Remove from low priority"; on Invited refuses.
    app.set_focus(Pane::Sidebar);
    app.sidebar.cursor = 3; // Dan
    app.perform(Action::ContextMenu);
    assert!(
        screen(&mut app, &mut terminal).contains("Remove from low priority"),
        "{}",
        screen(&mut app, &mut terminal)
    );
    app.on_event(key(KeyCode::Esc));

    app.open_room(3); // Invited
    sent(&mut commands);
    app.manage_click(Click::LowPriority);
    assert!(sent(&mut commands).is_empty());
}

pub(super) fn all_commands(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<MatrixCmd> {
    let mut out = Vec::new();
    while let Ok(command) = commands.try_recv() {
        out.push(command);
    }
    out
}

#[test]
fn room_info_incoming_knock_requests_and_permissions() {
    let (mut app, mut terminal, mut commands) = connected();
    app.open_room(0);
    app.on_event(key(KeyCode::F(4)));
    all_commands(&mut commands);

    let carol = "@carol:example.org";
    let dave = "@dave:example.org";
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(RoomDetails {
            name: "Rats".into(),
            joined: 1,
            knock_requests: vec![
                crate::matrix::RoomKnockRequest {
                    user_id: carol.into(),
                    name: "Carol".into(),
                    reason: Some("let me in".into()),
                    acceptable: true,
                    declinable: true,
                    bannable: true,
                },
                crate::matrix::RoomKnockRequest {
                    user_id: dave.into(),
                    name: "Dave".into(),
                    reason: None,
                    acceptable: true,
                    declinable: false,
                    bannable: false,
                },
            ],
            members: vec![member("me", MemberRole::Admin, false)],
            ..RoomDetails::default()
        })),
    }));

    if let Some(Modal::RoomInfo(info)) = &mut app.modal {
        info.select(InfoRow::KnockRequest(0));
    }
    let text = screen(&mut app, &mut terminal);
    find(&text, "Join requests (2)");
    find(&text, "Carol");
    find(&text, "let me in");
    find(&text, "Dave");
    let accept_at = find(&text, " accept ");
    find(&text, " decline ");
    find(&text, " ban ");

    // Clicking `accept` pill sends AcceptKnock and waits.
    app.on_event(click(accept_at.0 + 1, accept_at.1));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::AcceptKnock { room_id, user_id, .. }]
            if room_id == ROOM && user_id == carol
    ));
    accepted(&mut app, Ok(PastShared::No));

    // Del asks to confirm declining on first press, then sends DeclineKnock on second.
    app.on_event(key(KeyCode::Delete));
    assert!(sent(&mut commands).is_empty());
    let text = screen(&mut app, &mut terminal);
    find(&text, "Del again to decline");
    app.on_event(key(KeyCode::Delete));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::DeclineKnock { room_id, user_id, .. }]
            if room_id == ROOM && user_id == carol
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::StepDone {
        request: app.manage.requests,
        room_id: ROOM.into(),
        change: Change::DeclineKnock,
        result: Ok(()),
    }));

    // Alt-B opens BanPrompt and sends BanKnock with optional reason.
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('b'),
        KeyModifiers::ALT,
    )));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Ban Carol");
    type_text(&mut app, "spam");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::BanKnock { room_id, user_id, reason: Some(r), .. }]
            if room_id == ROOM && user_id == carol && r == "spam"
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::StepDone {
        request: app.manage.requests,
        room_id: ROOM.into(),
        change: Change::BanKnock,
        result: Ok(()),
    }));

    // Dave only has `acceptable: true`: Del and Alt-B show permission errors cleanly.
    app.on_event(key(KeyCode::Down));
    assert_eq!(info(&app).current(), Some(InfoRow::KnockRequest(1)));
    app.on_event(key(KeyCode::Delete));
    assert!(sent(&mut commands).is_empty());
    let text = screen(&mut app, &mut terminal);
    find(&text, "not allowed to decline");

    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('b'),
        KeyModifiers::ALT,
    )));
    assert!(sent(&mut commands).is_empty());
    let text = screen(&mut app, &mut terminal);
    find(&text, "not allowed to ban");

    // Enter on Dave accepts his request.
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::AcceptKnock { room_id, user_id, .. }]
            if room_id == ROOM && user_id == dave
    ));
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
