use std::path::PathBuf;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::action::{Action, Pane};
use crate::app::question::About;
use crate::app::{App, NOT_CONNECTED};
use crate::complete::MentionKind;
use crate::config::Config;
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::matrix::{
    Change, ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, MemberRole, Membership,
    NotifyLevel, RoomCategory, RoomDetails, RoomMember, RoomSummary, UserMatch, UserProfile,
    UserSharedRoom, UserVerifyStatus, VerifyCmd, VerifyStage, VerifyUpdate,
};
use crate::modal::Modal;
use crate::model::{ItemRef, Message, MsgKind};
use crate::people::{UserAction, UserInfoPopup, UserInfoRow, UserPending};
use crate::time::given::GivenClock;
use crate::ui;
use crate::verify::GUARD;

mod without_profile;

pub(super) const ROOM: &str = "!rats:example.org";
pub(super) const OTHER: &str = "!other:example.org";
const DM: &str = "!dm:example.org";
const BOB: &str = "@bob:example.org";
const CAROL: &str = "@carol:example.org";

pub(super) fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn click(column: u16, row: u16) -> InputEvent {
    InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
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

/// What has come is on the screen, for longer than a click is held to what was there before.
fn seen_for_a_while(app: &mut App, terminal: &mut Terminal<TestBackend>, clock: &GivenClock) {
    screen(app, terminal);
    clock.pass(GUARD);
}

pub(super) fn click_on(app: &mut App, terminal: &mut Terminal<TestBackend>, needle: &str) {
    let text = screen(app, terminal);
    let (col, row) = find(&text, needle);
    app.clicks_apart();
    app.on_event(click(col + 1, row));
}

pub(super) fn drain_cmds(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<MatrixCmd> {
    let mut out = Vec::new();
    while let Ok(cmd) = commands.try_recv() {
        out.push(cmd);
    }
    out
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

pub(super) fn connected() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
    let (handle, commands) = MatrixHandle::for_test();
    let config = Config::default();
    let mut app = App::new(&config, PathBuf::new(), Some(handle));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        summary(OTHER, "Design", RoomCategory::Room),
        summary(DM, "Bob", RoomCategory::Person),
    ]));
    app.on_matrix(MatrixEvent::Timeline {
        room_id: ROOM.into(),
        generation: app.generation,
        messages: vec![
            Message {
                id: "e1".into(),
                item: Some(ItemRef::Event("$ev1:example.org".into())),
                sender: "Bob".into(),
                sender_id: Some(BOB.into()),
                body: "hello https://matrix.to/#/@bob:example.org".into(),
                day: "Today".into(),
                time: "12:00".into(),
                kind: MsgKind::Text,
                own: false,
                ..Message::default()
            },
            Message {
                id: "e2".into(),
                item: Some(ItemRef::Event("$ev2:example.org".into())),
                sender: "alice".into(),
                sender_id: Some("@alice:example.org".into()),
                body: "hi back".into(),
                day: "Today".into(),
                time: "12:01".into(),
                kind: MsgKind::Text,
                own: true,
                ..Message::default()
            },
        ],
        reached_start: false,
        detached: None,
    });
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
    (app, terminal, commands)
}

pub(super) fn sample_details() -> RoomDetails {
    RoomDetails {
        name: "Rats".into(),
        topic: "Topic".into(),
        alias: Some("#rats:example.org".into()),
        encrypted: Some(true),
        direct: false,
        joined: 3,
        invited: 0,
        favourite: false,
        low_priority: false,
        notify: Some(NotifyLevel::All),
        can_rename: false,
        can_set_topic: false,
        can_invite: true,
        own_display_name: None,
        members: vec![
            RoomMember {
                user_id: "@alice:example.org".into(),
                name: "alice".into(),
                role: MemberRole::Admin,
                power_level: 100,
                invited: false,
                own: true,
                removable: false,
                role_editable: true,
                ..RoomMember::default()
            },
            RoomMember {
                user_id: BOB.into(),
                name: "Bob".into(),
                role: MemberRole::User,
                power_level: 0,
                invited: false,
                own: false,
                removable: true,
                bannable: true,
                role_editable: true,
                ..RoomMember::default()
            },
            RoomMember {
                user_id: CAROL.into(),
                name: "Carol".into(),
                role: MemberRole::Moderator,
                power_level: 50,
                invited: false,
                own: false,
                removable: true,
                bannable: true,
                role_editable: true,
                ..RoomMember::default()
            },
        ],
        members_error: None,
        members_loading: false,
        members_partial: false,
        ..RoomDetails::default()
    }
}

