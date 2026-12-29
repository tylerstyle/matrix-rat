use super::*;
use crate::app::question::About;
use crate::input::{InputEvent, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use crate::manage::ACCEPTED_READ_PAST;
use crate::matrix::{Doubt, IdentityKey, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
use crate::time::given::GivenClock;
use crate::ui;
use crate::verify::GUARD;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

const ROOM: &str = "!rats:example.org";
const CHAT: &str = "!bob:example.org";

fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn ctrl(c: char) -> InputEvent {
    InputEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

fn click(column: u16, row: u16) -> InputEvent {
    InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

/// Enter, once what the last one opened has been read.
fn later_enter(app: &mut App) {
    app.enter_let_go();
    app.on_event(key(KeyCode::Enter));
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
}

fn screen(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    format!("{}", terminal.backend())
}

fn find(text: &str, needle: &str) -> (u16, u16) {
    for (row, line) in text.lines().enumerate() {
        if let Some(byte) = line.find(needle) {
            let col = crate::text::width(&line[..byte]) - 1;
            return (col as u16, row as u16);
        }
    }
    panic!("{needle:?} not on screen:\n{text}");
}

fn summary(id: &str, name: &str, category: RoomCategory) -> RoomSummary {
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
fn connected() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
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
fn sent(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<ManageCmd> {
    let mut out = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if let MatrixCmd::Manage(command) = command {
            out.push(command);
        }
    }
    out
}

/// The answer to the request made last.
fn answer_opened(app: &mut App, result: Result<String, String>) {
    let request = app.manage.requests;
    answer(app, ManageEvent::Opened { request, result });
}

/// The answer comes, and the user reads it.
fn answer(app: &mut App, event: ManageEvent) {
    app.on_matrix(MatrixEvent::Manage(event));
    app.after_a_pause();
}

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

/// What the server says about the public room at `alias`.
fn public_preview(alias: &str) -> crate::matrix::RoomPreview {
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

fn member(name: &str, role: MemberRole, invited: bool) -> RoomMember {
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

fn details() -> RoomDetails {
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

fn info(app: &App) -> &InfoPopup {
    match &app.modal {
        Some(Modal::RoomInfo(info)) => info,
        other => panic!("room info is not open: {other:?}"),
    }
}

fn new_popup(app: &App) -> &NewPopup {
    match &app.modal {
        Some(Modal::New(popup)) => popup,
        other => panic!("the new popup is not open: {other:?}"),
    }
}

/// Opens room info for the open room and delivers its details.
fn with_info(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>) {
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

#[test]
fn chooser_by_keys_and_back() {
    let (mut app, mut terminal, _commands) = connected();
    app.on_event(ctrl('n'));
    assert_eq!(new_popup(&app).stage, Stage::Choose);
    let text = screen(&mut app, &mut terminal);
    for needle in ["Join a room", "Start a direct chat", "Create a room"] {
        find(&text, needle);
    }
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(new_popup(&app).stage, Stage::Direct);
    // Esc goes back to the chooser, then closes.
    app.on_event(key(KeyCode::Esc));
    assert_eq!(new_popup(&app).stage, Stage::Choose);
    // A number past the last choice is none.
    app.on_event(key(KeyCode::Char('5')));
    assert_eq!(new_popup(&app).stage, Stage::Choose);
    app.on_event(key(KeyCode::Char('3')));
    assert_eq!(new_popup(&app).stage, Stage::Create);
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
}

#[test]
fn joining_by_address_previews_reports_and_opens_the_room() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_event(ctrl('n'));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(new_popup(&app).stage, Stage::Browse);
    // Words are searched for in the list of public rooms; nothing is joined.
    type_text(&mut app, "not an address");
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    // A pasted link, as it is: the room's preview first.
    app.on_event(ctrl('u'));
    app.on_event(InputEvent::Paste(
        "https://matrix.to/#/#new:example.org?via=example.org\n".into(),
    ));
    find(&screen(&mut app, &mut terminal), "Enter shows the room");
    app.on_event(key(KeyCode::Enter));
    let request = match sent(&mut commands).as_slice() {
        [
            ManageCmd::Preview {
                request,
                target,
                via,
            },
        ] => {
            assert_eq!(target, "#new:example.org");
            assert_eq!(via, &["example.org"]);
            *request
        }
        other => panic!("{other:?}"),
    };
    answer(
        &mut app,
        ManageEvent::Preview {
            request,
            result: Ok(Box::new(public_preview("#new:example.org"))),
        },
    );
    // Then its Join.
    app.on_event(key(KeyCode::Enter));
    match sent(&mut commands).as_slice() {
        [ManageCmd::Join { target, via, .. }] => {
            assert_eq!(target, "#new:example.org");
            assert_eq!(via, &["example.org"]);
        }
        other => panic!("{other:?}"),
    }
    assert!(new_popup(&app).busy.is_some());
    find(&screen(&mut app, &mut terminal), "Joining…");
    // Locked while waiting: nothing is sent twice.
    app.on_event(key(KeyCode::Enter));
    type_text(&mut app, "x");
    assert!(sent(&mut commands).is_empty());
    // The server's refusal is shown in the form, made safe.
    answer_opened(&mut app, Err("Could not join: not found".into()));
    assert!(new_popup(&app).busy.is_none());
    find(
        &screen(&mut app, &mut terminal),
        "Could not join: not found",
    );
    // Again; this time it works. The room is opened when the list has it.
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    answer_opened(&mut app, Ok("!new:example.org".into()));
    assert!(app.modal.is_none());
    assert_eq!(app.room().unwrap().id, ROOM);
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        summary("!new:example.org", "New", RoomCategory::Room),
        summary(CHAT, "bob", RoomCategory::Person),
    ]));
    assert_eq!(app.room().unwrap().id, "!new:example.org");
    assert_eq!(app.focus, Pane::Composer);
    // Only once: a later update of the list changes nothing.
    app.perform(Action::OpenRoom(0));
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        summary("!new:example.org", "New", RoomCategory::Room),
    ]));
    assert_eq!(app.room().unwrap().id, ROOM);
}

#[test]
fn a_person_in_join_a_room_opens_their_profile() {
    let (mut app, mut terminal, mut commands) = connected();
    app.perform(Action::Manage(Click::Stage(Stage::Browse)));
    all_commands(&mut commands);
    type_text(&mut app, "https://matrix.to/#/@carol:example.org");
    app.tick_dir_search();
    find(
        &screen(&mut app, &mut terminal),
        "A person's address: Enter shows their profile.",
    );
    app.on_event(key(KeyCode::Enter));
    // Their profile, where a chat starts; no chat is made and nothing is searched.
    assert!(matches!(&app.modal, Some(Modal::UserInfo(p)) if p.user_id == "@carol:example.org"));
    let cmds = all_commands(&mut commands);
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            MatrixCmd::FetchUserProfile { user_id, .. } if user_id == "@carol:example.org"
        )),
        "{cmds:?}"
    );
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, MatrixCmd::SearchDirectory { .. } | MatrixCmd::Manage(_))),
        "{cmds:?}"
    );
}

#[test]
fn direct_chat_validates_and_reuses_what_is_there() {
    let (mut app, _terminal, mut commands) = connected();
    app.perform(Action::Manage(Click::Stage(Stage::Direct)));
    // Opened at the form: Esc closes instead of showing the chooser.
    assert!(new_popup(&app).single);
    for bad in ["bob", "@bob", "#room:example.org", "@me:example.org"] {
        app.on_event(ctrl('u'));
        type_text(&mut app, bad);
        app.on_event(key(KeyCode::Enter));
        assert!(new_popup(&app).error.is_some(), "{bad}");
        assert!(sent(&mut commands).is_empty(), "{bad}");
    }
    app.on_event(ctrl('u'));
    type_text(&mut app, "bob:example.org");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::DirectChat { user_id, .. }] if user_id == "@bob:example.org"
    ));
    // The worker found the existing chat: it is in the list already and opens.
    answer_opened(&mut app, Ok(CHAT.into()));
    assert!(app.modal.is_none());
    assert_eq!(app.room().unwrap().id, CHAT);
    app.perform(Action::Manage(Click::Stage(Stage::Direct)));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
}

#[test]
fn creating_private_and_public_rooms() {
    let (mut app, mut terminal, mut commands) = connected();
    app.perform(Action::Manage(Click::Stage(Stage::Create)));
    // No name, no room.
    for _ in 0..NewPopup::BUTTON + 1 {
        app.on_event(key(KeyCode::Enter));
    }
    assert!(sent(&mut commands).is_empty());
    assert_eq!(
        new_popup(&app).error.as_deref(),
        Some("Give the room a name.")
    );
    // Private and encrypted unless said otherwise.
    click_on(&mut app, &mut terminal, "Name");
    type_text(&mut app, " Rat plans ");
    app.on_event(key(KeyCode::Tab));
    type_text(&mut app, "what next");
    click_on(&mut app, &mut terminal, " Create room ");
    match sent(&mut commands).as_slice() {
        [
            ManageCmd::Create {
                name,
                topic,
                alias: None,
                encrypted: true,
                ..
            },
        ] => {
            assert_eq!(name, "Rat plans");
            assert_eq!(topic.as_deref(), Some("what next"));
        }
        other => panic!("{other:?}"),
    }
    answer_opened(
        &mut app,
        Err("Could not create the room: not allowed".into()),
    );
    // Public: needs an address, and only its first part.
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Up));
    assert_eq!(new_popup(&app).focus, NewPopup::ACCESS);
    app.on_event(key(KeyCode::Char(' ')));
    assert!(new_popup(&app).public);
    find(&screen(&mut app, &mut terminal), "Address");
    click_on(&mut app, &mut terminal, " Create room ");
    assert!(sent(&mut commands).is_empty());
    click_on(&mut app, &mut terminal, "Address");
    type_text(&mut app, "#rats:example.org");
    click_on(&mut app, &mut terminal, " Create room ");
    assert!(sent(&mut commands).is_empty());
    assert!(new_popup(&app).error.as_ref().unwrap().contains("colon"));
    click_on(&mut app, &mut terminal, "Address");
    app.on_event(ctrl('u'));
    type_text(&mut app, "rat-plans");
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Enter));
    match sent(&mut commands).as_slice() {
        [
            ManageCmd::Create {
                alias: Some(alias),
                encrypted: false,
                ..
            },
        ] => assert_eq!(alias, "rat-plans"),
        other => panic!("{other:?}"),
    }
    // Switching a private room's encryption off is possible, by the switch.
    answer_opened(&mut app, Err("no".into()));
    click_on(&mut app, &mut terminal, "Public");
    assert!(!new_popup(&app).public);
    click_on(&mut app, &mut terminal, "Encryption");
    assert!(!new_popup(&app).encrypted);
    click_on(&mut app, &mut terminal, " Create room ");
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Create {
            alias: None,
            encrypted: false,
            ..
        }]
    ));
}

/// Clicks on the first place `needle` is drawn at.
fn click_on(app: &mut App, terminal: &mut Terminal<TestBackend>, needle: &str) {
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

/// The worker's answer to what someone invited could read of the room's past, which the
/// invitation's popup asked last.
fn answer_past(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>, past: PastMessages) {
    let request = sent(commands)
        .iter()
        .rev()
        .find_map(|command| match command {
            ManageCmd::PastMessages { request, room_id } if room_id == ROOM => Some(*request),
            _ => None,
        })
        .expect("the popup did not ask");
    answer(app, ManageEvent::PastMessages { request, past });
}

/// The popup to invite someone to the room, where they could read `past`.
fn inviting(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>, past: PastMessages) {
    app.open_new(Stage::Invite);
    answer_past(app, commands, past);
}

/// The worker's answer to the invitation of `user_id` that the popup waits for, or to an
/// earlier one if there is none.
fn invited(app: &mut App, user_id: &str, result: Result<PastShared, InviteFailed>) {
    let request = match &app.modal {
        Some(Modal::New(popup)) => popup.request,
        _ => None,
    };
    invited_as(app, request.unwrap_or(0), user_id, result);
}

fn invited_as(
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

fn not_shared() -> InviteFailed {
    InviteFailed {
        text: "Not invited. Past messages could not be shared: no luck.".into(),
        look: false,
        sharing: true,
        doubt: None,
        to_be_read: false,
    }
}

fn toast(app: &App) -> &str {
    app.toast.as_ref().map_or("", |toast| toast.0.as_str())
}

const ERIN: &str = "@erin:example.org";

#[test]
fn inviting_from_room_info() {
    let (mut app, mut terminal, mut commands) = connected();
    with_info(&mut app, &mut commands);
    click_on(&mut app, &mut terminal, "Invite someone");
    let popup = new_popup(&app);
    assert_eq!(popup.stage, Stage::Invite);
    assert_eq!(popup.room.as_ref().unwrap().0, ROOM);
    // The info view no longer needs updates.
    let asked = sent(&mut commands);
    let [
        ManageCmd::StopInfo,
        ManageCmd::PastMessages { request, room_id },
    ] = asked.as_slice()
    else {
        panic!("{asked:?}");
    };
    assert_eq!(room_id, ROOM);
    answer(
        &mut app,
        ManageEvent::PastMessages {
            request: *request,
            past: PastMessages::Open,
        },
    );
    find(&screen(&mut app, &mut terminal), "Rats");
    type_text(&mut app, "nobody");
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    app.on_event(ctrl('u'));
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite { room_id, user_id, share: false, .. }]
            if room_id == ROOM && user_id == ERIN
    ));
    invited(
        &mut app,
        ERIN,
        Err(InviteFailed {
            text: "Could not invite: not allowed".into(),
            look: false,
            sharing: false,
            doubt: None,
            to_be_read: false,
        }),
    );
    assert_eq!(
        new_popup(&app).error.as_deref(),
        Some("Could not invite: not allowed")
    );
    app.on_event(key(KeyCode::Enter));
    invited(&mut app, ERIN, Ok(PastShared::No));
    assert!(app.modal.is_none());
    assert_eq!(toast(&app), "Invitation sent");
}

#[test]
fn past_messages_are_shared_unless_the_switch_is_turned_off() {
    let (mut app, mut terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    let text = screen(&mut app, &mut terminal);
    find(&text, "[x] Share past messages");
    find(&text, "They can read what was written before they came.");
    type_text(&mut app, ERIN);
    // From the field, with the switch in view as it is.
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite { user_id, share: true, .. }] if user_id == ERIN
    ));
    // It can take long, and says so; keys do nothing to it meanwhile.
    find(
        &screen(&mut app, &mut terminal),
        "Sharing past messages, then inviting.",
    );
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    invited(&mut app, ERIN, Ok(PastShared::Given));
    assert!(app.modal.is_none());
    assert_eq!(toast(&app), "Invited · past messages shared");

    // Turned off by keys.
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Char(' ')));
    let text = screen(&mut app, &mut terminal);
    find(&text, "[ ] Share past messages");
    find(&text, "They can read only what is written from now on.");
    // The space went to the switch.
    assert_eq!(new_popup(&app).user.as_str(), ERIN);
    app.on_event(key(KeyCode::Right));
    assert!(new_popup(&app).share_past);
    app.on_event(key(KeyCode::Left));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite { share: false, .. }]
    ));
    invited(&mut app, ERIN, Ok(PastShared::No));
    assert_eq!(toast(&app), "Invitation sent");
}

#[test]
fn the_switch_for_past_messages_takes_the_mouse() {
    let (mut app, mut terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    click_on(&mut app, &mut terminal, "Share past messages");
    assert!(!new_popup(&app).share_past);
    // What it means is part of it.
    click_on(&mut app, &mut terminal, "They can read only");
    assert!(new_popup(&app).share_past);
    click_on(&mut app, &mut terminal, "[x]");
    // The button sends what the switch says, wherever the cursor is.
    // (The title has the word too, further up.)
    let text = screen(&mut app, &mut terminal);
    let below = text.lines().skip_while(|line| !line.contains("[ ] Share"));
    let above = text.lines().count() - below.clone().count();
    let (column, row) = find(&below.collect::<Vec<_>>().join("\n"), " Invite ");
    app.on_event(click(column, row + above as u16));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite { share: false, .. }]
    ));
    // Sent: not to be changed any more.
    click_on(&mut app, &mut terminal, "Share past messages");
    assert!(!new_popup(&app).share_past);
}

#[test]
fn where_nothing_can_be_shared_there_is_no_switch_and_a_line_says_what_they_can_read() {
    for (past, line) in [
        (
            PastMessages::Open,
            "They can read what was written before they came: this",
        ),
        (
            PastMessages::FromInvite,
            "This room shows them only what is written after the",
        ),
        (
            PastMessages::FromJoin,
            "This room shows them only what is written after they join.",
        ),
        (
            PastMessages::NoCrossSigning,
            "They can read only what is written from now on: sharing past",
        ),
        (
            PastMessages::Unverified,
            "They can read only what is written from now on: to share past",
        ),
        (
            PastMessages::Unknown,
            "What they can read of the past could not be found out. No",
        ),
    ] {
        let (mut app, mut terminal, mut commands) = connected();
        app.open_new(Stage::Invite);
        find(
            &screen(&mut app, &mut terminal),
            "Checking what they can read of the past…",
        );
        answer_past(&mut app, &mut commands, past);
        let text = screen(&mut app, &mut terminal);
        find(&text, line);
        assert!(!text.contains("Share past messages"), "{past:?}:\n{text}");
        type_text(&mut app, ERIN);
        // Nothing to go to, nothing to turn.
        app.on_event(key(KeyCode::Tab));
        app.on_event(key(KeyCode::Enter));
        assert!(
            matches!(
                sent(&mut commands).as_slice(),
                [ManageCmd::Invite { user_id, share: false, .. }] if user_id == ERIN
            ),
            "{past:?}"
        );
    }
}

