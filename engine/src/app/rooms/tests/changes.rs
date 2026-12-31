//! What is changed in Room info: favourite, low priority, notifications, name and topic; what
//! happens to it when the right to do so is lost meanwhile; and that the demo, which has no
//! account, says so and changes nothing.

use super::*;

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