fn known(member: Option<RoomMember>) -> Membership {
    member.map_or(Membership::Gone, Membership::Member)
}

fn user_info(app: &App) -> &UserInfoPopup {
    match &app.modal {
        Some(Modal::UserInfo(popup)) => popup,
        other => panic!("expected Modal::UserInfo, got {other:?}"),
    }
}

#[test]
fn user_info_opens_from_timeline_room_info_menu_palette_search_and_link() {
    let (mut app, mut terminal, mut commands) = connected();
    drain_cmds(&mut commands);

    // 1. Clicking sender header in timeline opens User Info and requests profile.
    click_on(&mut app, &mut terminal, "Bob  12:00");
    assert_eq!(user_info(&app).user_id, BOB);
    assert!(drain_cmds(&mut commands).iter().any(|c| matches!(
        c,
        MatrixCmd::FetchUserProfile { user_id, room_id, .. }
            if user_id == BOB && room_id.as_deref() == Some(ROOM)
    )));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());

    // 2. Message context menu -> "User info".
    app.perform(Action::SelectOlder);
    app.perform(Action::SelectOlder);
    app.perform(Action::ContextMenu);
    click_on(&mut app, &mut terminal, "User info");
    assert_eq!(user_info(&app).user_id, BOB);
    app.on_event(key(KeyCode::Esc));
    drain_cmds(&mut commands);

    // 3. Command palette -> Action::UserInfo opens popup for selected message sender.
    app.perform(Action::OpenPalette);
    type_text(&mut app, "User info");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(user_info(&app).user_id, BOB);
    app.on_event(key(KeyCode::Esc));
    drain_cmds(&mut commands);

    // 4. Room Info -> Enter on member opens User Info cleanly.
    app.on_event(key(KeyCode::F(4)));
    drain_cmds(&mut commands);
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(sample_details())),
    }));
    type_text(&mut app, "carol");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(user_info(&app).user_id, CAROL);
    assert_eq!(user_info(&app).display_name(), "Carol");
    app.on_event(key(KeyCode::Esc));
    drain_cmds(&mut commands);

    // 5. User-search Stage::Invite " info " pill opens User Info.
    app.on_event(key(KeyCode::F(4)));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(sample_details())),
    }));
    click_on(&mut app, &mut terminal, "Invite someone");
    type_text(&mut app, "bob");
    app.on_matrix(MatrixEvent::UserSearchResults {
        generation: app.user_search_gen,
        results: vec![UserMatch {
            user_id: BOB.into(),
            display_name: Some("Bob".into()),
            avatar: None,
        }],
        more: false,
    });
    app.on_event(key(KeyCode::Down));
    click_on(&mut app, &mut terminal, " info ");
    assert_eq!(user_info(&app).user_id, BOB);
    app.on_event(key(KeyCode::Esc));

    // 6. matrix.to user link opens User Info even with no room context.
    assert!(app.try_open_matrix_link("https://matrix.to/#/@stranger:example.org"));
    assert_eq!(user_info(&app).user_id, "@stranger:example.org");
}