/// The number of the one question about the room's past among what was sent.
fn asked_past(commands: &mut UnboundedReceiver<MatrixCmd>) -> u64 {
    let asked = sent(commands);
    match asked.as_slice() {
        [ManageCmd::PastMessages { request, room_id }] if room_id == ROOM => *request,
        _ => panic!("{asked:?}"),
    }
}

#[test]
fn nobody_is_invited_before_the_popup_has_said_what_they_can_read() {
    let (mut app, _terminal, mut commands) = connected();
    app.open_new(Stage::Invite);
    let older = asked_past(&mut commands);
    app.on_event(key(KeyCode::Esc));
    app.open_new(Stage::Invite);
    let request = asked_past(&mut commands);
    type_text(&mut app, ERIN);
    // However often: nobody is invited, and one question is enough.
    for _ in 0..3 {
        app.on_event(key(KeyCode::Enter));
        assert_eq!(new_popup(&app).error.as_deref(), Some(PAST_NOT_YET));
        assert!(sent(&mut commands).is_empty());
    }
    // The answer to a popup closed before is not this one's.
    let past = PastMessages::Open;
    answer(
        &mut app,
        ManageEvent::PastMessages {
            request: older,
            past,
        },
    );
    assert_eq!(new_popup(&app).past, None);
    let past = PastMessages::Shareable;
    answer(&mut app, ManageEvent::PastMessages { request, past });
    assert_eq!(new_popup(&app).past, Some(past));
    assert_eq!(new_popup(&app).error, None);
    // The invitation does not wait for what there is to say about the person: the worker
    // looks for itself.
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [
            ManageCmd::CheckPerson { user_id, .. },
            ManageCmd::Invite { share: true, despite: None, .. }
        ] if user_id == ERIN
    ));
}

/// The popup's room stays the same, so it does not matter which of its questions is
/// answered; what it then says stays.
#[test]
fn a_question_about_the_past_that_was_lost_is_asked_again_and_either_answer_counts() {
    for late in [false, true] {
        let (mut app, _terminal, mut commands) = connected();
        app.open_new(Stage::Invite);
        let first = asked_past(&mut commands);
        type_text(&mut app, ERIN);
        match &mut app.modal {
            Some(Modal::New(popup)) => {
                popup.past_asked = Some(Instant::now().checked_sub(PAST_LOOK).unwrap());
            }
            other => panic!("the new popup is not open: {other:?}"),
        }
        app.on_event(key(KeyCode::Enter));
        let second = asked_past(&mut commands);
        assert!(second > first);
        // That one is on its way now.
        app.on_event(key(KeyCode::Enter));
        assert!(sent(&mut commands).is_empty());
        let (one, other) = if late {
            (first, second)
        } else {
            (second, first)
        };
        for (request, past) in [
            (one, PastMessages::Shareable),
            (other, PastMessages::Unknown),
        ] {
            answer(&mut app, ManageEvent::PastMessages { request, past });
            assert_eq!(new_popup(&app).past, Some(PastMessages::Shareable));
        }
    }
}

#[test]
fn when_sharing_fails_the_popup_stays_to_invite_without_past_messages() {
    let (mut app, mut terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    sent(&mut commands);
    invited(&mut app, ERIN, Err(not_shared()));
    let popup = new_popup(&app);
    assert_eq!(popup.user.as_str(), ERIN);
    assert!(popup.busy.is_none());
    // Under the cursor is what helps.
    assert_eq!(popup.focus, NewPopup::SHARE);
    find(
        &screen(&mut app, &mut terminal),
        "Not invited. Past messages could not be shared: no luck.",
    );
    app.on_event(key(KeyCode::Char(' ')));
    assert_eq!(new_popup(&app).error, None);
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite { user_id, share: false, .. }] if user_id == ERIN
    ));
    invited(&mut app, ERIN, Ok(PastShared::No));
    assert!(app.modal.is_none());
    assert_eq!(toast(&app), "Invitation sent");
}

#[test]
fn an_invitation_closed_meanwhile_goes_on_and_its_answer_is_not_taken_for_the_next_one_s() {
    let (mut app, _terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    let erins = new_popup(&app).request.unwrap();
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, "@fay:example.org");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    // Erin's: told, and Fay's is still awaited.
    invited_as(&mut app, erins, ERIN, Err(not_shared()));
    assert_eq!(
        toast(&app),
        format!("{ERIN}: Not invited. Past messages could not be shared: no luck.")
    );
    assert!(new_popup(&app).busy.is_some());
    assert_eq!(new_popup(&app).error, None);
    invited(
        &mut app,
        "@fay:example.org",
        Ok(PastShared::NoVerifiedDevice),
    );
    assert!(app.modal.is_none());
    assert_eq!(
        toast(&app),
        "Invited · no past messages: they have no verified device"
    );
}

fn another_identity() -> Doubt {
    Doubt::Changed(IdentityKey::for_test("another key"))
}

/// The worker's refusal to share before the user has heard of `doubt`.
fn doubtful(doubt: Doubt) -> InviteFailed {
    InviteFailed {
        text: format!("{} Not invited yet.", doubt.reason()),
        look: false,
        sharing: true,
        doubt: Some(doubt),
        to_be_read: true,
    }
}

/// The typing in the field pauses.
fn pause(app: &mut App) {
    let long_ago = Instant::now().checked_sub(Duration::from_secs(1));
    assert!(app.user_search_debounce.is_some());
    app.user_search_debounce = long_ago;
    app.tick_user_search();
}

/// What is on screen, once the user had a moment to read it.
fn read(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
    let text = screen(app, terminal);
    if let Some(Modal::New(popup)) = &mut app.modal {
        popup.settle();
    }
    text
}

/// The user had a moment to see what is told in a window of its own.
fn seen(app: &mut App) {
    match &mut app.modal {
        Some(Modal::Toast(told)) => told.settle(),
        other => panic!("nothing is told: {other:?}"),
    }
}

/// The user pressed a key just now.
fn still_typing(app: &mut App) {
    app.verify.last_key = Some(Instant::now());
}

/// The user has not touched a key for a while.
fn hands_off(app: &mut App) {
    app.verify.last_key = Instant::now().checked_sub(crate::verify::TYPING_PAUSE);
}

/// The number of the last question about `person`, if there was one.
fn asked_about(commands: &mut UnboundedReceiver<MatrixCmd>, person: &str) -> Option<u64> {
    sent(commands)
        .iter()
        .rev()
        .find_map(|command| match command {
            ManageCmd::CheckPerson {
                request,
                room_id,
                user_id,
            } if room_id == ROOM && user_id == person => Some(*request),
            _ => None,
        })
}

fn checked(app: &mut App, request: u64, doubt: Option<Doubt>) {
    answer(app, ManageEvent::PersonChecked { request, doubt });
}

/// The invitation's popup with Erin in it, and `doubt` about her.
fn doubting_erin(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>, doubt: Option<Doubt>) {
    inviting(app, commands, PastMessages::Shareable);
    type_text(app, ERIN);
    pause(app);
    let request = asked_about(commands, ERIN).expect("nobody asked about Erin");
    checked(app, request, doubt);
}

#[test]
fn a_changed_identity_turns_sharing_off_until_the_user_turns_it_on() {
    let (mut app, mut terminal, mut commands) = connected();
    doubting_erin(&mut app, &mut commands, Some(another_identity()));
    let text = read(&mut app, &mut terminal);
    find(&text, "[ ] Share past messages");
    find(&text, "Identity changed: ask them. Most people reset it");
    find(&text, "They can read only what is written from now on.");
    // As it stands, she is invited without them.
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite { user_id, share: false, despite: None, .. }] if user_id == ERIN
    ));
    invited(&mut app, ERIN, Ok(PastShared::No));
    assert_eq!(toast(&app), "Invited · no past messages");

    doubting_erin(&mut app, &mut commands, Some(another_identity()));
    read(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Char(' ')));
    let text = read(&mut app, &mut terminal);
    find(&text, "[x] Share past messages");
    // The reason stays in view while it is decided.
    find(&text, "Identity changed: ask them. Most people reset it");
    app.on_event(key(KeyCode::Enter));
    let asked = sent(&mut commands);
    let [
        ManageCmd::Invite {
            share: true,
            despite,
            ..
        },
    ] = asked.as_slice()
    else {
        panic!("{asked:?}");
    };
    assert_eq!(despite.as_ref(), Some(&another_identity()));
}

#[test]
fn a_person_who_could_not_be_checked_turns_sharing_off_without_a_word_of_a_change() {
    let (mut app, mut terminal, mut commands) = connected();
    doubting_erin(&mut app, &mut commands, Some(Doubt::Unchecked));
    let text = read(&mut app, &mut terminal);
    find(&text, "[ ] Share past messages");
    find(&text, "Identity not checked.");
    assert!(!text.contains("changed"), "{text}");
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Char(' ')));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite {
            share: true,
            despite: Some(Doubt::Unchecked),
            ..
        }]
    ));
}

/// Somebody never met, or met and the same: the worker has nothing to say.
#[test]
fn a_person_there_is_nothing_to_say_about_is_invited_as_ever() {
    let (mut app, mut terminal, mut commands) = connected();
    doubting_erin(&mut app, &mut commands, None);
    assert_eq!(new_popup(&app).error, None);
    find(&screen(&mut app, &mut terminal), "[x] Share past messages");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite {
            share: true,
            despite: None,
            ..
        }]
    ));
}

/// The SDK sends them nothing in any case, so there is nothing to turn on.
#[test]
fn someone_no_longer_verified_gets_no_switch_and_the_popup_says_what_helps() {
    let (mut app, mut terminal, mut commands) = connected();
    doubting_erin(&mut app, &mut commands, Some(Doubt::NoLongerVerified));
    let text = read(&mut app, &mut terminal);
    assert!(!text.contains("Share past messages"), "{text}");
    find(
        &text,
        "No longer verified. Their identity or yours changed:",
    );
    find(&text, "in their User info");
    find(&text, "They can read only what is written from now on.");
    // No way to it by keys either.
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite {
            share: false,
            despite: None,
            ..
        }]
    ));
    invited(&mut app, ERIN, Ok(PastShared::No));
    assert_eq!(toast(&app), "Invited · no past messages");
}

#[test]
fn what_is_said_of_one_person_does_not_hold_for_the_next() {
    let (mut app, _terminal, mut commands) = connected();
    doubting_erin(&mut app, &mut commands, Some(another_identity()));
    assert!(!new_popup(&app).share_past);
    app.on_event(ctrl('u'));
    assert!(new_popup(&app).share_past);
    assert_eq!(new_popup(&app).error, None);
    type_text(&mut app, "@fay:example.org");
    pause(&mut app);
    let fay = asked_about(&mut commands, "@fay:example.org").unwrap();
    app.on_event(ctrl('u'));
    type_text(&mut app, ERIN);
    // Fay's answer comes when she is no longer in the field.
    checked(&mut app, fay, Some(another_identity()));
    assert!(new_popup(&app).share_past);
    assert_eq!(new_popup(&app).error, None);
    pause(&mut app);
    let erin = asked_about(&mut commands, ERIN).unwrap();
    checked(&mut app, fay, Some(another_identity()));
    assert!(new_popup(&app).share_past);
    // Turned off by the user, it is off for whoever comes next, whatever is said between.
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Char(' ')));
    checked(&mut app, erin, Some(another_identity()));
    app.on_event(key(KeyCode::Tab));
    app.on_event(ctrl('u'));
    assert!(!new_popup(&app).share_past);
}

#[test]
fn nobody_is_asked_about_before_the_field_names_them_or_where_nothing_is_shared() {
    let (mut app, _terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, "erin");
    pause(&mut app);
    let asks = |commands: &mut UnboundedReceiver<MatrixCmd>| {
        sent(commands)
            .iter()
            .any(|command| matches!(command, ManageCmd::CheckPerson { .. }))
    };
    assert!(!asks(&mut commands));
    // Only once for the same person.
    app.on_event(ctrl('u'));
    type_text(&mut app, ERIN);
    pause(&mut app);
    assert!(asks(&mut commands));
    type_text(&mut app, " ");
    pause(&mut app);
    assert!(!asks(&mut commands));
    app.on_event(key(KeyCode::Esc));
    for past in [PastMessages::Open, PastMessages::FromJoin] {
        inviting(&mut app, &mut commands, past);
        type_text(&mut app, ERIN);
        pause(&mut app);
        assert!(!asks(&mut commands), "{past:?}");
        app.modal = None;
    }
}

/// Enter was faster than the answer, or things changed since: the worker found it.
#[test]
fn an_invitation_the_worker_stopped_for_a_doubt_waits_for_the_user_to_decide() {
    let (mut app, mut terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    invited(&mut app, ERIN, Err(doubtful(another_identity())));
    let popup = new_popup(&app);
    assert!(popup.busy.is_none());
    assert!(!popup.share_past);
    assert_eq!(popup.focus, NewPopup::SHARE);
    let text = read(&mut app, &mut terminal);
    find(&text, "[ ] Share past messages");
    find(&text, "Not invited yet.");
    app.on_event(key(KeyCode::Char(' ')));
    app.on_event(key(KeyCode::Enter));
    let asked = sent(&mut commands);
    let [
        ManageCmd::Invite {
            share: true,
            despite,
            ..
        },
    ] = asked.as_slice()
    else {
        panic!("{asked:?}");
    };
    assert_eq!(despite.as_ref(), Some(&another_identity()));
    // Changed once more meanwhile: off again, and what is agreed to is the new one.
    let newer = Doubt::Changed(IdentityKey::for_test("a third key"));
    invited(&mut app, ERIN, Err(doubtful(newer.clone())));
    assert!(!new_popup(&app).share_past);
    assert_eq!(new_popup(&app).doubt(), Some(&newer));
}

/// A note is gone after a moment, and this cannot be taken back.
#[test]
fn an_identity_that_changed_while_the_past_was_shared_is_told_until_it_was_read() {
    let said = "Invitation sent · past messages shared, but their identity changed";
    let (mut app, mut terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    invited(&mut app, ERIN, Ok(PastShared::Changed));
    let hers = format!("{ERIN} · Rats: {said}");
    let told = |app: &App| match &app.modal {
        Some(Modal::Toast(told)) => told.text.clone(),
        other => panic!("nothing is told: {other:?}"),
    };
    assert!(told(&app).starts_with(&hers), "{}", told(&app));
    find(&screen(&mut app, &mut terminal), "Invitation sent");
    // The key was meant for the window before it.
    for meant in [KeyCode::Esc, KeyCode::Enter, KeyCode::Char(' ')] {
        app.on_event(key(meant));
        assert!(told(&app).starts_with(&hers), "{meant:?}");
    }
    // Or the click beside it.
    app.on_event(click(0, 0));
    assert!(told(&app).starts_with(&hers));
    seen(&mut app);
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());

    // Closed meanwhile, and somebody is typing: a note, and the window when they pause.
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Esc));
    invited(&mut app, ERIN, Ok(PastShared::Changed));
    let said = format!("{ERIN} · Rats: {said}");
    assert!(app.modal.is_none());
    assert!(toast(&app).starts_with(&said), "{}", toast(&app));
    // Another one's before that: neither is lost, and each has a window of its own.
    still_typing(&mut app);
    invited(&mut app, CAROL, Err(doubtful(Doubt::Unchecked)));
    let hers = format!("{CAROL} · Rats: Identity not checked.");
    assert!(toast(&app).starts_with(&hers), "{}", toast(&app));
    still_typing(&mut app);
    app.on_tick();
    assert!(app.modal.is_none());
    for one in [&said, &hers] {
        hands_off(&mut app);
        app.on_tick();
        assert!(told(&app).starts_with(one), "{}", told(&app));
        app.on_event(key(KeyCode::Esc));
        assert!(told(&app).starts_with(one), "{}", told(&app));
        seen(&mut app);
        app.on_event(key(KeyCode::Esc));
    }
    // Once.
    hands_off(&mut app);
    app.on_tick();
    assert!(app.modal.is_none());

    // A request to join, in the room's info: the same.
    let (mut app, _terminal, mut commands) = connected();
    accepting_carol(&mut app, &mut commands);
    accepted(&mut app, Ok(PastShared::Changed));
    assert_eq!(
        told(&app),
        format!(
            "{CAROL} · Rats: Join request accepted · past messages shared, but their identity changed meanwhile: ask them whether they reset it"
        )
    );
}

