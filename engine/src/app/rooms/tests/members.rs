//! The people in Room info: the filter that finds them, removing one, starting a chat with one, and
//! those who ask to join.

use super::*;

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