#[test]
fn user_info_actions_dm_mention_verify_ignore_copy_and_shared_rooms() {
    let clock = GivenClock::start();
    let (mut app, mut terminal, mut commands) = connected();
    app.open_user_info(BOB.into(), Some(ROOM.into()), Some("Bob".into()));
    let req = match drain_cmds(&mut commands).pop() {
        Some(MatrixCmd::FetchUserProfile { request, .. }) => request,
        other => panic!("expected FetchUserProfile, got {other:?}"),
    };

    // Stale response with wrong request id is dropped.
    app.on_matrix(MatrixEvent::UserProfile {
        request: req.wrapping_add(99),
        result: Ok(Box::new(UserProfile {
            user_id: BOB.into(),
            display_name: Some("Wrong Stale Name".into()),
            ..UserProfile::default()
        })),
    });
    assert!(user_info(&app).profile.is_none());

    // Matching response populates display name, shared rooms, and verify state.
    app.on_matrix(MatrixEvent::UserProfile {
        request: req,
        result: Ok(Box::new(UserProfile {
            user_id: BOB.into(),
            display_name: Some("Bob Ross".into()),
            verify: UserVerifyStatus::Unverified,
            shared_rooms: vec![
                UserSharedRoom {
                    room_id: OTHER.into(),
                    name: "Design".into(),
                    direct: false,
                    invited: false,
                },
                UserSharedRoom {
                    room_id: DM.into(),
                    name: "Bob".into(),
                    direct: true,
                    invited: false,
                },
            ],
            room_member: known(sample_details().members.into_iter().nth(1)),
            room_name: Some("Rats".into()),
            own_power_level: 100,
            admin_count: 2,
            ..UserProfile::default()
        })),
    });
    assert_eq!(user_info(&app).display_name(), "Bob Ross");

    // Pressing `c` or clicking `[copy]` copies user ID cleanly.
    app.on_event(key(KeyCode::Char('c')));
    assert_eq!(
        app.pending_copy.take().as_deref().map(String::as_str),
        Some(BOB)
    );
    click_on(&mut app, &mut terminal, "[copy]");
    assert_eq!(
        app.pending_copy.take().as_deref().map(String::as_str),
        Some(BOB)
    );

    // Direct chat tries existing room first, then asks before creating on NoDirectChat.
    click_on(&mut app, &mut terminal, "Direct chat");
    assert!(matches!(
        drain_cmds(&mut commands).as_slice(),
        [MatrixCmd::Manage(ManageCmd::DirectChat { user_id, create: false, .. })]
            if user_id == BOB
    ));
    let open_req = match user_info(&app).pending {
        Some(UserPending::Chat(req)) => req,
        ref other => panic!("expected UserPending::Chat, got {other:?}"),
    };
    app.on_matrix(MatrixEvent::Manage(ManageEvent::NoDirectChat {
        request: open_req,
        user_id: BOB.into(),
    }));
    find(&screen(&mut app, &mut terminal), "Enter again to start one");
    clock.pass(GUARD);
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        drain_cmds(&mut commands).as_slice(),
        [MatrixCmd::Manage(ManageCmd::DirectChat { user_id, create: true, .. })]
            if user_id == BOB
    ));
    // The "New chat" window makes it, and takes the first message meanwhile.
    let create_req = match &app.modal {
        Some(Modal::New(popup)) if popup.takes_message() => popup.request.unwrap(),
        other => panic!("expected the window that starts a chat, got {other:?}"),
    };
    for c in "hello".chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
    find(&screen(&mut app, &mut terminal), "hello");
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
        request: create_req,
        result: Ok(DM.into()),
    }));
    assert!(app.modal.is_none());
    assert_eq!(app.room().unwrap().id, DM);
    assert_eq!(app.composer.text(), "hello");
    app.composer.take();

    // Mention inserts MentionMark::user into composer and moves focus to composer.
    app.open_user_info(BOB.into(), Some(DM.into()), Some("Bob Ross".into()));
    let req2 = match drain_cmds(&mut commands).pop() {
        Some(MatrixCmd::FetchUserProfile { request, .. }) => request,
        other => panic!("expected FetchUserProfile, got {other:?}"),
    };
    app.on_matrix(MatrixEvent::UserProfile {
        request: req2,
        result: Ok(Box::new(UserProfile {
            user_id: BOB.into(),
            display_name: Some("Bob Ross".into()),
            verify: UserVerifyStatus::NoKeys,
            shared_rooms: vec![UserSharedRoom {
                room_id: OTHER.into(),
                name: "Design".into(),
                direct: false,
                invited: false,
            }],
            ..UserProfile::default()
        })),
    });
    // Verify with NoKeys refuses cleanly without sending VerifyCmd.
    click_on(&mut app, &mut terminal, "Verify user");
    assert!(drain_cmds(&mut commands).is_empty());
    assert!(
        user_info(&app)
            .error
            .as_deref()
            .is_some_and(|e| e.contains("no encryption keys"))
    );

    // Ignore toggle asks first, then sends IgnoreUser and live-updates popup state.
    click_on(&mut app, &mut terminal, "Ignore user");
    find(&screen(&mut app, &mut terminal), "Enter again to ignore");
    assert!(drain_cmds(&mut commands).is_empty());
    click_on(&mut app, &mut terminal, "Ignore user");
    let sent = drain_cmds(&mut commands);
    let [MatrixCmd::IgnoreUser { request, user_id }] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    assert_eq!(user_id, BOB);
    app.on_matrix(MatrixEvent::IgnoreResult {
        request: *request,
        user_id: BOB.into(),
        ignored: true,
        result: Ok(()),
    });
    assert!(user_info(&app).busy.is_none());
    find(&screen(&mut app, &mut terminal), "Stop ignoring");

    // Shared room jump clears space filter when needed and switches to room.
    app.space = Some("!space:example.org".into());
    app.space_rooms.clear();
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, "│   Design");
    app.on_event(click(col + 4, row));
    assert!(app.modal.is_none());
    assert!(app.space.is_none());
    assert_eq!(app.room().unwrap().id, OTHER);

    // Verify when Unverified sends VerifyCmd::RequestUser and allows verify modal handover.
    app.open_user_info(CAROL.into(), Some(OTHER.into()), Some("Carol".into()));
    let req3 = match drain_cmds(&mut commands).pop() {
        Some(MatrixCmd::FetchUserProfile { request, .. }) => request,
        other => panic!("expected FetchUserProfile, got {other:?}"),
    };
    app.on_matrix(MatrixEvent::UserProfile {
        request: req3,
        result: Ok(Box::new(UserProfile {
            user_id: CAROL.into(),
            display_name: Some("Carol".into()),
            verify: UserVerifyStatus::Unverified,
            ..UserProfile::default()
        })),
    });
    seen_for_a_while(&mut app, &mut terminal, &clock);
    click_on(&mut app, &mut terminal, "Verify user");
    assert!(matches!(
        drain_cmds(&mut commands).as_slice(),
        [MatrixCmd::Verification(VerifyCmd::RequestUser { user_id })] if user_id == CAROL
    ));
    app.on_matrix(MatrixEvent::Verification(VerifyUpdate {
        flow: 1,
        peer: CAROL.into(),
        own: false,
        one_device: false,
        this_device: false,
        peer_verified: false,
        stage: VerifyStage::Waiting,
    }));
    assert!(matches!(app.modal, Some(Modal::Verify(_))));
    app.after_a_pause();
    app.on_event(key(KeyCode::Esc));

    // Opening a Verified user hides "Verify user" and preserves non-Verify selection.
    app.open_user_info(BOB.into(), Some(ROOM.into()), Some("Bob".into()));
    // Navigate down to Ignore user while loading (Direct chat=0, Mention=1, Verify=2, Ignore=3).
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    let ver_req = match drain_cmds(&mut commands).pop() {
        Some(MatrixCmd::FetchUserProfile { request, .. }) => request,
        other => panic!("expected FetchUserProfile, got {other:?}"),
    };
    app.on_matrix(MatrixEvent::UserProfile {
        request: ver_req,
        result: Ok(Box::new(UserProfile {
            user_id: BOB.into(),
            display_name: Some("Bob".into()),
            verify: UserVerifyStatus::Verified,
            ..UserProfile::default()
        })),
    });
    assert!(!screen(&mut app, &mut terminal).contains("Verify user"));
    assert_eq!(
        user_info(&app).current(&app.user_info_ctx(BOB)),
        Some(UserInfoRow::Action(UserAction::IgnoreToggle))
    );
    app.on_event(key(KeyCode::Esc));

    // Mention inserts display name mark into composer and focuses composer.
    app.open_user_info(BOB.into(), Some(OTHER.into()), Some("Bob Ross".into()));
    seen_for_a_while(&mut app, &mut terminal, &clock);
    click_on(&mut app, &mut terminal, "Mention in composer");
    assert!(app.modal.is_none());
    assert_eq!(app.focus, Pane::Composer);
    assert!(app.text_focus().unwrap().auto_focus());
    assert_eq!(app.composer.text(), "Bob Ross ");
    assert!(
        app.complete
            .marks
            .iter()
            .any(|m| { matches!(&m.kind, MentionKind::User { user_id, .. } if user_id == BOB) })
    );
}