/// A note is over before that window is.
#[test]
fn what_has_to_be_read_waits_for_the_window_that_is_open_to_be_closed() {
    let (mut app, _terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::F(4)));
    hands_off(&mut app);
    // Told twice, it is said once.
    for _ in 0..2 {
        invited(&mut app, ERIN, Ok(PastShared::Changed));
    }
    app.on_tick();
    assert!(matches!(app.modal, Some(Modal::RoomInfo(_))));
    assert!(toast(&app).starts_with(&format!("{ERIN} · Rats: Invitation sent")));
    app.on_event(key(KeyCode::Esc));
    hands_off(&mut app);
    app.on_tick();
    let Some(Modal::Toast(told)) = &app.modal else {
        panic!("nothing is told: {:?}", app.modal)
    };
    assert_eq!(told.text.matches(ERIN).count(), 1, "{}", told.text);
}

/// Whoever pauses in the middle of a message goes on with it: the window comes once it is
/// sent, or when the user asks for it, and then the message stays.
#[test]
fn what_has_to_be_read_waits_until_the_message_is_sent_or_the_user_opens_it() {
    #[derive(Debug, PartialEq)]
    enum Way {
        Sent,
        Click,
        Keys,
    }
    for way in [Way::Sent, Way::Click, Way::Keys] {
        let (mut app, _, mut commands) = connected();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        inviting(&mut app, &mut commands, PastMessages::Shareable);
        type_text(&mut app, ERIN);
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        app.focus = crate::app::Pane::Composer;
        type_text(&mut app, "shall we meet at ");
        hands_off(&mut app);
        invited(&mut app, ERIN, Ok(PastShared::Changed));
        app.on_tick();
        assert!(app.modal.is_none(), "{:?}", app.modal);
        assert!(toast(&app).starts_with(ERIN), "{}", toast(&app));
        // The note is over, and the window still waits: it is announced.
        app.toast = None;
        app.on_tick();
        assert!(app.modal.is_none(), "{:?}", app.modal);
        let text = screen(&mut app, &mut terminal);
        find(&text, "◆ read notice");
        type_text(&mut app, "eight?");
        assert_eq!(app.composer.text(), "shall we meet at eight?");
        match way {
            Way::Sent => {
                app.on_event(key(KeyCode::Enter));
                assert!(app.composer.is_empty());
                app.on_tick();
                assert!(app.modal.is_none(), "still typing");
                hands_off(&mut app);
                app.on_tick();
            }
            Way::Click => {
                let (col, row) = find(&text, "read notice");
                app.on_event(click(col + 1, row));
            }
            Way::Keys => {
                app.on_event(InputEvent::Key(KeyEvent::new(
                    KeyCode::Char('p'),
                    KeyModifiers::CONTROL,
                )));
                type_text(&mut app, "waiting notice");
                app.on_event(key(KeyCode::Enter));
            }
        }
        let Some(Modal::Toast(told)) = &app.modal else {
            panic!("{way:?}: nothing is told: {:?}", app.modal)
        };
        assert!(told.text.starts_with(ERIN));
        seen(&mut app);
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        // Once, and the message is still there.
        let text = screen(&mut app, &mut terminal);
        assert!(!text.contains("read notice"), "{text}");
        if way != Way::Sent {
            assert_eq!(app.composer.text(), "shall we meet at eight?");
        }
    }
}

/// The worker could not find out: that is what is said, wherever it is said.
#[test]
fn an_invitation_that_may_have_gone_out_is_not_told_as_none() {
    let maybe = InviteFailed {
        text: "Identity changed: ask them. It is not known whether.".into(),
        ..doubtful(another_identity())
    };
    let (mut app, mut terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    invited(&mut app, ERIN, Err(maybe.clone()));
    let text = screen(&mut app, &mut terminal);
    find(&text, "It is not known whether.");
    assert!(!text.contains("nvited yet"), "{text}");
    // And with the window closed.
    app.modal = None;
    hands_off(&mut app);
    invited(&mut app, ERIN, Err(maybe));
    let Some(Modal::Toast(told)) = &app.modal else {
        panic!("nothing is told: {:?}", app.modal)
    };
    assert_eq!(
        told.text,
        format!("{ERIN} · Rats: Identity changed: ask them. It is not known whether.")
    );
}

/// The worker says that the member list knows, and the app by which key it is opened.
#[test]
fn an_invitation_that_may_have_gone_out_names_the_key_of_the_rooms_info() {
    for (keys, way) in [
        ("", "Open Room info (F4) and check the member list."),
        (
            "[keys]\nroom_info = \"f5\"",
            "Open Room info (F5) and check the member list.",
        ),
        (
            "[keys]\nroom_info = \"none\"",
            "Open Room info and check the member list.",
        ),
    ] {
        let (mut app, _terminal, _commands) = connected();
        let config = crate::config::Config::parse(keys).unwrap();
        app.keymap = crate::keymap::Keymap::from_config(&config).0;
        hands_off(&mut app);
        let maybe = InviteFailed {
            look: true,
            to_be_read: true,
            ..InviteFailed::for_test("It is not known whether.")
        };
        invited(&mut app, ERIN, Err(maybe));
        let Some(Modal::Toast(told)) = &app.modal else {
            panic!("nothing is told: {:?}", app.modal)
        };
        assert_eq!(
            told.text,
            format!("{ERIN} · Rats: It is not known whether. {way}")
        );
    }
}

#[test]
fn accepting_someone_whose_identity_changed_goes_on_as_an_invitation_with_sharing_off() {
    let (mut app, mut terminal, mut commands) = connected();
    accepting_carol(&mut app, &mut commands);
    accepted(&mut app, Err(doubtful(another_identity())));
    let popup = new_popup(&app);
    assert_eq!(popup.user.as_str(), CAROL);
    assert_eq!(popup.focus, NewPopup::SHARE);
    let text = read(&mut app, &mut terminal);
    find(&text, "[ ] Share past messages");
    find(&text, "Identity changed: ask them. Most people reset it");
    // It is still her request that is accepted.
    find(&text, "Accept a join request");
    find(&text, "Let this person into Rats?");
    find(&text, "Enter accept");
    find(&text, " Accept  ");
    assert!(!text.contains(" Invite "), "{text}");
    // Enter alone accepts her without the past.
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).iter().any(|command| matches!(
        command,
        ManageCmd::AcceptKnock { user_id, share: false, despite: None, .. } if user_id == CAROL
    )));
    let failed = InviteFailed::for_test("Could not accept that join request: no luck");
    invited(&mut app, CAROL, Err(failed));
    // Sharing after all, and by the button.
    read(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Char(' ')));
    read(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Char(' ')));
    click_on(&mut app, &mut terminal, " Accept  ");
    assert!(sent(&mut commands).iter().any(|command| matches!(
        command,
        ManageCmd::AcceptKnock { user_id, share: true, despite: Some(_), .. }
            if user_id == CAROL
    )));
    // No longer verified: no switch here either.
    let (mut app, mut terminal, mut commands) = connected();
    accepting_carol(&mut app, &mut commands);
    accepted(&mut app, Err(doubtful(Doubt::NoLongerVerified)));
    let text = read(&mut app, &mut terminal);
    assert!(!text.contains("Share past messages"), "{text}");
    find(
        &text,
        "No longer verified. Their identity or yours changed:",
    );
    app.on_event(key(KeyCode::Enter));
    let request = new_popup(&app).request.unwrap();
    accepted_as(&mut app, request, Ok(PastShared::No));
    assert!(app.modal.is_none());
    assert_eq!(
        toast(&app),
        format!("Accepted · no past messages · {CAROL}")
    );
    // Somebody else in the field did not ask for anything: that is an invitation.
    accepting_carol(&mut app, &mut commands);
    accepted(&mut app, Err(doubtful(another_identity())));
    app.on_event(key(KeyCode::Tab));
    app.on_event(ctrl('u'));
    type_text(&mut app, ERIN);
    find(&read(&mut app, &mut terminal), "Invite to this room");
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).iter().any(|command| matches!(
        command,
        ManageCmd::Invite { user_id, .. } if user_id == ERIN
    )));
}

/// The window opens by itself, and can do so between two words: a space or a letter is
/// for what is being written, and closes nothing.
#[test]
fn a_window_that_opened_by_itself_is_not_closed_by_going_on_to_write() {
    let is_open = |app: &App| matches!(app.modal, Some(Modal::Toast(_)));
    let (mut app, mut terminal, mut commands) = connected();
    let tell = |app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>| {
        inviting(app, commands, PastMessages::Shareable);
        type_text(app, ERIN);
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::Esc));
        hands_off(app);
        invited(app, ERIN, Err(doubtful(another_identity())));
        assert!(is_open(app));
    };
    tell(&mut app, &mut commands);
    type_text(&mut app, "the q");
    assert!(is_open(&app));
    seen(&mut app);
    type_text(&mut app, "the q");
    assert!(is_open(&app));
    assert!(app.composer.is_empty());
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    tell(&mut app, &mut commands);
    seen(&mut app);
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    tell(&mut app, &mut commands);
    seen(&mut app);
    find(&screen(&mut app, &mut terminal), "Enter · Esc close");
    app.on_event(click(0, 0));
    assert!(app.modal.is_none());
    // One that the user opened closes with these too.
    for close in [' ', 'q'] {
        app.modal = Some(Modal::Toast(ToastPopup::new("a note")));
        app.on_event(key(KeyCode::Char(close)));
        assert!(app.modal.is_none(), "{close:?}");
    }
}

/// Something may have gone out: too much for a note, wherever the user is by now.
#[test]
fn a_failure_with_something_out_is_told_until_it_was_read() {
    let maybe = || InviteFailed {
        to_be_read: true,
        ..InviteFailed::for_test("It is not known whether the invitation went out.")
    };
    let (mut app, _terminal, mut commands) = connected();
    for failed in [maybe(), InviteFailed::for_test("Could not invite: no luck")] {
        inviting(&mut app, &mut commands, PastMessages::Shareable);
        type_text(&mut app, ERIN);
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::Esc));
        hands_off(&mut app);
        app.toast = None;
        invited(&mut app, ERIN, Err(failed.clone()));
        if failed.to_be_read {
            let Some(Modal::Toast(told)) = &app.modal else {
                panic!("nothing is told: {:?}", app.modal)
            };
            assert_eq!(told.text, format!("{ERIN} · Rats: {}", failed.text));
            app.modal = None;
        } else {
            // A note says whom it is about too.
            assert!(app.modal.is_none());
            assert_eq!(toast(&app), format!("{ERIN}: {}", failed.text));
        }
    }
    // Any other failure to let someone in is said where they were let in.
    accepting_carol(&mut app, &mut commands);
    let failed = InviteFailed::for_test("Could not accept that join request: no luck");
    accepted(&mut app, Err(failed.clone()));
    assert_eq!(info(&app).error, Some(failed.text));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Info { .. }]
    ));
}

/// The room's info has a few lines for what went wrong, and none in a low window: what may
/// have gone out is told in its place, where all of it can be read.
#[test]
fn what_may_have_gone_out_to_someone_let_in_can_be_read_to_its_end_on_a_phone() {
    const WIDTH: u16 = 41;
    let out = "Their devices may already have the keys to past messages";
    let changed = "and their identity changed while these were sent: ask them whether they \
                   reset it.";
    for said in [
        format!(
            "It is not known whether {CAROL} was let in (the server could not be reached): \
             open Room info (F4) and check the member list. {out}, {changed}"
        ),
        format!("Could not accept that join request: not allowed. {out}."),
        format!("Could not accept that join request: not allowed. {out}, {changed}"),
    ] {
        let (mut app, _terminal, mut commands) = connected();
        accepting_carol(&mut app, &mut commands);
        let failed = InviteFailed {
            to_be_read: true,
            ..InviteFailed::for_test(&said)
        };
        accepted(&mut app, Err(failed));
        // Whom and what it is about comes first, as it is not beside it any more.
        let told = format!("{CAROL} · Rats: {said}");
        for height in [23, 9] {
            let mut terminal = Terminal::new(TestBackend::new(WIDTH, height)).unwrap();
            // Without the frame, and what is left free beside it and in it.
            let lines = crate::text::wrap(&told, usize::from(WIDTH) - 6);
            let mut shown = String::new();
            for _ in &lines {
                shown.push_str(&screen(&mut app, &mut terminal));
                app.on_event(key(KeyCode::Down));
            }
            for line in &lines {
                find(&shown, line.trim_end());
            }
            app.on_event(key(KeyCode::Home));
        }
        assert!(matches!(
            sent(&mut commands).as_slice(),
            [ManageCmd::StopInfo]
        ));
        seen(&mut app);
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        // Nothing of the wait is left when the room's info is opened again.
        app.on_event(key(KeyCode::F(4)));
        assert!(matches!(
            sent(&mut commands).as_slice(),
            [ManageCmd::Info { .. }]
        ));
        assert_eq!(info(&app).pending, None);
        assert_eq!(info(&app).busy, None);
        assert_eq!(info(&app).error, None);
        assert!(info(&app).details.is_none());
    }
}

/// One line, and no question: it holds for whoever is let in.
#[test]
fn above_the_join_requests_a_line_says_that_the_past_can_be_read() {
    for (reads, acceptable) in [(true, true), (false, true), (true, false)] {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_event(key(KeyCode::F(4)));
        sent(&mut commands);
        answer(
            &mut app,
            ManageEvent::Info {
                room_id: ROOM.into(),
                result: Ok(Box::new(RoomDetails {
                    knock_requests: vec![crate::matrix::RoomKnockRequest {
                        user_id: CAROL.into(),
                        name: "Carol".into(),
                        reason: None,
                        acceptable,
                        declinable: true,
                        bannable: true,
                    }],
                    newcomers_read_past: reads,
                    ..details()
                })),
            },
        );
        if let Some(Modal::RoomInfo(info)) = &mut app.modal {
            info.select(InfoRow::KnockRequest(0));
        }
        let text = read(&mut app, &mut terminal);
        let heading = find(&text, "Join requests (1)");
        assert_eq!(
            text.contains(ACCEPTED_READ_PAST),
            reads && acceptable,
            "{text}"
        );
        if reads && acceptable {
            assert_eq!(find(&text, ACCEPTED_READ_PAST).1, heading.1 + 1);
        }
    }
}

/// The answer can come at any moment, also as the user reaches for the switch or Enter.
#[test]
fn what_was_meant_for_the_switch_as_it_was_does_nothing_to_it_as_it_is() {
    let (mut app, mut terminal, mut commands) = connected();
    doubting_erin(&mut app, &mut commands, Some(another_identity()));
    // Seen, but only just.
    screen(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    assert!(new_popup(&app).busy.is_none());
    click_on(&mut app, &mut terminal, "Share past messages");
    assert!(!new_popup(&app).share_past);
    app.on_event(key(KeyCode::Char(' ')));
    assert!(!new_popup(&app).share_past);
    find(
        &read(&mut app, &mut terminal),
        "Identity changed: ask them.",
    );
    app.on_event(key(KeyCode::Char(' ')));
    assert!(new_popup(&app).share_past);
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite { share: true, .. }]
    ));
}

/// Turned on, it says "despite": so the reason has to have been there to be read.
#[test]
fn sharing_is_not_turned_on_where_the_reason_against_it_is_not_on_screen() {
    let (mut app, mut terminal, mut commands) = connected();
    doubting_erin(&mut app, &mut commands, Some(another_identity()));
    let settle = |app: &mut App| match &mut app.modal {
        Some(Modal::New(popup)) => popup.settle(),
        other => panic!("the new popup is not open: {other:?}"),
    };
    settle(&mut app);
    app.on_event(key(KeyCode::Tab));
    // Not drawn yet.
    app.on_event(key(KeyCode::Char(' ')));
    assert!(!new_popup(&app).share_past);
    // Something else is said in its place: then the reason comes back first.
    if let Some(Modal::New(popup)) = &mut app.modal {
        popup.error = Some("Could not invite: not allowed".into());
    }
    screen(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Char(' ')));
    assert!(!new_popup(&app).share_past);
    find(
        &screen(&mut app, &mut terminal),
        "Identity changed: ask them.",
    );
    app.on_event(key(KeyCode::Char(' ')));
    assert!(new_popup(&app).share_past);
    // Off again is always possible.
    if let Some(Modal::New(popup)) = &mut app.modal {
        popup.error = None;
    }
    screen(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Char(' ')));
    assert!(!new_popup(&app).share_past);
}

/// The popup says that it goes on when closed, and tells if it has to ask.
#[test]
fn an_invitation_that_stops_after_its_popup_was_closed_is_told_until_it_was_read() {
    let said = format!("{ERIN} · Rats: Identity changed: ask them.");
    let (mut app, mut terminal, mut commands) = connected();
    let closed = |app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>| {
        inviting(app, commands, PastMessages::Shareable);
        type_text(app, ERIN);
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
    };
    closed(&mut app, &mut commands);
    hands_off(&mut app);
    invited(&mut app, ERIN, Err(doubtful(another_identity())));
    assert!(matches!(&app.modal, Some(Modal::Toast(told)) if told.text.starts_with(&said)));
    find(&screen(&mut app, &mut terminal), "Not invited yet.");
    seen(&mut app);
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    // Another window is open: that one stays, and a note says who it is about.
    closed(&mut app, &mut commands);
    app.on_event(key(KeyCode::F(4)));
    assert!(matches!(app.modal, Some(Modal::RoomInfo(_))));
    hands_off(&mut app);
    invited(&mut app, ERIN, Err(doubtful(another_identity())));
    assert!(matches!(app.modal, Some(Modal::RoomInfo(_))));
    assert!(toast(&app).starts_with(&said), "{}", toast(&app));
}

