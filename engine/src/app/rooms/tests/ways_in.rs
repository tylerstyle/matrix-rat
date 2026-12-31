//! The ways to the windows about rooms: the mouse, the command palette, the title of the chat; and
//! which room each of them is about when another one is open than the one under the cursor.

use super::*;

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
