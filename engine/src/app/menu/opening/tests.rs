//! Which menu opens for what, by right click and by key, what it offers there, and where it hangs
//! on screens of every size.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::app::menu::tests::{
    ROOM, alt_up, choose, connected, demo, find, key, labels, left, open_menu, remote, right,
    right_click, same_line, screen, sent, summary,
};
use crate::input::KeyCode;
use crate::matrix::{MatrixEvent, RoomCategory};
use crate::model::{ReadBy, Reader, SendState};

#[test]
fn a_right_click_selects_the_message_and_offers_what_applies() {
    let (mut app, mut terminal) = demo();
    let own = find(&screen(&mut app, &mut terminal), "Good to know, thanks.");
    // Someone else's message: nothing to edit or delete.
    let text = right_click(&mut app, &mut terminal, "Shipping a TUI client");
    assert_eq!(app.focus, Pane::Timeline);
    assert_eq!(app.timeline.selected, Some(6));
    assert_eq!(
        labels(&app),
        [
            "Reply",
            "Reply in thread",
            "React…",
            "Copy text",
            "Forward…",
            "Save for later",
            "Remind me…",
            "Message details"
        ]
    );
    // Drawn next to the pointer, with the keys of the keymap, nothing dimmed.
    let (column, row) = find(&text, "Shipping a TUI client");
    let (rect, _) = open_menu(&app).place(app.screen).unwrap();
    assert_eq!((rect.x, rect.bottom()), (column + 1, row));
    for binding in crate::keymap::DEFAULT {
        let label = match binding.action {
            Action::Reply => "│ Reply ",
            Action::OpenThread => "│ Reply in thread ",
            Action::React => "│ React… ",
            Action::Copy => "│ Copy text ",
            _ => continue,
        };
        if binding.context == crate::keymap::Context::Timeline {
            let hint = format!(" {} │", binding.label);
            assert!(same_line(&text, label, &hint), "{label}{hint}\n{text}");
        }
    }
    insta::assert_snapshot!("menu_message", text);

    // Our own message, by right click while the first menu is open: the menu
    // moves there.
    app.on_event(right(own.0 + 30, own.1));
    let text = screen(&mut app, &mut terminal);
    assert_eq!(app.timeline.selected, Some(5));
    assert_eq!(
        labels(&app),
        [
            "Reply",
            "Reply in thread",
            "React…",
            "Edit",
            "Copy text",
            "Forward…",
            "Save for later",
            "Remind me…",
            "Message details",
            "Delete",
            "Delete with a reason…"
        ]
    );
    assert!(same_line(&text, "│ Delete ", " Del │"), "{text}");
}

#[test]
fn the_key_opens_the_same_menu_for_the_selected_message() {
    let (mut app, mut terminal) = demo();
    app.on_event(alt_up());
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.timeline.selected, Some(5));
    screen(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Char('m')));
    let by_key = labels(&app);
    let text = screen(&mut app, &mut terminal);
    // Next to the message, covering none of it.
    let (_, row) = find(&text, "Good to know, thanks.");
    let (rect, _) = open_menu(&app).place(app.screen).unwrap();
    assert!(rect.bottom() <= row || rect.y > row, "{text}");
    insta::assert_snapshot!("menu_by_key", text);
    // Esc closes it and leaves everything as it was.
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert_eq!(app.timeline.selected, Some(5));
    assert_eq!(app.focus, Pane::Timeline);

    right_click(&mut app, &mut terminal, "Good to know, thanks.");
    assert_eq!(labels(&app), by_key);
    // The menu key closes it again, and opens it from the keymap's other entry.
    app.on_event(key(KeyCode::Menu));
    assert!(app.modal.is_none());
    app.on_event(key(KeyCode::Menu));
    assert_eq!(labels(&app), by_key);
    app.on_event(key(KeyCode::Esc));

    // In the composer the letter is typed, not taken.
    app.perform(Action::Focus(Pane::Composer));
    app.on_event(key(KeyCode::Char('m')));
    assert!(app.modal.is_none());
    assert_eq!(app.composer.text(), "m");
}