/// The same person can be invited again while the first answer is still to come.
#[test]
fn an_answer_counts_for_the_invitation_it_belongs_to_also_with_the_same_person() {
    let (mut app, mut terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    let first = new_popup(&app).request.unwrap();
    app.on_event(key(KeyCode::Esc));
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    let second = new_popup(&app).request.unwrap();
    assert_ne!(first, second);
    invited_as(&mut app, first, ERIN, Err(doubtful(another_identity())));
    assert!(new_popup(&app).busy.is_some());
    assert_eq!(new_popup(&app).doubt(), None);
    invited_as(&mut app, second, ERIN, Err(doubtful(another_identity())));
    assert!(new_popup(&app).busy.is_none());
    read(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Char(' ')));
    app.on_event(key(KeyCode::Enter));
    let asked = sent(&mut commands);
    assert!(matches!(
        asked.last(),
        Some(ManageCmd::Invite { request, share: true, .. })
            if Some(*request) == new_popup(&app).request
    ));
    // Late, and answered already: it says nothing of the one on its way.
    invited_as(&mut app, second, ERIN, Err(doubtful(another_identity())));
    assert!(new_popup(&app).busy.is_some());
    assert!(new_popup(&app).share_past);
}

/// Between the popup and the invitation the room can stop showing its past.
#[test]
fn past_messages_asked_for_and_not_shared_are_not_passed_over() {
    let (mut app, _terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    invited(&mut app, ERIN, Ok(PastShared::No));
    assert_eq!(toast(&app), "Invited · past messages not shared");
}

/// The room info with Carol's request to join, accepted.
fn accepting_carol(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>) {
    app.on_event(key(KeyCode::F(4)));
    sent(commands);
    answer(
        app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(RoomDetails {
                knock_requests: vec![crate::matrix::RoomKnockRequest {
                    user_id: CAROL.into(),
                    name: "Carol".into(),
                    reason: None,
                    acceptable: true,
                    declinable: true,
                    bannable: true,
                }],
                ..details()
            })),
        },
    );
    match &mut app.modal {
        Some(Modal::RoomInfo(info)) => info.select(InfoRow::KnockRequest(0)),
        other => panic!("room info is not open: {other:?}"),
    }
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(commands).as_slice(),
        [ManageCmd::AcceptKnock { user_id, share: true, despite: None, .. }]
            if user_id == CAROL
    ));
}

const CAROL: &str = "@carol:example.org";

/// The answer to the request to join that was accepted last.
fn accepted(app: &mut App, result: Result<PastShared, InviteFailed>) {
    let request = match info(app).pending {
        Some(Pending::Accept(request)) => request,
        other => panic!("nobody was accepted: {other:?}"),
    };
    accepted_as(app, request, result);
}

fn accepted_as(app: &mut App, request: u64, result: Result<PastShared, InviteFailed>) {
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
fn accepting_a_join_request_says_that_past_messages_were_shared() {
    for (shared, said) in [
        (PastShared::Given, "Accepted · past messages shared"),
        (PastShared::No, "Join request accepted"),
    ] {
        let (mut app, mut terminal, mut commands) = connected();
        accepting_carol(&mut app, &mut commands);
        accepted(&mut app, Ok(shared));
        assert!(info(&app).pending.is_none());
        // The next one can be accepted before the answer about this one is in.
        assert_eq!(toast(&app), format!("{said} · {CAROL}"));
        find(&screen(&mut app, &mut terminal), said);
    }
}

/// The next one can be accepted before the answer about the first is in.
#[test]
fn the_answer_about_one_join_request_is_not_taken_for_that_about_the_next() {
    let (mut app, _terminal, mut commands) = connected();
    accepting_carol(&mut app, &mut commands);
    let Some(Pending::Accept(first)) = info(&app).pending else {
        panic!("{:?}", info(&app).pending)
    };
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    accepting_carol(&mut app, &mut commands);
    let waiting = info(&app).pending;
    assert_ne!(waiting, Some(Pending::Accept(first)));
    for late in [
        Ok(PastShared::Given),
        Ok(PastShared::Changed),
        Err(not_shared()),
        Err(doubtful(another_identity())),
    ] {
        accepted_as(&mut app, first, late.clone());
        assert_eq!(info(&app).pending, waiting, "{late:?}");
        assert!(info(&app).busy.is_some(), "{late:?}");
        assert_eq!(info(&app).error, None, "{late:?}");
        assert_eq!(info(&app).notice, None, "{late:?}");
    }
    accepted(&mut app, Ok(PastShared::Given));
    assert_eq!(info(&app).pending, None);
}

/// Filled in again while it is open, the invitation asks about whom it names now.
#[test]
fn someone_put_into_an_open_invitation_is_asked_about_too() {
    let (mut app, _terminal, mut commands) = connected();
    doubting_erin(&mut app, &mut commands, None);
    app.open_new_with(Stage::Invite, |popup| popup.user.set(CAROL));
    assert!(asked_about(&mut commands, CAROL).is_some());
}

/// Room info has no switch to turn off: the invitation has one, and inviting someone who
/// asked to join accepts them.
#[test]
fn a_join_request_whose_past_cannot_be_shared_goes_on_as_an_invitation() {
    let (mut app, mut terminal, mut commands) = connected();
    accepting_carol(&mut app, &mut commands);
    accepted(&mut app, Err(not_shared()));
    let popup = new_popup(&app);
    assert_eq!(popup.stage, Stage::Invite);
    assert_eq!(popup.user.as_str(), CAROL);
    assert_eq!(popup.focus, NewPopup::SHARE);
    let text = screen(&mut app, &mut terminal);
    find(&text, "[x] Share past messages");
    find(&text, "Not invited. Past messages could not be shared");
    app.on_event(key(KeyCode::Char(' ')));
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).iter().any(|command| matches!(
        command,
        ManageCmd::AcceptKnock { user_id, share: false, .. } if user_id == CAROL
    )));
    // Refused for any other reason, it is said where it was asked.
    let (mut app, _terminal, mut commands) = connected();
    accepting_carol(&mut app, &mut commands);
    accepted(
        &mut app,
        Err(InviteFailed {
            text: "Could not accept that join request: not allowed".into(),
            look: false,
            sharing: false,
            doubt: None,
            to_be_read: false,
        }),
    );
    assert_eq!(
        info(&app).error.as_deref(),
        Some("Could not accept that join request: not allowed")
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

fn with_invite(app: &mut App) {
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

fn all_commands(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<MatrixCmd> {
    let mut out = Vec::new();
    while let Ok(command) = commands.try_recv() {
        out.push(command);
    }
    out
}

#[test]
fn browse_public_rooms_debounce_pagination_errors_and_redaction() {
    use crate::matrix::{PreviewJoinRule, PreviewMembership, PublicRoom, RoomPreview};

    let (mut app, mut terminal, mut commands) = connected();
    all_commands(&mut commands);

    // Choosing option 4 opens Browse with own HS hint and searches immediately.
    app.on_event(ctrl('n'));
    app.on_event(key(KeyCode::Char('1')));
    match &app.modal {
        Some(Modal::New(popup)) => {
            assert_eq!(popup.stage, Stage::Browse);
            assert_eq!(popup.dir_default_server.as_deref(), Some("example.org"));
            assert!(popup.dir_searching);
        }
        other => panic!("expected Browse modal, got {other:?}"),
    }
    let cmds = all_commands(&mut commands);
    assert!(matches!(
        cmds.as_slice(),
        [MatrixCmd::SearchDirectory { query, server: None, generation: g }]
            if query.is_empty() && *g > 0
    ));
    let g0 = app.dir_search_gen;

    // Typing cancels the active worker search, arms 250 ms debounce, and ignores stale results.
    type_text(&mut app, "rust");
    let cmds = all_commands(&mut commands);
    assert!(matches!(
        cmds.as_slice(),
        [MatrixCmd::CancelDirectorySearch]
    ));
    assert!(app.dir_search_debounce.is_some());
    let g1 = app.dir_search_gen;
    assert!(g1 > g0);

    app.on_matrix(MatrixEvent::DirectoryResults(DirectoryPage {
        generation: g0,
        append: false,
        rooms: vec![PublicRoom {
            room_id: "!stale:example.org".into(),
            name: Some("Stale".into()),
            alias: None,
            topic: None,
            avatar: None,
            joined_members: 1,
            world_readable: false,
            knock: false,
            joined: false,
        }],
        has_more: false,
    }));
    if let Some(Modal::New(popup)) = &app.modal {
        assert!(popup.dir_results.is_empty());
    }

    // Elapsed debounce dispatches the new search query.
    app.dir_search_debounce = Instant::now().checked_sub(Duration::from_millis(300));
    app.tick_dir_search();
    assert!(matches!(
        all_commands(&mut commands).as_slice(),
        [MatrixCmd::SearchDirectory { query, server: None, generation }]
            if query == "rust" && *generation == g1
    ));

    let page1 = DirectoryPage {
        generation: g1,
        append: false,
        rooms: vec![
            PublicRoom {
                room_id: ROOM.into(),
                name: Some("Rats".into()),
                alias: Some("#rats:example.org".into()),
                topic: Some("Already here".into()),
                avatar: None,
                joined_members: 42,
                world_readable: true,
                knock: false,
                joined: true,
            },
            PublicRoom {
                room_id: "!secret:example.org".into(),
                name: Some("Secret Club".into()),
                alias: Some("#club:example.org".into()),
                topic: Some("Ask politely to enter".into()),
                avatar: None,
                joined_members: 15,
                world_readable: false,
                knock: true,
                joined: false,
            },
            PublicRoom {
                room_id: "!a:example.org".into(),
                name: Some("Alpha".into()),
                alias: None,
                topic: None,
                avatar: None,
                joined_members: 5,
                world_readable: false,
                knock: false,
                joined: false,
            },
            PublicRoom {
                room_id: "!b:example.org".into(),
                name: Some("Beta".into()),
                alias: None,
                topic: None,
                avatar: None,
                joined_members: 4,
                world_readable: false,
                knock: false,
                joined: false,
            },
        ],
        has_more: true,
    };
    app.on_matrix(MatrixEvent::DirectoryResults(page1.clone()));
    insta::assert_snapshot!("directory_browse", screen(&mut app, &mut terminal));

    // Stepping near the bottom triggers pagination cleanly once and deduplicates.
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    assert!(matches!(
        all_commands(&mut commands).as_slice(),
        [MatrixCmd::DirectoryNextPage { generation }] if *generation == g1
    ));
    app.on_matrix(MatrixEvent::DirectoryResults(DirectoryPage {
        generation: g1,
        append: true,
        rooms: vec![
            // Duplicate room ID must not be inserted twice.
            PublicRoom {
                room_id: "!b:example.org".into(),
                name: Some("Beta".into()),
                alias: None,
                topic: None,
                avatar: None,
                joined_members: 4,
                world_readable: false,
                knock: false,
                joined: false,
            },
            PublicRoom {
                room_id: "!c:example.org".into(),
                name: Some("Gamma".into()),
                alias: None,
                topic: Some("Third page entry".into()),
                avatar: None,
                joined_members: 3,
                world_readable: false,
                knock: false,
                joined: false,
            },
        ],
        has_more: false,
    }));
    if let Some(Modal::New(popup)) = &app.modal {
        assert_eq!(popup.dir_results.len(), 5);
        assert!(!popup.dir_has_more);
    }

    // Switching to Server field + error + Enter retries; Enter on joined room opens it directly.
    app.on_event(key(KeyCode::Tab));
    type_text(&mut app, "other.org");
    app.dir_search_debounce = Instant::now().checked_sub(Duration::from_millis(300));
    app.tick_dir_search();
    let g2 = app.dir_search_gen;
    assert!(matches!(
        all_commands(&mut commands).as_slice(),
        [MatrixCmd::SearchDirectory { query, server: Some(s), generation }]
            if query == "rust" && s == "other.org" && *generation == g2
    ));
    let err_event = MatrixEvent::DirectoryError {
        generation: g2,
        message: "other.org does not share a public room directory.".into(),
    };
    app.on_matrix(err_event);
    let err_screen = screen(&mut app, &mut terminal);
    find(&err_screen, "does not share a public room directory");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        all_commands(&mut commands).as_slice(),
        [MatrixCmd::SearchDirectory { server: Some(s), .. }] if s == "other.org"
    ));

    // Deliver joined entry and hit Enter -> closes popup and switches to ROOM directly.
    let g3 = app.dir_search_gen;
    app.on_matrix(MatrixEvent::DirectoryResults(DirectoryPage {
        generation: g3,
        append: false,
        rooms: vec![page1.rooms[0].clone()],
        has_more: false,
    }));
    app.open_room(1); // start in CHAT so switching to ROOM proves navigation
    all_commands(&mut commands);
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.room().map(|r| r.id.as_str()), Some(ROOM));

    // Redacting Debug checks.
    let secret_preview = RoomPreview {
        room_id: "!topsecret:other.org".into(),
        canonical_alias: Some("#hidden-alias:other.org".into()),
        name: Some("Private Name".into()),
        topic: Some("Confidential Topic".into()),
        avatar: Some("mxc://other.org/abc".into()),
        joined_members: 9,
        join_rule: PreviewJoinRule::Knock,
        encrypted: None,
        world_readable: false,
        membership: PreviewMembership::None,
        via: vec!["other.org".into()],
        space: false,
    };
    for dbg in [
        format!("{page1:?}"),
        format!("{:?}", page1.rooms[0]),
        format!("{secret_preview:?}"),
        format!(
            "{:?}",
            MatrixCmd::SearchDirectory {
                query: "secretquery".into(),
                server: Some("secret.org".into()),
                generation: 1
            }
        ),
        format!(
            "{:?}",
            MatrixEvent::DirectoryError {
                generation: 1,
                message: "secret error body".into(),
            }
        ),
        format!(
            "{:?}",
            ManageCmd::Knock {
                request: 1,
                target: "#club:example.org".into(),
                via: vec!["example.org".into()],
                reason: Some("secret reason".into()),
            }
        ),
        format!("{:?}", NewPopup::new(Stage::Browse)),
    ] {
        for leaked in [
            "Rats",
            "Already here",
            "topsecret",
            "hidden-alias",
            "Private Name",
            "Confidential Topic",
            "secretquery",
            "secret.org",
            "secret error",
            "#club:example.org",
            "secret reason",
        ] {
            assert!(!dbg.contains(leaked), "leaked {leaked:?} in {dbg}");
        }
    }
}

#[test]
fn browse_takes_a_room_address_and_says_where_else_to_look() {
    let (mut app, mut terminal, mut commands) = connected();
    all_commands(&mut commands);
    app.on_event(ctrl('n'));
    app.on_event(key(KeyCode::Char('1')));
    let g = app.dir_search_gen;
    all_commands(&mut commands);

    // This server lists nothing: matrix.org's list is asked, once, for the same words.
    app.on_matrix(MatrixEvent::DirectoryResults(DirectoryPage {
        generation: g,
        append: false,
        rooms: Vec::new(),
        has_more: false,
    }));
    assert!(matches!(
        all_commands(&mut commands).as_slice(),
        [MatrixCmd::SearchDirectory { query, server: Some(server), generation }]
            if query.is_empty() && server == "matrix.org" && *generation == g
    ));
    find(
        &screen(&mut app, &mut terminal),
        "Nothing on this server; searching matrix.org…",
    );
    // matrix.org cannot be asked (a server that does not federate): quietly, this
    // server's empty list is what is shown, and the hint names another server and
    // pasting an address.
    app.on_matrix(MatrixEvent::DirectoryError {
        generation: g,
        message: "Could not search: not allowed".into(),
    });
    assert!(all_commands(&mut commands).is_empty());
    let view = screen(&mut app, &mut terminal);
    assert!(!view.contains("not allowed"), "{view}");
    assert!(
        view.contains("This server lists no public rooms."),
        "{view}"
    );
    assert!(view.contains("for example matrix.org"), "{view}");
    assert!(view.contains("#room:server"), "{view}");

    // An address does not go to the directory as a search term; Browse offers the room.
    type_text(&mut app, "#rust:matrix.org");
    app.tick_dir_search();
    let cmds = all_commands(&mut commands);
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, MatrixCmd::SearchDirectory { .. })),
        "{cmds:?}"
    );
    assert!(app.dir_search_debounce.is_none());
    assert!(matches!(&app.modal, Some(Modal::New(p)) if !p.dir_searching));
    let view = screen(&mut app, &mut terminal);
    assert!(
        view.contains("A room's address: Enter shows the room."),
        "{view}"
    );
    assert!(view.contains("#rust:matrix.org"), "{view}");
    assert!(view.contains("Enter or a click shows this room"), "{view}");
    assert!(!view.contains("lists no public rooms"), "{view}");

    // Enter previews it, Esc comes back to Browse with the address still there.
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        &app.modal,
        Some(Modal::New(p)) if p.stage == Stage::Preview && p.preview_from_browse
    ));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Preview { target, via, .. }]
            if target == "#rust:matrix.org" && via.is_empty()
    ));
    app.on_event(key(KeyCode::Esc));
    assert!(matches!(
        &app.modal,
        Some(Modal::New(p)) if p.stage == Stage::Browse && p.dir_query.as_str() == "#rust:matrix.org"
    ));

    // A click on the room does the same; a room id brings its server along.
    if let Some(Modal::New(popup)) = &mut app.modal {
        popup
            .dir_query
            .set("https://matrix.to/#/!abc:other.org?via=third.org");
    }
    app.on_dir_search_input_changed();
    app.perform(Action::Manage(Click::BrowseAddress));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Preview { target, via, .. }]
            if target == "!abc:other.org" && via == &["third.org".to_owned(), "other.org".to_owned()]
    ));

    // The address of a room we are in opens it.
    app.on_event(key(KeyCode::Esc));
    if let Some(Modal::New(popup)) = &mut app.modal {
        popup.dir_query.set(ROOM);
    }
    app.on_dir_search_input_changed();
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.open_room_id(), Some(ROOM));
}

