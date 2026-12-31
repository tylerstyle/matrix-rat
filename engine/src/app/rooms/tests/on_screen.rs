//! How the windows are drawn: compared with stored screens, scrolled in a low window, kept inside
//! of a narrow one, and with a room's ID that would do harm to a terminal.

use super::*;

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