#[test]
fn links_to_messages_and_links_in_messages() {
    let (mut app, mut terminal, _commands) = connected(vec![remote(
        "1",
        "bob",
        "see https://example.org/a and https://example.org/b",
    )]);
    right_click(&mut app, &mut terminal, "see https");
    assert!(labels(&app).contains(&"Open link".to_owned()));
    choose(&mut app, &mut terminal, "Copy link to message");
    let link = app.pending_copy.take().expect("a link").as_str().to_owned();
    assert_eq!(
        link,
        crate::menu::permalink(ROOM, "$1:example.org", Some("@me:example.org")).unwrap()
    );
    assert!(link.starts_with("https://matrix.to/#/"), "{link}");
    assert!(link.ends_with("via=example.org"), "{link}");

    // On the second link itself: that link, not the first.
    let text = right_click(&mut app, &mut terminal, "https://example.org/b");
    assert_eq!(labels(&app), ["Open link", "Copy link"]);
    assert!(text.contains("╭ https://example.org/b "), "{text}");
    assert_eq!(app.timeline.selected, Some(0));
    choose(&mut app, &mut terminal, "Copy link");
    assert_eq!(
        app.pending_copy.take().as_deref().map(String::as_str),
        Some("https://example.org/b")
    );

    // Opening, in the demo (which starts no browser).
    let (mut app, mut terminal) = demo();
    app.rooms[0].messages[6].body = "see https://example.org/a and https://example.org/b".into();
    app.timeline_rev += 1;
    right_click(&mut app, &mut terminal, "https://example.org/b");
    assert_eq!(labels(&app), ["Open link", "Copy link"]);
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(text, _)| text == "Opening https://example.org/b")
    );
}

#[test]
fn unsent_messages_and_readers() {
    let mut failed = remote("2", "me", "did not make it");
    failed.item = Some(ItemRef::Transaction("txn".into()));
    failed.state = SendState::Failed;
    let mut read = remote("1", "me", "seen");
    read.read_by = ReadBy {
        readers: vec![
            Reader {
                name: "bob".into(),
                time: "14:05".into(),
                ..Default::default()
            },
            Reader {
                name: "carol".into(),
                time: String::new(),
                ..Default::default()
            },
        ],
        total: 4,
    };
    let (mut app, mut terminal, mut commands) = connected(vec![read, failed]);
    sent(&mut commands);
    right_click(&mut app, &mut terminal, "did not make it");
    assert_eq!(
        labels(&app),
        [
            "Try sending again",
            "Edit",
            "Copy text",
            "Message details",
            "Discard"
        ]
    );
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands), [format!("Retry({ROOM})")]);
    right_click(&mut app, &mut terminal, "did not make it");
    choose(&mut app, &mut terminal, "Discard");
    // Its text comes back into the composer, and is stored.
    assert_eq!(
        sent(&mut commands)[..2],
        [
            format!("Redact({ROOM})"),
            format!("SaveDraft({ROOM}, 15 bytes)")
        ]
    );
    assert_eq!(app.composer.text(), "did not make it");
    app.composer.take();

    // Who has read it: a list in place of the menu, about the same message.
    right_click(&mut app, &mut terminal, "seen");
    choose(&mut app, &mut terminal, "Read by…");
    assert_eq!(labels(&app), ["bob", "carol", "and 2 more"]);
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("╭ Read by "), "{text}");
    assert!(same_line(&text, "│ bob ", " 14:05 │"), "{text}");
    // (The composer emptied above ends the typing notice.)
    sent(&mut commands);
    // Its lines do nothing but close it.
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert!(sent(&mut commands).is_empty());
}

#[test]
fn who_has_read_is_not_offered_when_read_markers_are_off() {
    let mut read = remote("1", "me", "seen");
    read.read_by = ReadBy {
        readers: vec![Reader {
            name: "bob".into(),
            time: "14:05".into(),
            ..Default::default()
        }],
        total: 1,
    };
    let (mut app, mut terminal, _commands) = connected(vec![read]);
    right_click(&mut app, &mut terminal, "seen");
    assert!(labels(&app).contains(&"Read by…".to_owned()));
    app.on_event(key(KeyCode::Esc));
    app.perform(Action::Setting(crate::modal::Setting::ReadMarkers));
    right_click(&mut app, &mut terminal, "seen");
    assert!(!labels(&app).contains(&"Read by…".to_owned()));
    app.on_event(key(KeyCode::Esc));

    // Both display settings can be reached from the command palette.
    for (typed, was) in [("read markers", false), ("room previews", false)] {
        app.perform(Action::OpenPalette);
        for c in typed.chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        let text = screen(&mut app, &mut terminal);
        assert!(text.to_lowercase().contains(typed), "{text}");
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        let now = if typed == "read markers" {
            app.read_markers
        } else {
            app.room_previews
        };
        assert_eq!(now, !was, "{typed}");
    }
}