#[test]
fn browse_asks_matrix_org_when_this_server_has_nothing() {
    use crate::matrix::PublicRoom;

    let (mut app, mut terminal, mut commands) = connected();
    app.on_event(ctrl('n'));
    app.on_event(key(KeyCode::Char('1')));
    // The typing pause is over: the search goes out (or does not), with what it sent.
    let fire = |app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>| {
        all_commands(commands);
        app.dir_search_debounce = Instant::now().checked_sub(Duration::from_millis(300));
        app.tick_dir_search();
        (app.dir_search_gen, all_commands(commands))
    };
    let page = |app: &mut App, generation: u64, rooms: Vec<PublicRoom>, has_more: bool| {
        app.on_matrix(MatrixEvent::DirectoryResults(DirectoryPage {
            generation,
            append: false,
            rooms,
            has_more,
        }));
    };
    let room = |room_id: &str, name: &str| PublicRoom {
        room_id: room_id.into(),
        name: Some(name.into()),
        alias: None,
        topic: None,
        avatar: None,
        joined_members: 5,
        world_readable: false,
        knock: false,
        joined: false,
    };

    // Words this server's list has nothing for: matrix.org's is asked for them, once.
    type_text(&mut app, "rust");
    let (g, sent_now) = fire(&mut app, &mut commands);
    assert!(matches!(
        sent_now.as_slice(),
        [MatrixCmd::SearchDirectory { query, server: None, .. }] if query == "rust"
    ));
    page(&mut app, g, Vec::new(), false);
    assert!(matches!(
        all_commands(&mut commands).as_slice(),
        [MatrixCmd::SearchDirectory { query, server: Some(server), generation }]
            if query == "rust" && server == "matrix.org" && *generation == g
    ));
    page(
        &mut app,
        g,
        vec![
            room("!rust:Matrix.org", "Rust"),
            room("!tools:other.org", "Rust tools"),
        ],
        true,
    );
    assert!(all_commands(&mut commands).is_empty());
    find(
        &screen(&mut app, &mut terminal),
        "2+ public rooms on matrix.org (none on this server)",
    );

    // A room from that list is asked about through matrix.org (server names are not
    // case-sensitive: the room id's server is the same one).
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Preview { target, via, .. }]
            if target == "!rust:Matrix.org" && via == &["matrix.org".to_owned()]
    ));
    app.on_event(key(KeyCode::Esc));
    find(
        &screen(&mut app, &mut terminal),
        "on matrix.org (none on this server)",
    );

    // Nothing there either: said so; the hint still names the Server field.
    app.on_event(ctrl('u'));
    type_text(&mut app, "zzz");
    let (g, _) = fire(&mut app, &mut commands);
    page(&mut app, g, Vec::new(), false);
    assert_eq!(all_commands(&mut commands).len(), 1);
    page(&mut app, g, Vec::new(), false);
    assert!(all_commands(&mut commands).is_empty());
    let view = screen(&mut app, &mut terminal);
    assert!(
        view.contains("No matching public rooms here or on matrix.org."),
        "{view}"
    );
    assert!(view.contains("under Server (Tab)"), "{view}");
    assert!(!view.contains("for example matrix.org"), "{view}");

    // An address pasted while a search runs: the search is called off, and its late
    // answer is not shown.
    app.on_event(ctrl('u'));
    type_text(&mut app, "tea");
    let (g, _) = fire(&mut app, &mut commands);
    app.on_event(ctrl('u'));
    app.on_event(InputEvent::Paste("#tea:example.org".into()));
    assert!(
        all_commands(&mut commands)
            .iter()
            .any(|c| matches!(c, MatrixCmd::CancelDirectorySearch))
    );
    page(&mut app, g, vec![room("!late:example.org", "Late")], false);
    let view = screen(&mut app, &mut terminal);
    assert!(
        view.contains("#tea:example.org") && !view.contains("Late"),
        "{view}"
    );

    // A server typed in while Search holds an address: nothing is searched; the server
    // is asked about the room too.
    app.on_event(key(KeyCode::Tab));
    type_text(&mut app, "Example.org");
    let (_, sent_now) = fire(&mut app, &mut commands);
    assert!(sent_now.is_empty(), "{sent_now:?}");
    app.perform(Action::Manage(Click::BrowseAddress));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Preview { target, via, .. }]
            if target == "#tea:example.org" && via == &["Example.org".to_owned()]
    ));
    app.on_event(key(KeyCode::Esc));

    // A server asked for by name is not swapped for matrix.org; its empty list is its own.
    if let Some(Modal::New(popup)) = &mut app.modal {
        popup.dir_query.set("");
        popup.dir_server.set("other.org");
    }
    app.on_dir_search_input_changed();
    let (g, sent_now) = fire(&mut app, &mut commands);
    assert!(matches!(
        sent_now.as_slice(),
        [MatrixCmd::SearchDirectory { server: Some(server), .. }] if server == "other.org"
    ));
    page(&mut app, g, Vec::new(), false);
    assert!(all_commands(&mut commands).is_empty());
    let view = screen(&mut app, &mut terminal);
    assert!(
        view.contains("That server lists no public rooms."),
        "{view}"
    );
    assert!(!view.contains("Each server lists"), "{view}");
}

#[test]
fn preview_and_knock_flow_and_pending_withdraw() {
    use crate::matrix::{PreviewJoinRule, PreviewMembership, PublicRoom, RoomPreview};

    let (mut app, mut terminal, mut commands) = connected();
    all_commands(&mut commands);

    // Browse -> Enter on unjoined knock room -> Preview -> Esc back to Browse -> Re-enter -> Knock.
    app.on_event(ctrl('n'));
    app.on_event(key(KeyCode::Char('1')));
    let g = app.dir_search_gen;
    all_commands(&mut commands);
    app.on_matrix(MatrixEvent::DirectoryResults(DirectoryPage {
        generation: g,
        append: false,
        rooms: vec![PublicRoom {
            room_id: "!club:other.org".into(),
            name: Some("Tea Club".into()),
            alias: Some("#club:other.org".into()),
            topic: Some("Warm tea discussions".into()),
            avatar: None,
            joined_members: 18,
            world_readable: false,
            knock: true,
            joined: false,
        }],
        has_more: false,
    }));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        &app.modal,
        Some(Modal::New(p)) if p.stage == Stage::Preview && p.preview_loading && p.preview_from_browse
    ));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Preview { target, via, .. }]
            if target == "#club:other.org" && via == &["other.org".to_owned()]
    ));

    let req = app.manage.requests;
    answer(
        &mut app,
        ManageEvent::Preview {
            request: req,
            result: Ok(Box::new(RoomPreview {
                room_id: "!club:other.org".into(),
                canonical_alias: Some("#club:other.org".into()),
                name: Some("Tea Club".into()),
                topic: Some("Warm tea discussions".into()),
                avatar: None,
                joined_members: 18,
                join_rule: PreviewJoinRule::Knock,
                encrypted: None,
                world_readable: false,
                membership: PreviewMembership::None,
                via: vec!["other.org".into()],
                space: false,
            })),
        },
    );
    insta::assert_snapshot!("room_preview_knock", screen(&mut app, &mut terminal));

    // Esc goes back to Browse preserving directory results; Enter opens Preview again.
    app.on_event(key(KeyCode::Esc));
    assert!(matches!(
        &app.modal,
        Some(Modal::New(p)) if p.stage == Stage::Browse && p.dir_results.len() == 1
    ));
    app.on_event(key(KeyCode::Enter));
    sent(&mut commands);
    let req2 = app.manage.requests;
    answer(
        &mut app,
        ManageEvent::Preview {
            request: req2,
            result: Ok(Box::new(RoomPreview {
                room_id: "!club:other.org".into(),
                canonical_alias: Some("#club:other.org".into()),
                name: Some("Tea Club".into()),
                topic: Some("Warm tea discussions".into()),
                avatar: None,
                joined_members: 18,
                join_rule: PreviewJoinRule::Knock,
                encrypted: None,
                world_readable: false,
                membership: PreviewMembership::None,
                via: vec!["other.org".into()],
                space: false,
            })),
        },
    );

    // Move to Reason, type reason, Enter advances to Ask to join, Enter sends Knock.
    app.on_event(key(KeyCode::BackTab));
    type_text(&mut app, "I love oolong");
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Knock { target, reason: Some(r), .. }]
            if target == "#club:other.org" && r == "I love oolong"
    ));

    let knock_req = app.manage.requests;
    answer(
        &mut app,
        ManageEvent::Knocked {
            request: knock_req,
            result: Ok("!club:other.org".into()),
        },
    );
    assert!(app.modal.is_none());

    // Pending knock appears in sidebar and blocks member-only actions cleanly.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        summary(CHAT, "bob", RoomCategory::Person),
        summary("!club:other.org", "Tea Club", RoomCategory::Knock),
    ]));
    assert_eq!(app.room().map(|r| r.id.as_str()), Some("!club:other.org"));
    assert_eq!(app.room().map(|r| r.kind), Some(RoomKind::Knock));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Pending knocks");
    find(&text, "asked to join this room");
    find(&text, "Withdraw");
    app.after_a_pause();

    // Trying to invite / toggle favourite / open search on pending knock is refused.
    app.open_new(Stage::Invite);
    assert!(app.modal.is_none());
    assert_eq!(
        app.toast.as_ref().map(|t| t.0.as_str()),
        Some("Wait for your join request to be accepted first")
    );
    app.manage_click(Click::Favourite);
    assert!(sent(&mut commands).is_empty());

    // Palette labels Leave as "Withdraw join request for Tea Club…" and Room info uses Withdraw confirm.
    app.on_event(ctrl('p'));
    let pal_text = screen(&mut app, &mut terminal);
    assert!(
        !pal_text.contains("Decline the invitation"),
        "unexpected Invite copy in palette:\n{pal_text}"
    );
    app.on_event(key(KeyCode::Esc));

    app.on_event(key(KeyCode::F(4)));
    sent(&mut commands);
    app.on_event(key(KeyCode::Enter)); // first Enter on Leave -> "Withdraw request" confirm
    assert!(screen(&mut app, &mut terminal).contains("Enter again to withdraw"));
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Esc));
    sent(&mut commands);

    // The timeline's Withdraw pill asks there too (`super::again` has what answers it).
    all_commands(&mut commands);
    app.perform(Action::WithdrawKnock);
    assert!(screen(&mut app, &mut terminal).contains("Enter again to withdraw"));
    assert!(matches!(
        all_commands(&mut commands).as_slice(),
        [MatrixCmd::Manage(ManageCmd::Info { room_id })] if room_id == "!club:other.org"
    ));
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());

    // Accepting our knock server-side promotes the room and triggers timeline load.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        summary(CHAT, "bob", RoomCategory::Person),
        summary("!club:other.org", "Tea Club", RoomCategory::Room),
    ]));
    assert_eq!(app.room().map(|r| r.kind), Some(RoomKind::Room));
    let cmds = all_commands(&mut commands);
    assert!(
        cmds.iter().any(
            |c| matches!(c, MatrixCmd::OpenRoom { room_id, .. } if room_id == "!club:other.org")
        )
    );
    assert!(
        cmds.iter().any(
            |c| matches!(c, MatrixCmd::FetchMembers { room_id } if room_id == "!club:other.org")
        )
    );
}

#[test]
fn link_opens_preview_and_membership_variants() {
    use crate::manage::PreviewButton;
    use crate::matrix::{PreviewJoinRule, PreviewMembership, RoomPreview};

    let (mut app, _terminal, mut commands) = connected();
    all_commands(&mut commands);
    assert!(app.try_open_matrix_link("https://matrix.to/#/#club:other.org"));
    assert!(matches!(
        &app.modal,
        Some(Modal::New(p))
            if p.stage == Stage::Preview
                && p.preview_loading
                && !p.preview_from_browse
                && p.preview_target == "#club:other.org"
    ));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Preview { target, via, .. }]
            if target == "#club:other.org" && via.is_empty()
    ));

    let mut base_preview = RoomPreview {
        room_id: "!club:other.org".into(),
        canonical_alias: Some("#club:other.org".into()),
        name: Some("Tea Club".into()),
        topic: None,
        avatar: None,
        joined_members: 4,
        join_rule: PreviewJoinRule::Knock,
        encrypted: Some(true),
        world_readable: false,
        membership: PreviewMembership::None,
        via: vec![],
        space: false,
    };

    let cases = [
        (
            PreviewMembership::Joined,
            vec![PreviewButton::Open, PreviewButton::Cancel],
        ),
        (
            PreviewMembership::Invited,
            vec![PreviewButton::Accept, PreviewButton::Cancel],
        ),
        (
            PreviewMembership::Knocked,
            vec![PreviewButton::Withdraw, PreviewButton::Cancel],
        ),
        (PreviewMembership::Banned, vec![PreviewButton::Cancel]),
    ];
    for (membership, expected) in cases {
        assert!(app.try_open_matrix_link("matrix:r/club:other.org"));
        sent(&mut commands);
        let req = app.manage.requests;
        let mut p = base_preview.clone();
        p.membership = membership;
        answer(
            &mut app,
            ManageEvent::Preview {
                request: req,
                result: Ok(Box::new(p)),
            },
        );
        let Some(Modal::New(popup)) = &app.modal else {
            panic!("expected Preview modal for {membership:?}");
        };
        assert_eq!(popup.preview_buttons(), expected);
    }

    // PreviewButton::Open on an already-known local room switches straight to it without re-joining.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        summary("!club:other.org", "Tea Club", RoomCategory::Room),
    ]));
    app.open_room(0);
    all_commands(&mut commands);
    assert!(app.try_open_matrix_link("https://matrix.to/#/#club:other.org"));
    sent(&mut commands);
    let req = app.manage.requests;
    base_preview.membership = PreviewMembership::Joined;
    answer(
        &mut app,
        ManageEvent::Preview {
            request: req,
            result: Ok(Box::new(base_preview)),
        },
    );
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.room().map(|r| r.id.as_str()), Some("!club:other.org"));
    assert!(sent(&mut commands).is_empty());

    // Preview failure still allows falling back to Join / Ask to join / Cancel.
    assert!(app.try_open_matrix_link("https://matrix.to/#/%21broken:other.org"));
    sent(&mut commands);
    let req = app.manage.requests;
    answer(
        &mut app,
        ManageEvent::Preview {
            request: req,
            result: Err("unreachable".into()),
        },
    );
    let Some(Modal::New(popup)) = &app.modal else {
        panic!("expected fallback Preview modal");
    };
    assert_eq!(
        popup.preview_buttons(),
        vec![
            PreviewButton::Join,
            PreviewButton::Knock,
            PreviewButton::Cancel
        ]
    );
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