#[test]
fn user_info_moderation_role_kick_ban_unban_and_snapshots() {
    let clock = GivenClock::start();
    let (mut app, mut terminal, mut commands) = connected();
    app.open_user_info(BOB.into(), Some(ROOM.into()), Some("Bob".into()));
    let req = match drain_cmds(&mut commands).pop() {
        Some(MatrixCmd::FetchUserProfile { request, .. }) => request,
        other => panic!("expected FetchUserProfile, got {other:?}"),
    };
    app.on_matrix(MatrixEvent::UserProfile {
        request: req,
        result: Ok(Box::new(UserProfile {
            user_id: BOB.into(),
            display_name: Some("Bob".into()),
            verify: UserVerifyStatus::Verified,
            shared_rooms: vec![UserSharedRoom {
                room_id: OTHER.into(),
                name: "Design".into(),
                direct: false,
                invited: false,
            }],
            room_member: known(sample_details().members.into_iter().nth(1)),
            room_name: Some("Rats".into()),
            own_power_level: 100,
            admin_count: 1,
            ..UserProfile::default()
        })),
    });

    insta::assert_snapshot!("user_info_modal", screen(&mut app, &mut terminal));

    // Change role -> RoleChooser -> choose Moderator -> SetRole command.
    click_on(&mut app, &mut terminal, "Change role");
    assert!(user_info(&app).on_top.roles().is_some());
    click_on(&mut app, &mut terminal, "Moderator");
    assert!(matches!(
        drain_cmds(&mut commands).as_slice(),
        [MatrixCmd::Manage(ManageCmd::SetRole { room_id, user_id, level: 50, .. })]
            if room_id == ROOM && user_id == BOB
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::StepDone {
        request: app.manage.requests_for_test(),
        room_id: ROOM.into(),
        change: Change::SetRole,
        result: Ok(()),
    }));
    assert_eq!(user_info(&app).notice.as_deref(), Some("Role updated"));

    // Self-demotion with admin_count == 1 asks for last-admin confirmation.
    app.open_user_info(
        "@alice:example.org".into(),
        Some(ROOM.into()),
        Some("alice".into()),
    );
    let self_req = match drain_cmds(&mut commands).pop() {
        Some(MatrixCmd::FetchUserProfile { request, .. }) => request,
        other => panic!("expected FetchUserProfile, got {other:?}"),
    };
    app.on_matrix(MatrixEvent::UserProfile {
        request: self_req,
        result: Ok(Box::new(UserProfile {
            user_id: "@alice:example.org".into(),
            display_name: Some("alice".into()),
            verify: UserVerifyStatus::Verified,
            room_member: known(sample_details().members.into_iter().next()),
            room_name: Some("Rats".into()),
            own_power_level: 100,
            admin_count: 1,
            own: true,
            ..UserProfile::default()
        })),
    });
    seen_for_a_while(&mut app, &mut terminal, &clock);
    click_on(&mut app, &mut terminal, "Change role");
    click_on(&mut app, &mut terminal, "Moderator");
    assert!(drain_cmds(&mut commands).is_empty());
    assert!(matches!(
        app.window_asks(),
        Some(About::LastAdmin { level: 50, .. })
    ));
    click_on(&mut app, &mut terminal, "Moderator");
    assert!(matches!(
        drain_cmds(&mut commands).as_slice(),
        [MatrixCmd::Manage(ManageCmd::SetRole { user_id, level: 50, .. })]
            if user_id == "@alice:example.org"
    ));

    // Kick + inline Ban on target.
    app.open_user_info(BOB.into(), Some(ROOM.into()), Some("Bob".into()));
    let req2 = match drain_cmds(&mut commands).pop() {
        Some(MatrixCmd::FetchUserProfile { request, .. }) => request,
        other => panic!("expected FetchUserProfile, got {other:?}"),
    };
    app.on_matrix(MatrixEvent::UserProfile {
        request: req2,
        result: Ok(Box::new(UserProfile {
            user_id: BOB.into(),
            display_name: Some("Bob".into()),
            room_member: known(sample_details().members.into_iter().nth(1)),
            room_name: Some("Rats".into()),
            own_power_level: 100,
            admin_count: 2,
            ..UserProfile::default()
        })),
    });
    seen_for_a_while(&mut app, &mut terminal, &clock);
    click_on(&mut app, &mut terminal, "Remove from room");
    find(&screen(&mut app, &mut terminal), "Enter again to remove");
    click_on(&mut app, &mut terminal, "Remove from room");
    assert!(matches!(
        drain_cmds(&mut commands).as_slice(),
        [MatrixCmd::Manage(ManageCmd::Kick { user_id, .. })] if user_id == BOB
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::StepDone {
        request: app.manage.requests_for_test(),
        room_id: ROOM.into(),
        change: Change::Kick,
        result: Ok(()),
    }));
    drain_cmds(&mut commands);

    seen_for_a_while(&mut app, &mut terminal, &clock);
    click_on(&mut app, &mut terminal, "Ban from room");
    assert!(user_info(&app).on_top.reason().is_some());
    app.on_paste("Spammer\nsecond line");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        drain_cmds(&mut commands).as_slice(),
        [MatrixCmd::Manage(ManageCmd::Ban { user_id, reason: Some(reason), .. })]
            if user_id == BOB && reason == "Spammer"
    ));
}