#[test]
fn menus_in_threads_on_invitations_and_on_other_parts_of_a_message() {
    // In a thread: no thread entry; the menu goes when the thread is left.
    let (mut app, mut terminal) = demo();
    app.perform(Action::OpenRoom(1));
    screen(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Up));
    app.perform(Action::OpenThread);
    assert!(app.thread_open());
    screen(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Up));
    screen(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Char('m')));
    assert!(labels(&app).iter().all(|label| !label.contains("thread")));
    let Some(Modal::Menu(menu)) = app.modal.clone() else {
        panic!("no menu");
    };
    app.modal = None;
    app.perform(Action::CloseThread);
    assert!(!app.menu_target_alive(&menu.target));

    // A reaction and a thread line belong to their message.
    let (mut app, mut terminal) = demo();
    let text = screen(&mut app, &mut terminal);
    let (column, row) = find(&text, "👍");
    app.on_event(right(column, row));
    assert_eq!(app.timeline.selected, Some(1));
    assert!(labels(&app).contains(&"React…".to_owned()));
    // The reaction itself was not toggled.
    assert_eq!(app.rooms[0].messages[1].reactions[0].count, 2);
    app.on_event(key(KeyCode::Esc));
    // A section heading of the room list has no menu.
    let (column, row) = find(&text, "People");
    app.on_event(right(column, row));
    assert!(app.modal.is_none());

    // An invitation: little to do with it, and declining asks in its room info.
    let (mut app, mut terminal, mut commands) = connected(Vec::new());
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Alpha", RoomCategory::Room),
        summary("!i:example.org", "Party", RoomCategory::Invite),
    ]));
    sent(&mut commands);
    right_click(&mut app, &mut terminal, "Party");
    assert_eq!(labels(&app), ["Open", "Room info", "Decline invitation…"]);
    choose(&mut app, &mut terminal, "Decline invitation…");
    assert!(matches!(&app.modal, Some(Modal::RoomInfo(info)) if info.room_id == "!i:example.org"));
    let seen = sent(&mut commands);
    assert!(
        seen.iter().all(|command| !command.contains("Leave")),
        "{seen:?}"
    );
}