/// "Upgrade room…": asked first (on Cancel), sent once confirmed, and the new room
/// opens when it is there while the old one leaves the list; in a bridged room it
/// is greyed with the reason and refused.
#[test]
fn upgrading_a_room_asks_first_and_then_opens_the_new_room() {
    use crate::matrix::RoomSettingsPower;
    use crate::replaced::Lineage;
    const NEW: &str = "!rats2:example.org";

    let (mut app, mut terminal, mut commands) = connected();
    app.open_room(0);
    with_info(&mut app, &mut commands);
    let upgradable = || RoomDetails {
        version: Some("10".into()),
        settings_power: RoomSettingsPower {
            can_upgrade: true,
            ..RoomSettingsPower::default()
        },
        ..details()
    };
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(upgradable())),
        },
    );
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.settings_open = true;
        i.select(InfoRow::Setting(RoomSetting::Upgrade));
    }
    let text = screen(&mut app, &mut terminal);
    find(&text, "Upgrade room…");
    find(&text, "version 10 · upgrade…");

    // Asked first; Enter on the Cancel it starts on closes the question.
    later_enter(&mut app);
    let text = screen(&mut app, &mut terminal);
    find(&text, "closes this one for good");
    find(&text, "Members have to follow");
    find(&text, "[Upgrade room]");
    insta::assert_snapshot!("room_settings_upgrade_confirm", text);
    later_enter(&mut app);
    assert!(info(&app).on_top.page().is_none());
    assert!(sent(&mut commands).is_empty());

    // Confirmed: sent, and the popup waits for the answer.
    later_enter(&mut app);
    app.on_event(key(KeyCode::Tab));
    later_enter(&mut app);
    let request = match sent(&mut commands).as_slice() {
        [ManageCmd::Upgrade { request, room_id }] if room_id == ROOM => *request,
        other => panic!("{other:?}"),
    };
    assert!(info(&app).busy.is_some());
    // The tombstone the upgrade made may come first: the question stays.
    let mut closed = upgradable();
    closed.tombstoned = true;
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(closed)),
        },
    );
    assert!(info(&app).on_top.page().is_some());
    answer(
        &mut app,
        ManageEvent::Opened {
            request,
            result: Ok(NEW.into()),
        },
    );
    assert!(app.modal.is_none());
    // The new room opens once it is listed, and the old room leaves the list.
    let old = RoomSummary {
        lineage: Lineage {
            tombstoned: true,
            successor: Some(NEW.into()),
            ..Lineage::default()
        },
        ..summary(ROOM, "Rats", RoomCategory::Room)
    };
    let new = RoomSummary {
        lineage: Lineage {
            predecessor: Some(ROOM.into()),
            ..Lineage::default()
        },
        ..summary(NEW, "Rats", RoomCategory::Room)
    };
    app.on_matrix(MatrixEvent::Rooms(vec![
        old,
        summary(CHAT, "bob", RoomCategory::Person),
        new,
    ]));
    assert_eq!(app.room().map(|room| room.id.as_str()), Some(NEW));
    assert!(!app.rooms.iter().any(|room| room.id == ROOM));
}

/// The rows inside the upgrade's popup on `text`, without its border.
fn upgrade_rows(text: &str) -> Vec<String> {
    popup_rows(text, " Upgrade room ")
}

/// The rows inside the popup with this title on `text`, without its border.
fn popup_rows(text: &str, name: &str) -> Vec<String> {
    let lines: Vec<Vec<char>> = text.lines().map(|line| line.chars().collect()).collect();
    let (top, left) = lines
        .iter()
        .enumerate()
        .find_map(|(y, line)| {
            let title = line
                .windows(name.chars().count())
                .position(|w| w.iter().collect::<String>() == name)?;
            let left = line[..title].iter().rposition(|c| *c == '╭')?;
            Some((y, left))
        })
        .unwrap_or_else(|| panic!("no {name:?} popup:\n{text}"));
    let right = (left + 1..lines[top].len())
        .find(|x| lines[top][*x] == '╮')
        .expect("its right corner");
    let bottom = (top + 1..lines.len())
        .find(|y| lines[*y].get(left) == Some(&'╰'))
        .expect("its bottom");
    (top + 1..bottom)
        .map(|y| lines[y][left + 1..right].iter().collect())
        .collect()
}

/// All the upgrade's text is there to be read at any size, scrolled to where the
/// window is too low for it, and its buttons, status line and hint stay in view.
#[test]
fn the_upgrade_confirmation_can_be_read_whole_at_any_size() {
    use crate::matrix::RoomSettingsPower;

    const WHOLE: &str = "This makes a new room and closes this one for good. The new \
        room gets the server's current room version (this one is version 10) and this \
        room's name, topic, settings and permissions. The messages stay here. Members \
        have to follow by themselves: this room shows them the way. Bots and \
        integrations have to be added to the new room again.";
    // The marks that say there is more are not of the text.
    let words = |rows: &[String]| {
        rows.iter()
            .map(|row| row.replace(['▲', '▼'], " "))
            .collect::<Vec<_>>()
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    for (width, height, scrolls) in [(80, 24, false), (41, 24, false), (41, 14, true)] {
        let (mut app, _, mut commands) = connected();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        app.open_room(0);
        with_info(&mut app, &mut commands);
        answer(
            &mut app,
            ManageEvent::Info {
                room_id: ROOM.into(),
                result: Ok(Box::new(RoomDetails {
                    version: Some("10".into()),
                    settings_power: RoomSettingsPower {
                        can_upgrade: true,
                        ..RoomSettingsPower::default()
                    },
                    ..details()
                })),
            },
        );
        if let Some(Modal::RoomInfo(i)) = &mut app.modal {
            i.settings_open = true;
            i.select(InfoRow::Setting(RoomSetting::Upgrade));
        }
        app.on_event(key(KeyCode::Enter));
        let first = screen(&mut app, &mut terminal);
        let size = format!("{width}x{height}");
        match (width, height) {
            (80, 24) => insta::assert_snapshot!("room_settings_upgrade_confirm_80x24", first),
            (41, 24) => insta::assert_snapshot!("room_settings_upgrade_confirm_phone", first),
            _ => {}
        }
        // Walked down a row at a time: each step shows one more row of the text.
        let mut rows = upgrade_rows(&first);
        let shown = rows.len() - 4;
        let mut read = rows[..shown].to_vec();
        let mut steps = 0;
        loop {
            assert!(rows[shown + 1].contains("[Upgrade room]"), "{size}");
            assert!(rows[shown + 1].contains("[Cancel]"), "{size}");
            assert!(
                rows[shown + 3].contains("The new room opens when"),
                "{size}"
            );
            if !rows[shown - 1].contains('▼') {
                break;
            }
            app.on_event(key(KeyCode::Down));
            rows = upgrade_rows(&screen(&mut app, &mut terminal));
            read.push(rows[shown - 1].clone());
            steps += 1;
            assert!(steps < 40, "{size}: the text does not end");
        }
        assert_eq!(words(&read), words(&[WHOLE.to_owned()]), "{size}");
        assert_eq!(steps > 0, scrolls, "{size}");
        let last = screen(&mut app, &mut terminal);
        // The hint keeps at least its way out.
        assert!(last.contains("Esc cancel"), "{size}");
        if width == 80 {
            assert!(
                last.contains("Tab switch · Enter confirm · Esc cancel"),
                "{size}"
            );
        }
        if scrolls {
            // Past the end it stays at the end; the wheel and Page Up go back.
            app.on_event(key(KeyCode::Down));
            assert_eq!(screen(&mut app, &mut terminal), last, "{size}");
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollUp,
                column: width / 2,
                row: height / 2,
                modifiers: KeyModifiers::NONE,
            }));
            app.on_event(key(KeyCode::PageUp));
            app.on_event(key(KeyCode::PageUp));
            app.on_event(key(KeyCode::PageUp));
            let back = upgrade_rows(&screen(&mut app, &mut terminal));
            assert!(back[0].contains("This makes a new room"), "{size}");
            assert!(!back[0].contains('▲'), "{size}");
        }
    }
}

const CHEESE: &str = "!cheese:example.org";
const MICE: &str = "!mice:example.org";

fn space(id: &str, name: &str, level: u8) -> crate::matrix::SpaceSummary {
    crate::matrix::SpaceSummary {
        id: id.into(),
        name: name.into(),
        level,
        rooms: Vec::new(),
        children: Vec::new(),
        can_edit: false,
    }
}

/// The details of a room of a current version whose settings are ours to change.
fn open_to_change() -> RoomDetails {
    RoomDetails {
        join_rule: Some(RoomJoinRule::Invite),
        known_rules: Some(crate::matrix::KnownRules {
            knock: true,
            restricted: true,
            knock_restricted: true,
        }),
        own_homeserver: Some("example.org".into()),
        settings_power: crate::matrix::RoomSettingsPower {
            can_join_rule: true,
            can_guests: true,
            can_history: true,
            can_aliases: true,
            ..Default::default()
        },
        ..details()
    }
}

fn tell(app: &mut App, details: RoomDetails) {
    answer(
        app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(details)),
        },
    );
}

/// Opens the room's info with `details` and its settings; the number of the request
/// for what only the server knows.
fn open_settings(
    app: &mut App,
    commands: &mut UnboundedReceiver<MatrixCmd>,
    details: RoomDetails,
) -> u64 {
    app.open_room(0);
    with_info(app, commands);
    tell(app, details);
    select(app, InfoRow::SettingsToggle);
    app.on_event(key(KeyCode::Enter));
    asked_access(commands)
}

fn asked_access(commands: &mut UnboundedReceiver<MatrixCmd>) -> u64 {
    match sent(commands).as_slice() {
        [ManageCmd::Access { request, room_id }] if room_id == ROOM => *request,
        other => panic!("not asked: {other:?}"),
    }
}

fn select(app: &mut App, row: InfoRow) {
    if let Some(Modal::RoomInfo(info)) = &mut app.modal {
        info.select(row);
        assert_eq!(info.current(), Some(row));
    }
}

fn access(
    room_id: &str,
    request: u64,
    listed: Result<bool, String>,
    guests: Result<RoomGuestAccess, String>,
) -> ManageEvent {
    ManageEvent::Access {
        request,
        room_id: room_id.into(),
        listed,
        guests,
    }
}

fn changed(app: &mut App, change: Change, result: Result<(), String>) {
    answer(
        app,
        ManageEvent::Done {
            room_id: ROOM.into(),
            change,
            result,
        },
    );
}

#[test]
fn what_only_the_server_knows_is_asked_for_when_the_settings_open_and_old_answers_are_dropped() {
    let (mut app, mut terminal, mut commands) = connected();
    app.open_room(0);
    with_info(&mut app, &mut commands);
    tell(&mut app, open_to_change());
    select(&mut app, InfoRow::SettingsToggle);
    // Looking at the room's info alone asks nothing of the kind.
    screen(&mut app, &mut terminal);
    assert!(sent(&mut commands).is_empty());
    app.on_event(key(KeyCode::Right));
    let first = asked_access(&mut commands);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Guest access    checking…");
    find(&text, "Room directory  checking…");
    // Not known yet: nothing to change, and Enter says so.
    select(&mut app, InfoRow::Setting(RoomSetting::Directory));
    app.on_event(key(KeyCode::Enter));
    assert!(info(&app).on_top.page().is_none());
    assert!(sent(&mut commands).is_empty());
    find(&screen(&mut app, &mut terminal), "has not answered yet");

    // Closed and opened again before the answer: it is asked for anew.
    select(&mut app, InfoRow::SettingsToggle);
    app.on_event(key(KeyCode::Left));
    assert!(sent(&mut commands).is_empty());
    app.on_event(key(KeyCode::Right));
    let second = asked_access(&mut commands);
    assert!(second > first);
    // The older answer, and one about another room, are not for this view.
    let yes = || (Ok(true), Ok(RoomGuestAccess::CanJoin));
    let (listed, guests) = yes();
    answer(&mut app, access(ROOM, first, listed, guests));
    let (listed, guests) = yes();
    answer(&mut app, access(CHAT, second, listed, guests));
    find(
        &screen(&mut app, &mut terminal),
        "Room directory  checking…",
    );
    answer(
        &mut app,
        access(ROOM, second, Ok(false), Ok(RoomGuestAccess::Forbidden)),
    );
    let text = screen(&mut app, &mut terminal);
    find(&text, "Guest access    Forbidden");
    find(&text, "Room directory  ○ not listed");
    // Each answer counts once.
    let (listed, guests) = yes();
    answer(&mut app, access(ROOM, second, listed, guests));
    find(
        &screen(&mut app, &mut terminal),
        "Room directory  ○ not listed",
    );
}

#[test]
fn a_directory_that_cannot_be_read_says_so_and_is_asked_again() {
    let (mut app, mut terminal, mut commands) = connected();
    let request = open_settings(&mut app, &mut commands, open_to_change());
    answer(
        &mut app,
        access(
            ROOM,
            request,
            Err("Could not look: the server did not answer in time".into()),
            Ok(RoomGuestAccess::CanJoin),
        ),
    );
    select(&mut app, InfoRow::Setting(RoomSetting::Directory));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Guest access    Can join");
    find(&text, "Room directory  could not be read");
    find(&text, "the server did not answer in time · Enter to");
    app.on_event(key(KeyCode::Enter));
    let request = asked_access(&mut commands);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Room directory  checking…");
    // What is known stays meanwhile.
    find(&text, "Guest access    Can join");

    // The worker starts anew: its answer will not come, and it is asked once more.
    app.on_matrix(MatrixEvent::Error("temporary failure".into()));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        ROOM,
        "Rats",
        RoomCategory::Room,
    )]));
    let again: Vec<u64> = sent(&mut commands)
        .iter()
        .filter_map(|command| match command {
            ManageCmd::Access { request, .. } => Some(*request),
            _ => None,
        })
        .collect();
    assert_eq!(again.len(), 1);
    assert!(again[0] > request);
    assert_eq!(info(&app).guests.known(), Some(&RoomGuestAccess::CanJoin));
    answer(
        &mut app,
        access(ROOM, request, Ok(true), Ok(RoomGuestAccess::Forbidden)),
    );
    assert!(info(&app).listed.value().is_none());
    answer(
        &mut app,
        access(ROOM, again[0], Ok(false), Ok(RoomGuestAccess::CanJoin)),
    );
    assert_eq!(info(&app).listed.known(), Some(&false));
}

#[test]
fn listing_a_room_asks_first_and_taking_it_off_does_not() {
    let (mut app, mut terminal, mut commands) = connected();
    let request = open_settings(&mut app, &mut commands, open_to_change());
    let no = Ok(RoomGuestAccess::Forbidden);
    answer(&mut app, access(ROOM, request, Ok(false), no));
    select(&mut app, InfoRow::Setting(RoomSetting::Directory));

    // The question starts on Cancel, and says what listing means.
    later_enter(&mut app);
    let text = screen(&mut app, &mut terminal);
    find(&text, "public in the directory of example.org");
    find(
        &text,
        "Anyone on the server can then find the room's name, topic and",
    );
    find(&text, "Who can join stays as it is.");
    // This one is encrypted.
    find(&text, "The messages stay encrypted");
    later_enter(&mut app);
    assert!(info(&app).on_top.page().is_none());
    assert!(sent(&mut commands).is_empty());
    // Esc leaves the question too, by the space bar it opens as well.
    app.on_event(key(KeyCode::Char(' ')));
    assert!(info(&app).on_top.page().is_some());
    app.on_event(key(KeyCode::Esc));
    assert!(info(&app).on_top.page().is_none());
    assert!(sent(&mut commands).is_empty());

    // Confirmed, and refused by the server: its words, and what holds is asked for.
    later_enter(&mut app);
    app.on_event(key(KeyCode::Tab));
    later_enter(&mut app);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetListed { room_id, listed: true }] if room_id == ROOM
    ));
    find(&screen(&mut app, &mut terminal), "Asking the server…");
    changed(
        &mut app,
        Change::Listed(true),
        Err("Could not list this in the public directory: not allowed (No.)".into()),
    );
    assert!(info(&app).on_top.page().is_none());
    let text = screen(&mut app, &mut terminal);
    find(&text, "Could not list this in the public directory");
    find(&text, "not allowed (No.)");
    find(&text, "Room directory  ○ not listed");
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Info { .. }, ManageCmd::Access { .. }]
    ));

    // By mouse, and granted.
    click_on(&mut app, &mut terminal, "Room directory");
    click_on(&mut app, &mut terminal, "[List room]");
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetListed { listed: true, .. }]
    ));
    changed(&mut app, Change::Listed(true), Ok(()));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Room directory  ● listed");
    assert_eq!(
        app.toast.as_ref().unwrap().0,
        "Listed in the public directory"
    );
    // The answer from before the change comes late, and does not undo it here.
    let request = app.manage.requests;
    let no = Ok(RoomGuestAccess::Forbidden);
    answer(&mut app, access(ROOM, request, Ok(false), no));
    find(&screen(&mut app, &mut terminal), "Room directory  ● listed");

    // Taken off at once.
    later_enter(&mut app);
    assert!(info(&app).on_top.page().is_none());
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetListed { listed: false, .. }]
    ));
    changed(&mut app, Change::Listed(false), Ok(()));
    find(
        &screen(&mut app, &mut terminal),
        "Room directory  ○ not listed",
    );
}

#[test]
fn a_room_listed_elsewhere_meanwhile_needs_no_confirmation_any_more() {
    let (mut app, _terminal, mut commands) = connected();
    let request = open_settings(&mut app, &mut commands, open_to_change());
    let no = || Ok(RoomGuestAccess::Forbidden);
    answer(&mut app, access(ROOM, request, Ok(false), no()));
    // Asked again while the old answer is still shown.
    app.ask_access();
    let request = asked_access(&mut commands);
    select(&mut app, InfoRow::Setting(RoomSetting::Directory));
    app.on_event(key(KeyCode::Enter));
    assert!(info(&app).on_top.page().is_some());
    answer(&mut app, access(ROOM, request, Ok(true), no()));
    assert!(info(&app).on_top.page().is_none());
    assert!(info(&app).notice.is_some());
    assert!(sent(&mut commands).is_empty());
}