/// While the connection is down nothing can be sent, and nothing may look as if it had
/// been: the window says why, as the room info does, and is not busy with it for good.
#[test]
fn user_info_says_when_it_is_not_connected_and_waits_for_nothing() {
    let member = |banned: bool| RoomMember {
        banned,
        unbannable: banned,
        removable: !banned,
        bannable: !banned,
        ..sample_details().members.remove(1)
    };
    let person = |banned: bool| {
        let (mut app, _terminal, mut commands) = connected();
        app.open_user_info(BOB.into(), Some(ROOM.into()), Some("Bob".into()));
        let request = match drain_cmds(&mut commands).pop() {
            Some(MatrixCmd::FetchUserProfile { request, .. }) => request,
            other => panic!("expected FetchUserProfile, got {other:?}"),
        };
        app.on_matrix(MatrixEvent::UserProfile {
            request,
            result: Ok(Box::new(UserProfile {
                user_id: BOB.into(),
                display_name: Some("Bob".into()),
                room_member: Membership::Member(member(banned)),
                room_name: Some("Rats".into()),
                own_power_level: 100,
                admin_count: 2,
                ..UserProfile::default()
            })),
        });
        (app, commands)
    };
    // Each action, and whether it asks before it is done.
    let actions = [
        ("direct chat", UserAction::DirectChat, false, false),
        ("ignore", UserAction::IgnoreToggle, true, false),
        ("stop ignoring", UserAction::IgnoreToggle, true, false),
        ("remove", UserAction::Kick, true, false),
        ("unban", UserAction::Unban, true, true),
    ];
    let mut wrong = Vec::new();
    for (what, action, asks, banned) in actions {
        let (mut app, mut commands) = person(banned);
        if what == "stop ignoring" {
            app.on_matrix(MatrixEvent::IgnoredUsers(vec![BOB.into()]));
        }
        app.on_matrix(MatrixEvent::SessionRestarting);
        assert!(!app.worker_live());
        drain_cmds(&mut commands);
        let row = UserInfoRow::Action(action);
        let ctx = app.user_info_ctx(BOB);
        let Some(Modal::UserInfo(popup)) = &mut app.modal else {
            panic!("user info is not open");
        };
        let at = popup.rows(&ctx).iter().position(|it| *it == row);
        popup.select(at.expect("it has that row"), &ctx);
        let act = |app: &mut App| {
            app.activate_user_info_row(row);
            if asks && app.worker_live() {
                assert!(app.window_asks().is_some(), "{what}: it did not ask");
                app.is_seen();
                app.activate_user_info_row(row);
            }
        };
        act(&mut app);
        assert!(drain_cmds(&mut commands).is_empty(), "{what}");
        let popup = user_info(&app);
        if popup.busy.is_some()
            || popup.pending.is_some()
            || popup.error.as_deref() != Some(NOT_CONNECTED)
        {
            wrong.push((what, popup.busy, popup.error.clone()));
            continue;
        }
        // Nobody is asked for nothing.
        assert_eq!(app.window_asks(), None, "{what}");

        // The connection is back: the same press does it.
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        drain_cmds(&mut commands);
        act(&mut app);
        assert_eq!(drain_cmds(&mut commands).len(), 1, "{what}");
        let popup = user_info(&app);
        assert!(popup.busy.is_some() && popup.error.is_none(), "{what}");
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// "Enter again to start one" was answered while the connection was down: the window
/// for the new chat, which could not make it either, does not open.
#[test]
fn a_new_chat_is_not_begun_from_user_info_while_not_connected() {
    let (mut app, _terminal, mut commands) = connected();
    app.open_user_info(BOB.into(), Some(ROOM.into()), Some("Bob".into()));
    app.activate_user_info_row(UserInfoRow::Action(UserAction::DirectChat));
    let request = match user_info(&app).pending {
        Some(UserPending::Chat(request)) => request,
        ref other => panic!("expected UserPending::Chat, got {other:?}"),
    };
    app.on_matrix(MatrixEvent::Manage(ManageEvent::NoDirectChat {
        request,
        user_id: BOB.into(),
    }));
    assert!(app.window_asks().is_some());
    app.on_matrix(MatrixEvent::SessionRestarting);
    drain_cmds(&mut commands);
    app.activate_user_info_row(UserInfoRow::Action(UserAction::DirectChat));
    assert!(drain_cmds(&mut commands).is_empty());
    assert_eq!(user_info(&app).error.as_deref(), Some(NOT_CONNECTED));
}

#[test]
fn user_info_marks_shared_rooms_maybe_more_when_incomplete() {
    let (mut app, mut terminal, mut commands) = connected();
    app.open_user_info(BOB.into(), Some(ROOM.into()), Some("Bob".into()));
    let req = match drain_cmds(&mut commands).pop() {
        Some(MatrixCmd::FetchUserProfile { request, .. }) => request,
        other => panic!("expected FetchUserProfile, got {other:?}"),
    };

    // Case 1: some shared rooms found + candidates left unqueried / timed out.
    app.on_matrix(MatrixEvent::UserProfile {
        request: req,
        result: Ok(Box::new(UserProfile {
            user_id: BOB.into(),
            display_name: Some("Bob".into()),
            shared_rooms: vec![UserSharedRoom {
                room_id: OTHER.into(),
                name: "Design".into(),
                direct: false,
                invited: false,
            }],
            shared_rooms_incomplete: true,
            ..UserProfile::default()
        })),
    });
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("Shared rooms (1, maybe more)"), "{text}");

    // Case 2: zero shared rooms found, yet fallback checks were incomplete.
    app.on_event(key(KeyCode::Esc));
    app.open_user_info(CAROL.into(), Some(ROOM.into()), Some("Carol".into()));
    let req2 = match drain_cmds(&mut commands).pop() {
        Some(MatrixCmd::FetchUserProfile { request, .. }) => request,
        other => panic!("expected FetchUserProfile, got {other:?}"),
    };
    app.on_matrix(MatrixEvent::UserProfile {
        request: req2,
        result: Ok(Box::new(UserProfile {
            user_id: CAROL.into(),
            display_name: Some("Carol".into()),
            shared_rooms: Vec::new(),
            shared_rooms_incomplete: true,
            ..UserProfile::default()
        })),
    });
    let text2 = screen(&mut app, &mut terminal);
    assert!(text2.contains("Shared rooms (0, maybe more)"), "{text2}");
}

/// Nobody can choose it, so it stands below the last row that the keys go to.
#[test]
fn the_last_line_of_user_info_comes_into_sight_in_a_low_window() {
    let mut unseen = Vec::new();
    for (columns, rows) in [(80, 24), (80, 16), (80, 8), (80, 7), (41, 16), (41, 8)] {
        let (mut app, _, mut commands) = connected();
        let mut terminal = Terminal::new(TestBackend::new(columns, rows)).unwrap();
        app.open_user_info(CAROL.into(), Some(ROOM.into()), Some("Carol".into()));
        let Some(MatrixCmd::FetchUserProfile { request, .. }) = drain_cmds(&mut commands).pop()
        else {
            panic!("the profile is not asked for");
        };
        app.on_matrix(MatrixEvent::UserProfile {
            request,
            result: Ok(Box::new(UserProfile {
                user_id: CAROL.into(),
                display_name: Some("Carol".into()),
                shared_rooms_incomplete: true,
                ..UserProfile::default()
            })),
        });
        screen(&mut app, &mut terminal);
        app.on_event(key(KeyCode::End));
        let text = screen(&mut app, &mut terminal);
        let words = crate::app::inventory::words_in_the_window(&app, &terminal);
        // The row that is chosen is there, too.
        if !words.contains("Shared rooms (0, maybe more)") || !words.contains("Ignore") {
            unseen.push(format!("{columns}x{rows}: {text}"));
        }
    }
    assert!(unseen.is_empty(), "{}", unseen.join("\n"));
}