#[test]
fn the_rooms_receipts_do_not_follow_a_message_into_its_thread_and_the_setting_is_saved() {
    let (mut app, mut terminal) = demo();
    app.perform(Action::OpenRoom(1));
    app.rooms[1].messages[0].read_by = ReadBy {
        readers: vec![Reader {
            name: "bob".into(),
            time: String::new(),
            ..Default::default()
        }],
        total: 1,
    };
    app.timeline_rev += 1;
    assert!(screen(&mut app, &mut terminal).contains("✓"));
    app.on_event(key(KeyCode::Up));
    app.perform(Action::OpenThread);
    assert!(app.thread_open());
    assert!(app.messages()[0].read_by.is_empty());
    assert!(!screen(&mut app, &mut terminal).contains("✓"));
    // Back in the room they are there again.
    app.perform(Action::CloseThread);
    assert!(screen(&mut app, &mut terminal).contains("✓"));

    // The settings row writes `read_markers` to the configuration.
    let dir = std::env::temp_dir().join(format!("matrix-rat-markers-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let file = dir.join("config.toml");
    app.set_config_file(&file);
    app.perform(Action::Setting(crate::modal::Setting::ReadMarkers));
    assert!(!crate::config::Config::load(&file).unwrap().read_markers);
    assert!(!screen(&mut app, &mut terminal).contains("✓"));
    app.perform(Action::Setting(crate::modal::Setting::ReadMarkers));
    assert!(crate::config::Config::load(&file).unwrap().read_markers);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_room_list_by_key() {
    let (mut app, mut terminal) = demo();
    app.perform(Action::Focus(Pane::Sidebar));
    app.on_event(key(KeyCode::Down));
    screen(&mut app, &mut terminal);
    let room = app.cursor_room().unwrap();
    app.on_event(key(KeyCode::Menu));
    assert_eq!(
        open_menu(&app).target,
        Target::Room {
            id: app.rooms[room].id.clone(),
            kind: app.rooms[room].kind,
        }
    );
    // Room info, as F4 would show it for the room under the cursor.
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    let Some(Modal::RoomInfo(info)) = &app.modal else {
        panic!("no room info: {:?}", app.modal);
    };
    assert_eq!(info.room_id, app.rooms[room].id);
}

#[test]
fn the_composer_offers_files_emoji_and_clearing() {
    let (mut app, mut terminal) = demo();
    let area = app.composer_view.area;
    app.on_event(right(area.x + 1, area.y));
    assert_eq!(labels(&app), ["Attach file…", "Emoji…", "Line break"]);
    assert_eq!(app.focus, Pane::Composer);
    let text = screen(&mut app, &mut terminal);
    assert!(same_line(&text, "│ Attach file… ", " Alt-A │"), "{text}");
    assert!(same_line(&text, "│ Emoji… ", " Alt-E │"), "{text}");
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(&app.modal, Some(Modal::Emoji(picker)) if picker.react_to.is_none()));
    app.on_event(key(KeyCode::Esc));

    for c in "draft".chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
    screen(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Menu));
    assert_eq!(
        labels(&app),
        ["Attach file…", "Emoji…", "Line break", "Clear draft"]
    );
    choose(&mut app, &mut terminal, "Line break");
    assert_eq!(app.composer.text(), "draft\n");
    app.on_event(key(KeyCode::Menu));
    choose(&mut app, &mut terminal, "Clear draft");
    assert!(app.composer.is_empty());
    assert!(app.modal.is_none());

    app.on_event(key(KeyCode::Menu));
    app.on_event(key(KeyCode::Enter));
    assert!(app.composer.text().starts_with("/upload"));
}

#[test]
fn the_composer_menu_hangs_from_the_composer_when_it_has_no_room_for_text() {
    // Two rows for the chat: the composer's frame, with no row inside it.
    let mut app = App::demo();
    let mut terminal = Terminal::new(TestBackend::new(100, 3)).unwrap();
    screen(&mut app, &mut terminal);
    assert_eq!(app.focus, Pane::Composer);
    assert!(app.composer_view.area.is_empty());
    let pane = app.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
    assert!(pane.x > 0 && !pane.is_empty(), "{pane:?}");

    app.on_event(key(KeyCode::Menu));
    let anchor = open_menu(&app).anchor;
    for row in [anchor.top, anchor.bottom] {
        let at = ratatui::layout::Position::new(anchor.column, row);
        assert!(pane.contains(at), "{anchor:?} is not in {pane:?}");
    }
}

#[test]
fn it_stays_on_screen_at_the_edges_and_in_tiny_windows() {
    for (width, height) in [
        (100, 30),
        (60, 12),
        (40, 8),
        (24, 6),
        (12, 4),
        (8, 3),
        (5, 2),
    ] {
        let mut app = App::demo();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        screen(&mut app, &mut terminal);
        app.on_event(alt_up());
        screen(&mut app, &mut terminal);
        app.on_event(key(KeyCode::Char('m')));
        assert!(app.modal.is_some(), "{width}x{height}");
        for anchor in [
            (0, 0),
            (width - 1, 0),
            (0, height - 1),
            (width - 1, height - 1),
        ] {
            if let Some(Modal::Menu(menu)) = &mut app.modal {
                menu.anchor = Anchor::at(anchor.0, anchor.1);
            }
            // Drawing must not panic, whatever the size; and every entry can
            // be reached.
            for _ in 0..8 {
                screen(&mut app, &mut terminal);
                app.on_event(key(KeyCode::Down));
            }
            if let Some((rect, _)) = open_menu(&app).place(app.screen) {
                assert_eq!(app.screen.intersection(rect), rect, "{width}x{height}");
            }
        }
        // A click in the corner is on the menu or closes it; never a panic.
        app.on_event(left(width - 1, height - 1));
        screen(&mut app, &mut terminal);
    }
    // At the right edge of a normal window the whole menu is visible.
    let (mut app, mut terminal) = demo();
    app.on_event(alt_up());
    screen(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Char('m')));
    if let Some(Modal::Menu(menu)) = &mut app.modal {
        menu.anchor = Anchor::at(99, 29);
    }
    let text = screen(&mut app, &mut terminal);
    for label in labels(&app) {
        assert!(text.contains(&label), "{label}:\n{text}");
    }
    insta::assert_snapshot!("menu_corner", text);
}

#[test]
fn without_mouse_capture_only_the_key_opens_it() {
    // With the setting off the terminal sends no clicks at all; should one
    // arrive anyway (the switch is still on its way), it is not acted on twice
    // and the keyboard path is unaffected.
    let (mut app, mut terminal) = demo();
    app.perform(Action::Setting(crate::modal::Setting::Mouse));
    assert!(!app.mouse);
    let text = screen(&mut app, &mut terminal);
    let (column, row) = find(&text, "Good to know, thanks.");
    app.on_event(right(column, row));
    assert!(app.modal.is_none());
    app.on_event(alt_up());
    screen(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Char('m')));
    assert!(app.modal.is_some());
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.focus, Pane::Composer);
}