#[test]
fn listing_is_left_to_the_server_which_may_refuse_someone_without_rights() {
    let (mut app, mut terminal, mut commands) = connected();
    let mut plain = open_to_change();
    plain.settings_power = Default::default();
    let request = open_settings(&mut app, &mut commands, plain);
    let no = Ok(RoomGuestAccess::Forbidden);
    answer(&mut app, access(ROOM, request, Ok(false), no));
    // The room's own settings are greyed; the server's admins may list any room.
    select(&mut app, InfoRow::Setting(RoomSetting::GuestAccess));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Guest access    Forbidden (read-only)");
    find(&text, "you do not have permission to change guest access");
    app.on_event(key(KeyCode::Down));
    let text = screen(&mut app, &mut terminal);
    find(&text, "›   Room directory  ○ not listed");
    find(&text, "The server may refuse");
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Enter));
    assert!(info(&app).on_top.page().is_none());
    assert!(info(&app).error.is_some());
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    assert!(info(&app).error.is_none());
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::ListConfirm { focus: 2, .. })
    ));
}

#[test]
fn guest_access_is_chosen_from_the_two_there_are() {
    let (mut app, mut terminal, mut commands) = connected();
    let request = open_settings(&mut app, &mut commands, open_to_change());
    let yes = Ok(RoomGuestAccess::CanJoin);
    answer(&mut app, access(ROOM, request, Ok(false), yes));
    select(&mut app, InfoRow::Setting(RoomSetting::GuestAccess));
    later_enter(&mut app);
    let text = screen(&mut app, &mut terminal);
    find(&text, "▸ Can join (current)");
    find(&text, "people without an account");
    // What it is already changes nothing.
    later_enter(&mut app);
    assert!(info(&app).on_top.page().is_none());
    assert!(sent(&mut commands).is_empty());

    later_enter(&mut app);
    app.on_event(key(KeyCode::Up));
    later_enter(&mut app);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetGuestAccess {
            room_id,
            access: RoomGuestAccess::Forbidden,
        }] if room_id == ROOM
    ));
    changed(
        &mut app,
        Change::GuestAccess(RoomGuestAccess::Forbidden),
        Ok(()),
    );
    assert!(info(&app).on_top.page().is_none());
    let text = screen(&mut app, &mut terminal);
    find(&text, "Guest access    Forbidden");
    find(&text, "Guest access updated");

    // The right goes while the choice is open: so does the choice.
    later_enter(&mut app);
    assert!(info(&app).on_top.page().is_some());
    let mut weak = open_to_change();
    weak.settings_power.can_guests = false;
    tell(&mut app, weak);
    assert!(info(&app).on_top.page().is_none());
    assert!(info(&app).error.is_some());
}

/// The ids of the spaces the command lets in and no longer lets in.
fn join_rule_sent(
    commands: &mut UnboundedReceiver<MatrixCmd>,
) -> (RoomJoinRule, Vec<String>, Vec<String>) {
    match sent(commands).pop() {
        Some(ManageCmd::SetJoinRule {
            room_id,
            rule,
            add,
            remove,
        }) if room_id == ROOM => (rule, add, remove),
        other => panic!("no join rule sent: {other:?}"),
    }
}

#[test]
fn the_members_of_the_ticked_spaces_may_join() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Spaces(vec![
        space(CHEESE, "Cheese", 0),
        space(MICE, "Mice", 1),
        // Under two spaces, listed twice, chosen once.
        space(MICE, "Mice", 1),
        // A room is not let in by itself.
        space(ROOM, "Itself", 0),
    ]));
    open_settings(&mut app, &mut commands, open_to_change());
    select(&mut app, InfoRow::Setting(RoomSetting::JoinRule));
    later_enter(&mut app);
    for _ in 0..3 {
        app.on_event(key(KeyCode::Down));
    }
    find(&screen(&mut app, &mut terminal), "▸ Members of a space");
    later_enter(&mut app);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Spaces whose members may join");
    find(&text, "▸ ○ Cheese");
    find(&text, "  ○ Cheese › Mice");
    assert!(!text.contains("Itself"), "{text}");
    assert_eq!(text.matches("› Mice").count(), 1, "{text}");
    assert!(sent(&mut commands).is_empty());

    // None ticked: nothing is sent, and it says why.
    later_enter(&mut app);
    assert!(sent(&mut commands).is_empty());
    find(
        &screen(&mut app, &mut terminal),
        crate::manage::NO_SPACE_CHOSEN,
    );
    // Esc goes back to the rules, on the one it came from, then out.
    app.on_event(key(KeyCode::Esc));
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::JoinRule { selected: 3 })
    ));
    later_enter(&mut app);

    // Both, by key and by mouse; the button saves.
    app.on_event(key(KeyCode::Char(' ')));
    click_on(&mut app, &mut terminal, "Cheese › Mice");
    let text = screen(&mut app, &mut terminal);
    find(&text, "● Cheese");
    find(&text, "▸ ● Cheese › Mice");
    click_on(&mut app, &mut terminal, "[Save]");
    let (rule, add, remove) = join_rule_sent(&mut commands);
    assert_eq!(rule, RoomJoinRule::Restricted);
    assert_eq!(add, [CHEESE, MICE]);
    assert!(remove.is_empty());
    changed(&mut app, Change::JoinRule, Ok(()));
    assert!(info(&app).on_top.page().is_none());
}

fn allowed(id: &str, name: Option<&str>) -> crate::matrix::AllowedSpace {
    crate::matrix::AllowedSpace {
        id: id.into(),
        name: name.map(str::to_owned),
    }
}

#[test]
fn a_space_the_user_is_not_in_stays_until_it_is_unticked() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Spaces(vec![
        space(CHEESE, "Cheese", 0),
        space(MICE, "Mice", 0),
    ]));
    let restricted = |spaces: Vec<crate::matrix::AllowedSpace>| {
        let mut details = open_to_change();
        details.join_rule = Some(RoomJoinRule::Restricted);
        details.allow.spaces = spaces;
        details.allow.others = 1;
        details
    };
    let theirs = || allowed("!theirs:example.org", None);
    let mice = || allowed(MICE, Some("Mice"));
    open_settings(&mut app, &mut commands, restricted(vec![theirs(), mice()]));
    let text = screen(&mut app, &mut terminal);
    // The second name has no room beside the count of the others, which stays.
    find(&text, "Members of a space · a space you are not in,… (+1)");
    select(&mut app, InfoRow::Setting(RoomSetting::JoinRule));
    later_enter(&mut app);
    find(
        &screen(&mut app, &mut terminal),
        "▸ Members of a space (current)",
    );
    later_enter(&mut app);
    // The room's own first, ticked.
    let text = screen(&mut app, &mut terminal);
    find(&text, "▸ ● a space you are not in");
    find(&text, "● Mice");
    find(&text, "○ Cheese");
    find(&text, "1 other condition stays as it is.");
    assert!(!text.contains("theirs"), "{text}");
    // As it is: nothing to save.
    later_enter(&mut app);
    assert!(info(&app).on_top.page().is_none());
    assert!(sent(&mut commands).is_empty());

    // Mice out, Cheese in; what the user is not in is not named, and stays.
    later_enter(&mut app);
    later_enter(&mut app);
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Char(' ')));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Char(' ')));
    // Someone else lets another space in and takes Mice out meanwhile: that is
    // followed, and what the user ticked stays so.
    let new = || allowed("!new:example.org", None);
    tell(&mut app, restricted(vec![theirs(), new()]));
    later_enter(&mut app);
    let (rule, add, remove) = join_rule_sent(&mut commands);
    assert_eq!(rule, RoomJoinRule::Restricted);
    assert_eq!(add, [CHEESE]);
    assert!(remove.is_empty(), "{remove:?}");
    changed(&mut app, Change::JoinRule, Err("Could not: no".into()));
    find(&screen(&mut app, &mut terminal), "Could not: no");
    sent(&mut commands);

    // Taken out by the user, then: that is what is sent.
    app.on_event(key(KeyCode::Home));
    app.on_event(key(KeyCode::Char(' ')));
    app.on_event(key(KeyCode::Tab));
    later_enter(&mut app);
    let (_, add, remove) = join_rule_sent(&mut commands);
    assert_eq!(add, [CHEESE]);
    assert_eq!(remove, ["!theirs:example.org"]);
    changed(&mut app, Change::JoinRule, Ok(()));

    // The right to change it goes while the spaces are open: so do they.
    later_enter(&mut app);
    later_enter(&mut app);
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::JoinSpaces { .. })
    ));
    let mut weak = restricted(vec![theirs()]);
    weak.settings_power.can_join_rule = false;
    tell(&mut app, weak);
    assert!(info(&app).on_top.page().is_none());
    find(
        &screen(&mut app, &mut terminal),
        "no longer allowed to change who can join",
    );
}

#[test]
fn a_room_version_too_old_for_a_rule_greys_it_and_says_which_one_it_needs() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Spaces(vec![space(CHEESE, "Cheese", 0)]));
    let version = |rules: Option<(bool, bool)>| {
        let mut details = open_to_change();
        details.known_rules =
            rules.map(|(restricted, knock_restricted)| crate::matrix::KnownRules {
                knock: restricted,
                restricted,
                knock_restricted,
            });
        details
    };
    open_settings(&mut app, &mut commands, version(Some((false, false))));
    select(&mut app, InfoRow::Setting(RoomSetting::JoinRule));
    app.on_event(key(KeyCode::Enter));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Knock to join · needs room version 7 or newer");
    find(&text, "Members of a space · needs room version 8 or newer");
    find(
        &text,
        "Space members or knock · needs room version 10 or newer",
    );
    // Neither by mouse nor by key, and it says why.
    click_on(&mut app, &mut terminal, "Members of a space ·");
    find(
        &screen(&mut app, &mut terminal),
        "Not possible in this room: needs room version 8 or newer.",
    );
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    find(
        &screen(&mut app, &mut terminal),
        "Not possible in this room: needs room version 10 or newer.",
    );
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::JoinRule { selected: 4 })
    ));
    assert!(sent(&mut commands).is_empty());

    // Version 8 and 9 know the one and not the other.
    tell(&mut app, version(Some((true, false))));
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains("version 8 or newer"), "{text}");
    find(&text, "needs room version 10 or newer");
    // One that is not known here: neither, unless the room has it already.
    tell(&mut app, version(None));
    let text = screen(&mut app, &mut terminal);
    assert_eq!(text.matches("· unknown room version").count(), 2);
    let mut custom = version(None);
    custom.join_rule = Some(RoomJoinRule::KnockRestricted);
    custom.allow.spaces = vec![allowed(CHEESE, Some("Cheese"))];
    tell(&mut app, custom);
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::JoinSpaces {
            rule: RoomJoinRule::KnockRestricted,
            ..
        })
    ));
    find(
        &screen(&mut app, &mut terminal),
        "can join by themselves. Everyone",
    );
}

#[test]
fn a_list_of_spaces_that_is_too_long_is_shown_and_not_changed() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Spaces(vec![space(CHEESE, "Cheese", 0)]));
    let mut long = open_to_change();
    long.join_rule = Some(RoomJoinRule::Restricted);
    long.allow.locked = Some(crate::matrix::AllowLock::TooLong);
    open_settings(&mut app, &mut commands, long.clone());
    select(&mut app, InfoRow::Setting(RoomSetting::JoinRule));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Members of a space · too many to show (read-only)");
    find(&text, "is too long to be changed");
    app.on_event(key(KeyCode::Enter));
    assert!(info(&app).on_top.page().is_none());
    assert!(info(&app).error.is_some());

    // Left over under a plain rule, it only stands in the way of the rules that use it.
    long.join_rule = Some(RoomJoinRule::Invite);
    tell(&mut app, long);
    app.on_event(key(KeyCode::Enter));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Members of a space · its list of spaces is too long");
    click_on(&mut app, &mut terminal, "Members of a space ·");
    assert!(sent(&mut commands).is_empty());
    click_on(&mut app, &mut terminal, "Knock to join");
    assert_eq!(
        join_rule_sent(&mut commands),
        (RoomJoinRule::Knock, Vec::new(), Vec::new())
    );
    changed(&mut app, Change::JoinRule, Ok(()));

    // Grown too long while the spaces are being ticked: they go, and say why.
    tell(&mut app, open_to_change());
    select(&mut app, InfoRow::Setting(RoomSetting::JoinRule));
    app.on_event(key(KeyCode::Enter));
    click_on(&mut app, &mut terminal, "Members of a space");
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::JoinSpaces { .. })
    ));
    let mut grown = open_to_change();
    grown.allow.locked = Some(crate::matrix::AllowLock::TooLong);
    tell(&mut app, grown);
    assert!(info(&app).on_top.page().is_none());
    assert_eq!(
        info(&app).error.as_deref(),
        Some(crate::matrix::AllowLock::TooLong.reason())
    );
}

/// The new views at the sizes that matter: whole at 80×24, and on a phone (upright,
/// and lying with little height) with their buttons, status line and hint in view.
#[test]
fn the_access_settings_fit_and_scroll_in_a_small_window() {
    for (width, height) in [(80, 24), (41, 24), (41, 14)] {
        let size = format!("{width}x{height}");
        let snap = |name: &str| format!("room_access_{name}_{size}");
        let (mut app, _, mut commands) = connected();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let spaces: Vec<_> = (1..=30)
            .map(|n| {
                let name = format!("Space number {n} with quite a long name to it, 猫 and all");
                space(&format!("!s{n}:example.org"), &name, 0)
            })
            .collect();
        app.on_matrix(MatrixEvent::Spaces(spaces));
        let mut details = open_to_change();
        details.join_rule = Some(RoomJoinRule::KnockRestricted);
        details.allow.spaces = vec![allowed("!theirs:example.org", None)];
        details.allow.others = 2;
        details.known_rules = Some(crate::matrix::KnownRules {
            knock: true,
            restricted: false,
            knock_restricted: false,
        });
        let request = open_settings(&mut app, &mut commands, details);
        let no = Ok(RoomGuestAccess::Forbidden);
        answer(&mut app, access(ROOM, request, Ok(false), no));

        // The question before listing, read to its end.
        select(&mut app, InfoRow::Setting(RoomSetting::Directory));
        insta::assert_snapshot!(snap("rows"), screen(&mut app, &mut terminal));
        app.on_event(key(KeyCode::Enter));
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!(snap("listing"), text);
        let mut seen = popup_rows(&text, " Public directory ");
        for _ in 0..20 {
            app.on_event(key(KeyCode::Down));
            let rows = popup_rows(&screen(&mut app, &mut terminal), " Public directory ");
            assert!(rows.iter().any(|row| row.contains("[Cancel]")), "{size}");
            seen.extend(rows);
        }
        for word in ["example.org", "picture", "everyone", "encrypted;"] {
            assert!(seen.iter().any(|row| row.contains(word)), "{size}: {word}");
        }
        assert!(screen(&mut app, &mut terminal).contains("Esc cancel"));
        app.on_event(key(KeyCode::Esc));

        // Every rule can be reached, also where they do not all fit.
        select(&mut app, InfoRow::Setting(RoomSetting::JoinRule));
        app.on_event(key(KeyCode::Enter));
        insta::assert_snapshot!(snap("rules"), screen(&mut app, &mut terminal));
        for rule in RoomJoinRule::EDITABLE {
            app.on_event(key(KeyCode::Down));
            let text = screen(&mut app, &mut terminal);
            assert!(text.contains("▸ "), "{size} {rule:?}: {text}");
        }
        assert!(matches!(
            info(&app).on_top.page(),
            Some(SettingSubview::JoinRule { selected: 4 })
        ));

        // The spaces: from the first to the last, with everything around them.
        app.on_event(key(KeyCode::Enter));
        insta::assert_snapshot!(snap("spaces"), screen(&mut app, &mut terminal));
        for n in 1..=30 {
            app.on_event(key(KeyCode::Down));
            let text = screen(&mut app, &mut terminal);
            find(&text, &format!("▸ ○ Space number {n} "));
            find(&text, "[Save]");
            find(&text, "[Back]");
            find(&text, "Esc back");
            find(&text, "At least one space is needed");
        }
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Char(' ')));
        let text = screen(&mut app, &mut terminal);
        find(&text, "▸ ● Space number 30 ");
        // The wheel moves along the list too.
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: width / 2,
            row: height / 2,
            modifiers: KeyModifiers::NONE,
        }));
        let text = screen(&mut app, &mut terminal);
        assert!(!text.contains("▸ ● Space number 30 "), "{size}: {text}");
        assert!(sent(&mut commands).is_empty());
    }
}

#[test]
fn the_demo_shows_the_access_settings_and_changes_nothing() {
    let mut app = App::demo();
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
    app.on_event(key(KeyCode::F(4)));
    select(&mut app, InfoRow::SettingsToggle);
    app.on_event(key(KeyCode::Enter));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Guest access    Forbidden (read-only)");
    find(&text, "Room directory  ○ not listed");
    select(&mut app, InfoRow::Setting(RoomSetting::Directory));
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    find(&screen(&mut app, &mut terminal), NO_ACCOUNT);
    assert_eq!(info(&app).listed.known(), Some(&false));
}

/// Just after joining, the room's permissions may not have arrived: the upgrade is
/// greyed with that reason (not the lack of rights) until they do.
#[test]
fn an_upgrade_waits_for_the_rooms_permissions_to_arrive() {
    use crate::matrix::RoomSettingsPower;

    let (mut app, mut terminal, mut commands) = connected();
    app.open_room(0);
    with_info(&mut app, &mut commands);
    let arrived = || RoomDetails {
        version: Some("10".into()),
        settings_power: RoomSettingsPower {
            can_upgrade: true,
            ..RoomSettingsPower::default()
        },
        ..details()
    };
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(RoomDetails {
                settings_power: RoomSettingsPower::default(),
                permissions_pending: true,
                ..arrived()
            })),
        },
    );
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.settings_open = true;
        i.select(InfoRow::Setting(RoomSetting::Upgrade));
    }
    let text = screen(&mut app, &mut terminal);
    find(&text, "version 10 (loading…)");
    find(&text, "have not arrived yet");
    assert!(!text.contains("permission to upgrade"), "{text}");
    app.on_event(key(KeyCode::Enter));
    assert!(info(&app).on_top.page().is_none());
    assert_eq!(
        info(&app).error.as_deref(),
        Some(crate::manage::PERMISSIONS_NOT_YET)
    );
    assert!(sent(&mut commands).is_empty());
    // Arrived: it can be done.
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(arrived())),
        },
    );
    let text = screen(&mut app, &mut terminal);
    find(&text, "version 10 · upgrade…");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::UpgradeConfirm { .. })
    ));
}

#[test]
fn a_bridged_room_is_not_upgraded_from_its_info() {
    use crate::matrix::RoomSettingsPower;

    let (mut app, mut terminal, mut commands) = connected();
    app.open_room(0);
    with_info(&mut app, &mut commands);
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(RoomDetails {
                version: Some("10".into()),
                settings_power: RoomSettingsPower {
                    can_upgrade: true,
                    ..RoomSettingsPower::default()
                },
                ..details()
            })),
        },
    );
    // Found to be bridged while the info is open.
    app.on_matrix(MatrixEvent::RoomBridges {
        room_id: ROOM.into(),
        networks: vec!["Signal".into()],
    });
    assert!(info(&app).bridged);
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.settings_open = true;
        i.select(InfoRow::Setting(RoomSetting::Upgrade));
    }
    let text = screen(&mut app, &mut terminal);
    find(&text, "version 10 (bridged)");
    find(&text, "A bridged room can't be upgraded here.");
    app.on_event(key(KeyCode::Enter));
    assert!(info(&app).on_top.page().is_none());
    assert_eq!(
        info(&app).error.as_deref(),
        Some(crate::manage::BRIDGED_NO_UPGRADE)
    );
    assert!(sent(&mut commands).is_empty());
    // Opened again later, the room's bridges are known at once.
    app.close_manage();
    app.on_event(key(KeyCode::F(4)));
    assert!(info(&app).bridged);
    // Found bridged while the upgrade is being confirmed: withdrawn, and said why.
    app.on_matrix(MatrixEvent::RoomBridges {
        room_id: ROOM.into(),
        networks: Vec::new(),
    });
    assert!(!info(&app).bridged);
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.set_details(RoomDetails {
            version: Some("10".into()),
            settings_power: RoomSettingsPower {
                can_upgrade: true,
                ..RoomSettingsPower::default()
            },
            ..details()
        });
        i.settings_open = true;
        i.select(InfoRow::Setting(RoomSetting::Upgrade));
    }
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::UpgradeConfirm { .. })
    ));
    app.on_matrix(MatrixEvent::RoomBridges {
        room_id: ROOM.into(),
        networks: vec!["Signal".into()],
    });
    assert!(info(&app).on_top.page().is_none());
    assert_eq!(
        info(&app).error.as_deref(),
        Some(crate::manage::BRIDGED_NO_UPGRADE)
    );
}

#[test]
fn room_settings_toggle_all_views_and_guards() {
    use crate::matrix::{RoomPermissions, RoomSettingsPower};

    let (mut app, mut terminal, mut commands) = connected();
    app.open_room(0);
    app.on_event(key(KeyCode::F(4)));
    all_commands(&mut commands);

    let full_power = RoomSettingsPower {
        can_join_rule: true,
        can_history: true,
        can_guests: true,
        can_encrypt: true,
        can_avatar: true,
        can_aliases: true,
        can_permissions: true,
        can_upgrade: true,
    };
    let base_details = || RoomDetails {
        name: "Rats".into(),
        joined: 2,
        encrypted: Some(false),
        direct: false,
        join_rule: Some(RoomJoinRule::Invite),
        history_visibility: Some(RoomHistory::Invited),
        canonical_alias: Some("#main:example.org".into()),
        alt_aliases: vec!["#alt:example.org".into()],
        local_aliases: vec!["#main:example.org".into(), "#local:example.org".into()],
        own_homeserver: Some("example.org".into()),
        own_power_level: 100,
        settings_power: full_power,
        permissions: RoomPermissions {
            send_messages: 0,
            invite: 0,
            kick: 50,
            ban: 50,
            redact: 50,
            change_settings: 50,
            power_levels_event_level: 50,
            explicit_power_levels_rule: false,
        },
        members: vec![member("me", MemberRole::Admin, false)],
        ..RoomDetails::default()
    };

    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(base_details())),
    }));

    // Collapsed by default right above Members.
    let text = screen(&mut app, &mut terminal);
    find(&text, "▸ Room settings");
    assert!(!info(&app).settings_open);

    // Expand with Enter / Space / Right, collapse with Left.
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::SettingsToggle);
    }
    app.on_event(key(KeyCode::Right));
    assert!(info(&app).settings_open);
    let text = screen(&mut app, &mut terminal);
    find(&text, "▾ Room settings");
    find(&text, "Who can join");
    find(&text, "Permissions");
    insta::assert_snapshot!("room_info_settings_expanded", text);

    app.on_event(key(KeyCode::Left));
    assert!(!info(&app).settings_open);
    app.on_event(key(KeyCode::Char(' ')));
    assert!(info(&app).settings_open);
    // Each time they open, what only the server knows is asked for.
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Access { request: first, room_id }, ManageCmd::Access { request: second, .. }]
            if room_id == ROOM && first < second
    ));

    // 1. Join rule picker.
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::JoinRule));
    }
    later_enter(&mut app);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Who can join");
    find(&text, "Invite only (current)");
    app.on_event(key(KeyCode::Down));
    later_enter(&mut app);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetJoinRule {
            room_id,
            rule: RoomJoinRule::Knock,
            add,
            remove,
        }] if room_id == ROOM && add.is_empty() && remove.is_empty()
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::JoinRule,
        result: Ok(()),
    }));
    assert!(info(&app).on_top.page().is_none());

    // A private (or unknown) join rule is clearly read-only and refuses editing.
    let mut private = base_details();
    private.join_rule = Some(RoomJoinRule::Private);
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(private)),
    }));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Private (read-only)");
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::JoinRule));
    }
    later_enter(&mut app);
    assert!(info(&app).on_top.page().is_none());
    assert!(info(&app).error.is_some());

    // Restore editable details.
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(base_details())),
    }));

    // 2. History visibility shows prominent warning about future messages.
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::History));
    }
    later_enter(&mut app);
    let text = screen(&mut app, &mut terminal);
    find(&text, "WARNING:");
    find(&text, "only affects future");
    find(&text, "messages.");
    insta::assert_snapshot!("room_settings_history_warning", text);
    app.on_event(key(KeyCode::Down));
    later_enter(&mut app);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetHistoryVisibility {
            room_id,
            visibility: RoomHistory::Joined
        }] if room_id == ROOM
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::HistoryVisibility,
        result: Ok(()),
    }));

    // 3. Encryption requires exact ENCRYPT confirmation and cannot be turned off once on.
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::Encryption));
    }
    later_enter(&mut app);
    type_text(&mut app, "encrypt");
    later_enter(&mut app);
    assert!(sent(&mut commands).is_empty());
    let text = screen(&mut app, &mut terminal);
    find(&text, "Type ENCRYPT in capitals");
    for _ in 0..7 {
        app.on_event(key(KeyCode::Backspace));
    }
    type_text(&mut app, "ENCRYPT");
    later_enter(&mut app);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::EnableEncryption { room_id }] if room_id == ROOM
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::EnableEncryption,
        result: Ok(()),
    }));
    let mut enc_on = base_details();
    enc_on.encrypted = Some(true);
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(enc_on)),
    }));
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::Encryption));
    }
    later_enter(&mut app);
    assert!(info(&app).on_top.page().is_none());
    let text = screen(&mut app, &mut terminal);
    find(&text, "on · cannot be turned off");

    // 4. Room picture: shared Tab completion + dropped file paste + upload + remove.
    let pic_dir =
        std::env::temp_dir().join(format!("matrix-rat-room-pic-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&pic_dir);
    std::fs::create_dir_all(&pic_dir).unwrap();
    let pic_file = pic_dir.join("room-crest.png");
    let mut png_bytes = Vec::new();
    crate::images::demo_picture(32, 20)
        .write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    std::fs::write(&pic_file, &png_bytes).unwrap();

    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::Picture));
    }
    later_enter(&mut app);
    let prefix = pic_dir.join("room-cr").display().to_string();
    type_text(&mut app, &prefix);
    app.on_event(key(KeyCode::Tab));
    if let Some(SettingSubview::Picture { path, .. }) = info(&app).on_top.page() {
        assert_eq!(path.as_str(), pic_file.display().to_string());
    } else {
        panic!("expected Picture subview");
    }
    app.on_event(key(KeyCode::Esc));

    // Drag-and-drop paste fills path and sets ready notice even if non-empty.
    later_enter(&mut app);
    let pasted = format!("'{}'\n", pic_file.display());
    app.on_event(InputEvent::Paste(pasted));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Image file ready");
    later_enter(&mut app);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetRoomAvatar { room_id, source: Source::Path(path), .. }]
            if room_id == ROOM && path == &pic_file
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::RoomAvatar,
        result: Ok(()),
    }));

    // Mid-edit permission withdrawal closes Picture subview.
    later_enter(&mut app);
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::Picture { .. })
    ));
    let mut no_pic = base_details();
    no_pic.settings_power.can_avatar = false;
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(no_pic)),
    }));
    assert!(info(&app).on_top.page().is_none());
    assert!(info(&app).error.is_some());

    // Remove existing picture.
    let mut has_pic = base_details();
    has_pic.avatar_url = Some("mxc://example.org/pic".into());
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(has_pic)),
    }));
    app.after_a_pause();
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::Picture));
    }
    later_enter(&mut app);
    let text = screen(&mut app, &mut terminal);
    let rem_btn = find(&text, "[Remove picture]");
    app.on_event(click(rem_btn.0 + 1, rem_btn.1));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::RemoveRoomAvatar { room_id }] if room_id == ROOM
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::RemoveRoomAvatar,
        result: Ok(()),
    }));
    let _ = std::fs::remove_dir_all(&pic_dir);

    // 5. Addresses subview: create local, publish alt, make main, unpublish, delete confirm.
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(base_details())),
    }));
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::Addresses));
    }
    later_enter(&mut app);
    type_text(&mut app, "extra");
    later_enter(&mut app);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::CreateLocalAlias { room_id, alias }]
            if room_id == ROOM && alias == "#extra:example.org"
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::CreateLocalAlias,
        result: Ok(()),
    }));
    // Stays open on Addresses and clears input.
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::Addresses { .. })
    ));

    // Publish input as alt.
    type_text(&mut app, "fresh-alt");
    let text = screen(&mut app, &mut terminal);
    let pub_btn = find(&text, "[Publish alt]");
    app.on_event(click(pub_btn.0 + 1, pub_btn.1));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetAddresses {
            room_id,
            canonical: Some(main),
            alt_aliases
        }] if room_id == ROOM
            && main == "#main:example.org"
            && *alt_aliases == ["#alt:example.org", "#fresh-alt:example.org"]
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::Addresses,
        result: Ok(()),
    }));

    // Select row 2 (`#local:example.org`) and promote via Make main; then Unpublish row 1.
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    let text = screen(&mut app, &mut terminal);
    let mk = find(&text, "[Make main]");
    app.on_event(click(mk.0 + 1, mk.1));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetAddresses {
            room_id,
            canonical: Some(main),
            alt_aliases
        }] if room_id == ROOM
            && main == "#local:example.org"
            && *alt_aliases == ["#alt:example.org", "#main:example.org"]
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::Addresses,
        result: Ok(()),
    }));

    // Two-step delete confirmation for local alias, Esc cancels only confirm first.
    let text = screen(&mut app, &mut terminal);
    let del = find(&text, "[Delete local]");
    app.on_event(click(del.0 + 1, del.1));
    assert!(sent(&mut commands).is_empty());
    let text = screen(&mut app, &mut terminal);
    find(&text, "Delete local #local:example.org?");
    app.on_event(key(KeyCode::Esc));
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::Addresses { .. })
    ));
    assert_eq!(app.window_asks(), None);
    let text = screen(&mut app, &mut terminal);
    let del = find(&text, "[Delete local]");
    app.on_event(click(del.0 + 1, del.1));
    let text = screen(&mut app, &mut terminal);
    let del2 = find(&text, "[Delete local]");
    app.clicks_apart();
    app.on_event(click(del2.0 + 1, del2.1));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::DeleteLocalAlias { room_id, alias }]
            if room_id == ROOM && alias == "#local:example.org"
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::DeleteLocalAlias,
        result: Ok(()),
    }));
    app.on_event(key(KeyCode::Esc));
    assert!(info(&app).on_top.page().is_none());

    // 6. Direct chat toggle via Space.
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::Direct));
    }
    app.on_event(key(KeyCode::Char(' ')));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetDirect {
            room_id,
            direct: true
        }] if room_id == ROOM
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::Direct(true),
        result: Ok(()),
    }));

    // 7. Permissions subview: level cap guard for moderator (50) and save for admin (100).
    let mut mod_details = base_details();
    mod_details.own_power_level = 50;
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(mod_details)),
    }));
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::Permissions));
    }
    later_enter(&mut app);
    // Move to Invite -> Moderator (50), then Ban (row 3) -> Right tries 100 -> live error & blocked save.
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Right));
    let text = screen(&mut app, &mut terminal);
    find(&text, "above your own level (50)");
    later_enter(&mut app);
    assert!(sent(&mut commands).is_empty());
    app.on_event(key(KeyCode::Esc));

    // Admin (100) changes Invite to Moderator (50), snapshots, and saves.
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(base_details())),
    }));
    later_enter(&mut app);
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Right));
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("room_settings_permissions", text);
    // Another admin changes one meanwhile: it was not changed in this window.
    let mut meanwhile = base_details();
    meanwhile.permissions.ban = 75;
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(meanwhile)),
    }));
    let opened = base_details().permissions;
    let edit = PermissionsEdit {
        shown: opened,
        next: RoomPermissions {
            invite: 50,
            ..opened
        },
    };
    later_enter(&mut app);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetPermissions {
            room_id,
            edit: sent
        }] if room_id == ROOM && *sent == edit
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::Permissions,
        result: Ok(()),
    }));
    assert!(info(&app).on_top.page().is_none());

    // Read-only permissions view when can_permissions is false.
    let mut plain_member = base_details();
    plain_member.settings_power = RoomSettingsPower::default();
    plain_member.own_power_level = 0;
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(plain_member)),
    }));
    later_enter(&mut app);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Read-only: you do not have permission");
    later_enter(&mut app);
    assert!(info(&app).on_top.page().is_none());
    assert!(sent(&mut commands).is_empty());
}

#[test]
fn wheel_in_browse_respects_busy() {
    use crate::matrix::PublicRoom;

    let (mut app, _terminal, mut commands) = connected();
    let _ = all_commands(&mut commands);
    app.open_new_with(Stage::Browse, |_| {});
    let g = match all_commands(&mut commands).as_slice() {
        [MatrixCmd::SearchDirectory { generation, .. }] => *generation,
        other => panic!("expected SearchDirectory, got {other:?}"),
    };
    let rooms: Vec<PublicRoom> = (0..6)
        .map(|i| PublicRoom {
            room_id: format!("!r{i}:example.org"),
            name: Some(format!("Room {i}")),
            alias: None,
            topic: None,
            avatar: None,
            joined_members: 1,
            world_readable: false,
            knock: false,
            joined: false,
        })
        .collect();
    app.on_matrix(MatrixEvent::DirectoryResults(DirectoryPage {
        generation: g,
        append: false,
        rooms,
        has_more: true,
    }));
    if let Some(Modal::New(popup)) = &mut app.modal {
        popup.dir_place.page = 3;
        popup.busy = Some("Joining…");
    }
    app.on_event(InputEvent::Scroll {
        column: 40,
        row: 12,
        lines: 6,
    });
    if let Some(Modal::New(popup)) = &app.modal {
        assert_eq!(
            popup.dir_place.scroll, 0,
            "busy browse popup must not scroll"
        );
        assert!(!popup.dir_loading_more);
    }
    assert!(
        all_commands(&mut commands).is_empty(),
        "busy browse popup must not request DirectoryNextPage"
    );

    // Once no longer busy, wheel scrolling near the end scrolls and loads the next page.
    if let Some(Modal::New(popup)) = &mut app.modal {
        popup.busy = None;
    }
    app.on_event(InputEvent::Scroll {
        column: 40,
        row: 12,
        lines: 6,
    });
    assert!(matches!(
        all_commands(&mut commands).as_slice(),
        [MatrixCmd::DirectoryNextPage { generation }] if *generation == g
    ));
}
