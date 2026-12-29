use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::action::{Action, Pane};
use crate::app::notices::SESSION_SETTLE;
use crate::app::tests::{
    alt, alt_up, click, closed, connected, drain, drawn, find, frame, key, key_mod, marked_read,
    mouse, open_id, redraw, remote, screen_text, summary, timeline, toast_text, type_text,
};
use crate::app::{App, ComposeMode};
use crate::config::Config;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use crate::keymap;
use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory};
use crate::modal::Modal;
use crate::model::{Message, Room, RoomKind, SendState};
use crate::time::Instant;

#[test]
fn a_closed_chat_keeps_its_draft_and_gives_it_back() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    type_text(&mut app, "half");
    assert_eq!(drain(&mut commands), ["Typing(!a, true)"]);
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    // As a room switch does it: the typing notice is taken back, the draft goes
    // to the store and waits with its room. The worker stops the room's timeline.
    assert_eq!(
        drain(&mut commands),
        ["Typing(!a, false)", "SaveDraft(!a, 4 bytes)", "CloseRoom"]
    );
    assert!(app.composer.is_empty());
    assert_eq!(app.rooms[0].draft, "half");
    assert_eq!(app.compose_mode, ComposeMode::Normal);

    // Enter on the room that was left (the cursor is on it): the draft is back,
    // with the cursor at its end.
    app.on_event(key(KeyCode::Enter));
    assert!(!app.chat_closed());
    assert_eq!(open_id(&app), Some("!a"));
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.composer.text(), "half");
    assert_eq!(app.composer.cursor(), 4);
    assert!(app.rooms[0].draft.is_empty());
    let seen = drain(&mut commands);
    assert!(seen.contains(&"OpenRoom(!a)".to_owned()), "{seen:?}");
    // Nothing was written meanwhile: nothing is saved again.
    assert!(!seen.iter().any(|c| c.starts_with("SaveDraft")), "{seen:?}");

    // The same by a click on its row.
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "Alpha");
    app.on_event(click(col, row));
    assert_eq!(open_id(&app), Some("!a"));
    assert_eq!(app.composer.text(), "half");
    assert_eq!(app.focus, Pane::Composer);

    // An edit that was begun is given up before the chat can close, and the
    // draft behind it is what waits.
    app.on_matrix(timeline(&app, vec![remote("1", "me", "mine")]));
    app.on_event(alt_up());
    app.on_event(key(KeyCode::Char('e')));
    assert!(matches!(app.compose_mode, ComposeMode::Edit(_)));
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(!app.chat_closed());
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    assert_eq!(app.rooms[0].draft, "half");
}

/// A reload of the page opened the room with the newest message, and what was being
/// written in the other one looked lost (phone finding F16).
#[test]
fn the_first_list_opens_the_room_that_was_open_before() {
    let list = || {
        MatrixEvent::Rooms(vec![
            summary("!i", "Invited", RoomCategory::Invite, 0),
            summary("!a", "Alpha", RoomCategory::Room, 3),
            summary("!b", "Beta", RoomCategory::Room, 0),
        ])
    };
    let started = |reopen: Option<&str>| {
        let (handle, commands) = MatrixHandle::for_test();
        let config = crate::config::Config::default();
        let mut app = App::new(&config, std::path::PathBuf::new(), Some(handle));
        if let Some(id) = reopen {
            app.set_reopen_room(id.to_owned());
        }
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@me:example.org".into(),
        });
        (app, commands)
    };
    let (mut app, mut commands) = started(Some("!b"));
    // An empty list decides nothing yet.
    app.on_matrix(MatrixEvent::Rooms(Vec::new()));
    app.on_matrix(list());
    assert_eq!(app.open_room_id(), Some("!b"));
    assert_eq!(app.cursor_room(), Some(app.active));
    assert!(app.sidebar.reveal_cursor);
    assert_eq!(app.rooms[1].unread, 3, "the other one is not read");
    assert!(
        drain(&mut commands)
            .iter()
            .any(|c| c.starts_with("OpenRoom"))
    );
    // Once: a later list keeps whatever is open.
    app.open_room(1);
    app.on_matrix(list());
    assert_eq!(app.open_room_id(), Some("!a"));
    // Left since, an invitation, or nothing remembered: the first conversation.
    for reopen in [Some("!gone"), Some("!i"), None] {
        let (mut app, _commands) = started(reopen);
        app.on_matrix(list());
        assert_eq!(app.open_room_id(), Some("!a"), "{reopen:?}");
    }
    // Of an account that is logged out: forgotten.
    let (mut app, _commands) = started(Some("!b"));
    app.on_matrix(MatrixEvent::LoggedOut);
    assert_eq!(app.reopen_room, None);
}

#[test]
fn no_chat_opens_by_itself_when_the_room_list_changes() {
    let (mut app, mut terminal, mut commands) = closed();
    let invited = || summary("!i", "Invited", RoomCategory::Invite, 0);
    // The list in another order, with news in the room that was left: its
    // count grows like any other room's.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!b", "Beta", RoomCategory::Room, 0),
        summary("!a", "Alpha", RoomCategory::Room, 3),
        invited(),
    ]));
    assert!(app.chat_closed());
    assert_eq!(app.rooms[app.active].id, "!a");
    assert_eq!(app.rooms[app.active].unread, 3);
    assert_eq!(app.cursor_room(), Some(app.active));
    assert_eq!(app.focus, Pane::Sidebar);

    // The room that was left is gone (left elsewhere, or removed from it).
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!b", "Beta", RoomCategory::Room, 0),
        invited(),
    ]));
    assert!(app.chat_closed());
    assert!(app.room().is_none());
    assert!(app.active < app.rooms.len());
    assert_eq!(app.cursor_room(), Some(app.active));
    assert!(app.composer.is_empty());
    redraw(&mut app, &mut terminal);
    app.after_draw();
    find(&terminal, "No chat open");

    // Not even the first list after an empty one opens a room.
    app.on_matrix(MatrixEvent::Rooms(Vec::new()));
    assert!(app.chat_closed());
    redraw(&mut app, &mut terminal);
    app.after_draw();
    find(&terminal, "no rooms yet");
    find(&terminal, "No chat open");
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        "!b",
        "Beta",
        RoomCategory::Room,
        0,
    )]));
    assert!(app.chat_closed());
    let seen = drain(&mut commands);
    assert!(
        !seen
            .iter()
            .any(|c| c.starts_with("OpenRoom") || c.starts_with("MarkRead")),
        "{seen:?}"
    );

    // The user opens one: the room under the cursor.
    app.on_event(key(KeyCode::Enter));
    assert_eq!(open_id(&app), Some("!b"));
    assert_eq!(drain(&mut commands), ["FetchMembers(!b)", "OpenRoom(!b)"]);
}

#[test]
fn nothing_is_read_while_no_chat_is_open() {
    let (mut app, mut terminal, mut commands) = connected();
    let many = |n: usize| -> Vec<Message> {
        (0..n)
            .map(|i| remote(&i.to_string(), "ann", &format!("message {i}")))
            .collect()
    };
    app.timeline.reached_start = true;
    drain(&mut commands);
    app.on_matrix(timeline(&app, many(5)));
    frame(&mut app, &mut terminal);
    frame(&mut app, &mut terminal);
    assert_eq!(marked_read(&mut commands), 1);

    // More arrives for the room after it was closed: updates that were on
    // their way, and one that claims to be current.
    let late = timeline(&app, many(6));
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    assert_eq!(drain(&mut commands), ["CloseRoom"]);
    app.on_matrix(late);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation: app.generation,
        messages: many(7),
        reached_start: false,
        detached: None,
    });
    app.on_matrix(MatrixEvent::Paginated {
        generation: app.generation,
        reached_start: false,
    });
    assert_eq!(
        app.rooms[0].messages.len(),
        5,
        "nothing is put into the room"
    );
    // The server counts what is unread there, and the list shows it.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 2),
        summary("!b", "Beta", RoomCategory::Room, 0),
        summary("!i", "Invited", RoomCategory::Invite, 0),
    ]));
    for _ in 0..3 {
        frame(&mut app, &mut terminal);
    }
    assert_eq!(app.rooms[0].unread, 2);
    assert!(app.rooms[0].bold);
    // No receipt, no request for history, nothing at all.
    assert_eq!(drain(&mut commands), Vec::<String>::new());

    // Opened again and seen, it is read.
    app.on_event(key(KeyCode::Enter));
    assert_eq!(open_id(&app), Some("!a"));
    app.timeline.reached_start = true;
    app.on_matrix(timeline(&app, many(7)));
    frame(&mut app, &mut terminal);
    frame(&mut app, &mut terminal);
    assert!(marked_read(&mut commands) >= 1);
}

#[test]
fn a_message_in_the_room_that_was_left_notifies_like_any_other() {
    use crate::matrix::Notice;
    use crate::notify::NotifyMode;
    let (mut app, _terminal, _commands) = connected();
    app.notify_mode = NotifyMode::Terminal;
    let notice = |room: &str| {
        MatrixEvent::Notice(Notice {
            room_id: room.into(),
            room: "Alpha".into(),
            sender: "ann".into(),
            body: "hello".into(),
            highlight: false,
            thread: None,
        })
    };
    // Open and on screen: the message is being watched.
    app.on_matrix(notice("!a"));
    assert!(app.pending_notices.is_empty());
    // Closed: nobody is looking at it.
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    app.on_matrix(notice("!a"));
    let (notices, ..) = app.take_notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].room_id, "!a");

    // A count that rose there is news as well.
    app.detailed_notices.clear();
    app.shown_notices.clear();
    app.session_started = Instant::now().checked_sub(SESSION_SETTLE);
    let mut alpha = summary("!a", "Alpha", RoomCategory::Room, 2);
    alpha.server_notifications = 2;
    app.on_matrix(MatrixEvent::Rooms(vec![
        alpha,
        summary("!b", "Beta", RoomCategory::Room, 0),
        summary("!i", "Invited", RoomCategory::Invite, 0),
    ]));
    app.release_count_notices(Duration::ZERO);
    let (notices, ..) = app.take_notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].body, "2 new messages");
}

#[test]
fn the_room_list_keeps_the_focus_while_no_chat_is_open() {
    let (mut app, mut terminal) = drawn();
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    redraw(&mut app, &mut terminal);
    let cursor = app.sidebar.cursor;
    for event in [
        key(KeyCode::Tab),
        key(KeyCode::BackTab),
        key_mod(KeyCode::Left, KeyModifiers::ALT),
        key_mod(KeyCode::Right, KeyModifiers::ALT),
        key_mod(KeyCode::Up, KeyModifiers::ALT),
        key_mod(KeyCode::Down, KeyModifiers::ALT),
        alt('1'),
        alt('2'),
        alt('3'),
        key(KeyCode::PageUp),
        key(KeyCode::PageDown),
    ] {
        app.on_event(event.clone());
        assert_eq!(app.focus, Pane::Sidebar, "{event:?}");
        assert!(app.chat_closed(), "{event:?}");
        // Going nowhere does not move the list's cursor either.
        assert_eq!(app.sidebar.cursor, cursor, "{event:?}");
        assert_eq!(app.timeline.selected, None, "{event:?}");
    }
    // Moving about says nothing.
    assert!(app.toast.is_none());

    // A click where the chat was hits nothing.
    let (col, row) = find(&terminal, "No chat open");
    for (col, row) in [(col, row), (col + 20, row + 2), (col + 20, 27)] {
        app.on_event(click(col, row));
        app.on_event(mouse(MouseEventKind::ScrollUp, col, row));
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Right), col, row));
        assert_eq!(app.focus, Pane::Sidebar);
        assert!(app.chat_closed() && app.modal.is_none());
    }
    assert_eq!(app.timeline.scroll, 0);

    // Letters go where they go in the room list, its filter; a paste too.
    // Nothing lands in a draft nobody sees.
    type_text(&mut app, "bo");
    assert_eq!(app.sidebar.filter.as_str(), "bo");
    app.on_event(InputEvent::Paste("b".into()));
    assert_eq!(app.sidebar.filter.as_str(), "bob");
    assert!(app.composer.is_empty());
    assert!(app.attachments().is_empty());
    // Ctrl-C has no draft to clear.
    app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(app.chat_closed());
    assert!(app.rooms.iter().all(|room| room.draft.is_empty()));
}

#[test]
fn what_needs_an_open_chat_does_nothing_without_one() {
    // Every action that has a name, on the demo: none panics, and those about
    // the open chat leave everything as it is.
    for spec in keymap::ACTIONS {
        let (mut app, mut terminal) = drawn();
        app.on_event(key(KeyCode::Esc));
        assert!(app.chat_closed());
        app.perform(spec.action);
        redraw(&mut app, &mut terminal);
        app.after_draw();
        if spec.action.needs_open_chat() {
            assert!(app.chat_closed(), "{}", spec.name);
            assert!(app.modal.is_none(), "{}", spec.name);
            assert!(app.composer.is_empty(), "{}", spec.name);
            assert_eq!(app.focus, Pane::Sidebar, "{}", spec.name);
            assert_eq!(app.timeline.selected, None, "{}", spec.name);
            assert!(app.attachments().is_empty(), "{}", spec.name);
            assert!(app.editor_request.is_none(), "{}", spec.name);
            assert!(app.pending_copy.is_none(), "{}", spec.name);
        }
    }
    // With an account: none of them sends anything.
    for spec in keymap::ACTIONS
        .iter()
        .filter(|spec| spec.action.needs_open_chat())
    {
        let (mut app, mut terminal, mut commands) = closed();
        app.perform(spec.action);
        frame(&mut app, &mut terminal);
        assert_eq!(drain(&mut commands), Vec::<String>::new(), "{}", spec.name);
        assert!(app.chat_closed(), "{}", spec.name);
    }
    // A command says why nothing happened.
    let (mut app, _terminal, _commands) = closed();
    app.perform(Action::Search);
    assert_eq!(toast_text(&app), Some("No chat is open"));

    // The room-level ones are about the room under the cursor, as always in
    // the room list.
    let (mut app, _terminal, _commands) = closed();
    app.perform(Action::RoomInfo);
    match &app.modal {
        Some(Modal::RoomInfo(info)) => assert_eq!(info.room_id, "!a"),
        other => panic!("no room info: {other:?}"),
    }
    assert!(app.chat_closed());
}

#[test]
fn the_palette_offers_nothing_about_a_chat_that_is_not_open() {
    use crate::palette::Target;
    let (mut app, _terminal) = drawn();
    app.on_event(key(KeyCode::Esc));
    app.perform(Action::OpenPalette);
    let Some(Modal::Palette(palette)) = &app.modal else {
        panic!("no palette");
    };
    let entries: Vec<_> = (0..).map_while(|at| palette.entry_at(at)).collect();
    for entry in &entries {
        if let Target::Action(action) = entry.target
            && action.needs_open_chat()
        {
            assert!(!entry.enabled, "{}", entry.title);
        }
    }
    let enabled = |action: Action| {
        entries
            .iter()
            .find(|entry| matches!(entry.target, Target::Action(a) if a == action))
            .unwrap_or_else(|| panic!("no entry for {action:?}"))
            .enabled
    };
    assert!(!enabled(Action::Attach));
    assert!(!enabled(Action::OpenEmoji));
    assert!(!enabled(Action::Search));
    assert!(!enabled(Action::Focus(Pane::Composer)));
    assert!(!enabled(Action::ToggleUnread));
    assert!(enabled(Action::SearchEverywhere));
    assert!(enabled(Action::FocusRoomFilter));
    assert!(enabled(Action::RoomInfo));
    assert!(enabled(Action::NewRoom));
    // No room is "the current one".
    for entry in &entries {
        if matches!(entry.target, Target::Room(_)) {
            assert_ne!(entry.hint.as_deref(), Some("current"), "{}", entry.title);
        }
    }
}

#[test]
fn everything_that_opens_a_room_opens_one_again() {
    // The notification of another room, and of the room that was left.
    for room in ["!b", "!a"] {
        let (mut app, _terminal, mut commands) = closed();
        app.on_matrix(MatrixEvent::NoticeClicked {
            room_id: room.into(),
            event: None,
        });
        assert_eq!(open_id(&app), Some(room));
        assert_eq!(app.focus, Pane::Composer);
        let seen = drain(&mut commands);
        assert!(seen.contains(&format!("OpenRoom({room})")), "{seen:?}");
    }

    // A link to a room.
    let (mut app, _terminal, mut commands) = closed();
    app.rooms[1].id = "!b:example.org".into();
    assert!(app.try_open_matrix_link("https://matrix.to/#/%21b:example.org"));
    assert_eq!(open_id(&app), Some("!b:example.org"));
    assert!(drain(&mut commands).contains(&"OpenRoom(!b:example.org)".to_owned()));

    // The command palette's list of rooms.
    let (mut app, _terminal, mut commands) = closed();
    app.on_event(key_mod(KeyCode::Char('p'), KeyModifiers::CONTROL));
    type_text(&mut app, "Beta");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(open_id(&app), Some("!b"));
    assert_eq!(app.focus, Pane::Composer);
    assert!(drain(&mut commands).contains(&"OpenRoom(!b)".to_owned()));

    // The room list's filter, then Enter.
    let (mut app, _terminal, _commands) = closed();
    app.on_event(key_mod(KeyCode::Char('k'), KeyModifiers::CONTROL));
    type_text(&mut app, "bet");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(open_id(&app), Some("!b"));

    // Ctrl-↓ and Ctrl-↑ step from the list's cursor, which is on the room that
    // was left, and the room that opens is the one to write in.
    let (mut app, _terminal, mut commands) = closed();
    app.on_event(key_mod(KeyCode::Down, KeyModifiers::CONTROL));
    assert_eq!(open_id(&app), Some("!b"));
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.cursor_room(), app.open_index());
    assert!(drain(&mut commands).contains(&"OpenRoom(!b)".to_owned()));
    let (mut app, _terminal, _commands) = closed();
    app.on_event(key_mod(KeyCode::Up, KeyModifiers::CONTROL));
    assert_eq!(open_id(&app), Some("!i"));
    assert_eq!(app.cursor_room(), app.open_index());

    // A jump to a message (a search hit, a link to a message): in another room,
    // and in the room that was left, whose messages are not on screen.
    for room in ["!b", "!a"] {
        let (mut app, _terminal, mut commands) = closed();
        app.rooms[0].messages = vec![remote("1", "ann", "already loaded")];
        app.jump_to_event(room.into(), "$ev1".into(), None);
        let generation = app.next_gen;
        assert_eq!(
            drain(&mut commands),
            [format!("OpenEvent({room}, generation {generation})")]
        );
        // Until it arrives nothing changes.
        assert!(app.chat_closed());
        assert_eq!(app.timeline.selected, None);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: room.into(),
            generation,
            messages: vec![remote("1", "ann", "the one")],
            reached_start: true,
            detached: None,
        });
        assert_eq!(open_id(&app), Some(room));
        assert_eq!(app.focus, Pane::Timeline);
        assert_eq!(app.timeline.selected, Some(0));
        assert_eq!(app.messages().len(), 1);
    }

    // An invitation: opened from the list, then accepted.
    let (mut app, _terminal, mut commands) = closed();
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(open_id(&app), Some("!i"));
    drain(&mut commands);
    app.perform(Action::AcceptInvite);
    assert_eq!(drain(&mut commands), ["Join(!i)"]);
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 0),
        summary("!b", "Beta", RoomCategory::Room, 0),
        summary("!i", "Invited", RoomCategory::Room, 0),
    ]));
    assert_eq!(open_id(&app), Some("!i"));
    assert!(drain(&mut commands).contains(&"OpenRoom(!i)".to_owned()));

    // A room that was asked for (joined by a command, created, a chat begun)
    // opens when the list has it.
    let (mut app, _terminal, mut commands) = closed();
    app.manage.record_pending_open("!n".into());
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 0),
        summary("!b", "Beta", RoomCategory::Room, 0),
        summary("!n", "New", RoomCategory::Room, 0),
    ]));
    assert_eq!(open_id(&app), Some("!n"));
    assert_eq!(app.focus, Pane::Composer);
    assert!(drain(&mut commands).contains(&"OpenRoom(!n)".to_owned()));

    // In the demo, a thread from the list of a room's threads.
    let (mut app, _terminal) = drawn();
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    let left = app.active;
    app.jump_to_event(app.rooms[left].id.clone(), "demo:0".into(), None);
    assert_eq!(app.open_index(), Some(left));
    assert_eq!(app.timeline.selected, Some(0));
}

#[test]
fn with_the_setting_off_escape_stops_at_the_composer() {
    use crate::modal::Setting;
    let config = Config {
        esc_closes_chat: false,
        ..Config::default()
    };
    assert!(!App::new(&config, std::path::PathBuf::new(), None).esc_closes_chat);
    assert!(App::new(&Config::default(), std::path::PathBuf::new(), None).esc_closes_chat);

    let (mut app, mut terminal, mut commands) = connected();
    let dir = std::env::temp_dir().join(format!("matrix-rat-esc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let file = dir.join("config.toml");
    app.set_config_file(&file);
    // The settings row (and the palette's entry) writes it to the configuration.
    app.perform(Action::Setting(Setting::EscClosesChat));
    assert!(!app.esc_closes_chat);
    assert!(!Config::load(&file).unwrap().esc_closes_chat);
    assert_eq!(app.setting_value(Setting::EscClosesChat), "off");

    drain(&mut commands);
    type_text(&mut app, "x");
    drain(&mut commands);
    for _ in 0..3 {
        app.on_event(key(KeyCode::Esc));
        assert!(!app.chat_closed());
        assert_eq!(app.focus, Pane::Composer);
        assert_eq!(open_id(&app), Some("!a"));
        assert_eq!(app.composer.text(), "x");
    }
    assert_eq!(drain(&mut commands), Vec::<String>::new());
    // The steps before it are as they are with it on.
    app.on_event(alt('1'));
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.focus, Pane::Composer);
    redraw(&mut app, &mut terminal);
    find(&terminal, "Alpha");

    // On again, the chat closes; switched off with no chat open, the room that
    // was left is back: there is no such state without the setting.
    app.perform(Action::Setting(Setting::EscClosesChat));
    assert!(Config::load(&file).unwrap().esc_closes_chat);
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    app.perform(Action::Setting(Setting::EscClosesChat));
    assert!(!app.chat_closed());
    assert_eq!(open_id(&app), Some("!a"));
    assert_eq!(app.composer.text(), "x");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn closing_the_chat_shows_a_room_list_that_was_put_away() {
    let (mut app, mut terminal) = drawn();
    app.perform(Action::ToggleSidebar);
    assert!(app.sidebar.hidden);
    redraw(&mut app, &mut terminal);
    assert!(!screen_text(&terminal).contains("1 Rooms"));

    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    assert_eq!(app.focus, Pane::Sidebar);
    redraw(&mut app, &mut terminal);
    let screen = screen_text(&terminal);
    // The list is the one pane there is; the setting is as the user left it.
    assert!(screen.contains("1 Rooms"), "{screen}");
    assert!(!screen.contains("Type a message"), "{screen}");
    assert!(app.sidebar.hidden);

    // Shown again by its key, the list keeps the focus, next to the empty chat
    // area; put away again, it stays: it is all there is to see.
    app.perform(Action::ToggleSidebar);
    redraw(&mut app, &mut terminal);
    let screen = screen_text(&terminal);
    assert!(screen.contains("1 Rooms") && screen.contains("No chat open"));
    app.perform(Action::ToggleSidebar);
    assert_eq!(app.focus, Pane::Sidebar);
    redraw(&mut app, &mut terminal);
    assert!(screen_text(&terminal).contains("1 Rooms"));

    // A room is opened: the list is put away again.
    app.on_event(key(KeyCode::Enter));
    assert!(!app.chat_closed());
    redraw(&mut app, &mut terminal);
    let screen = screen_text(&terminal);
    assert!(!screen.contains("1 Rooms"), "{screen}");
    assert!(screen.contains("Type a message"), "{screen}");

    // In a narrow window the list takes the chat's place in the same way.
    let (mut app, _) = drawn();
    let mut narrow = Terminal::new(TestBackend::new(50, 20)).unwrap();
    redraw(&mut app, &mut narrow);
    assert!(!screen_text(&narrow).contains("1 Rooms"));
    app.on_event(key(KeyCode::Esc));
    redraw(&mut app, &mut narrow);
    let screen = screen_text(&narrow);
    assert!(screen.contains("1 Rooms"), "{screen}");
    assert!(!screen.contains("No chat open"), "{screen}");
}

#[test]
fn a_new_session_starts_with_a_room_open_again() {
    let (mut app, _terminal, mut commands) = closed();
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(!app.chat_closed());
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    drain(&mut commands);
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 0),
        summary("!b", "Beta", RoomCategory::Room, 0),
    ]));
    assert_eq!(open_id(&app), Some("!a"));
    assert!(drain(&mut commands).contains(&"OpenRoom(!a)".to_owned()));
}

#[test]
fn drafts_stay_with_their_room_and_edits_do_not_leak() {
    let (mut app, _) = drawn();
    type_text(&mut app, "draft for rust");
    app.open_room(2);
    assert!(app.composer.is_empty());
    type_text(&mut app, "draft for bob");
    app.open_room(0);
    assert_eq!(app.composer.text(), "draft for rust");
    app.composer.take();

    // Start editing in room 0, then switch: the edit text must not follow.
    app.timeline.selected = Some(5);
    app.focus = Pane::Timeline;
    app.on_event(key(KeyCode::Char('e')));
    assert!(matches!(app.compose_mode, ComposeMode::Edit(5)));
    app.open_room(2);
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert_eq!(app.composer.text(), "draft for bob");
    app.open_room(0);
    assert!(app.composer.is_empty());
}

#[test]
fn no_rooms_is_a_calm_empty_state() {
    let (mut app, mut terminal) = drawn();
    app.rooms.clear();
    redraw(&mut app, &mut terminal);
    type_text(&mut app, "hello");
    for code in [
        KeyCode::Enter,
        KeyCode::Up,
        KeyCode::Enter,
        KeyCode::Delete,
        KeyCode::Tab,
    ] {
        app.on_event(key(code));
        app.on_event(key(KeyCode::Char('e')));
        app.on_event(key(KeyCode::Char('r')));
        redraw(&mut app, &mut terminal);
    }
    app.on_event(click(40, 10));
    app.on_event(click(5, 5));
    redraw(&mut app, &mut terminal);
}

#[test]
fn a_real_room_is_preferred_over_an_invitation_at_startup() {
    let (mut app, _terminal) = drawn();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.rooms.clear();
    app.matrix = Some(handle);
    // The invitation arrives first, the joined room a moment later.
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        "!i",
        "Invited",
        RoomCategory::Invite,
        0,
    )]));
    assert_eq!(app.rooms[app.active].id, "!i");
    type_text(&mut app, "typed early");
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!a", "Alpha", RoomCategory::Room, 0),
    ]));
    assert_eq!(app.rooms[app.active].id, "!a");
    assert!(drain(&mut commands).contains(&"OpenRoom(!a)".to_owned()));
    // What was typed meanwhile is not lost.
    assert_eq!(app.composer.text(), "typed early");
    // An invitation the user opened themselves stays open.
    app.open_room(0);
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!a", "Alpha", RoomCategory::Room, 0),
        summary("!b", "Beta", RoomCategory::Room, 0),
    ]));
    assert_eq!(app.rooms[app.active].id, "!i");
}

#[test]
fn auto_switch_from_pending_restores_draft_and_clears_when_empty() {
    let (mut app, _terminal) = drawn();
    let (handle, _commands) = MatrixHandle::for_test();
    app.rooms.clear();
    app.matrix = Some(handle);
    // Two pending rooms arrive; the first is auto-opened.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!k", "Knocked", RoomCategory::Knock, 0),
    ]));
    assert_eq!(app.rooms[app.active].id, "!i");
    // If the second room has a draft and becomes joined, auto-switching to it
    // restores that draft instead of leaving it stranded on Room::draft.
    app.rooms[1].draft = "for k".to_owned();
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!k", "Knocked", RoomCategory::Room, 0),
    ]));
    assert_eq!(app.rooms[app.active].id, "!k");
    assert_eq!(app.composer.text(), "for k");
    assert!(app.rooms[app.active].draft.is_empty());

    // When early text was typed AND the auto-opened room already has its own draft,
    // both are merged into the composer (existing draft first, blank line, typed text)
    // so leaving and returning to the room loses neither.
    app.rooms.clear();
    app.composer.set_text("");
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!k", "Knocked", RoomCategory::Knock, 0),
    ]));
    assert_eq!(app.rooms[app.active].id, "!i");
    type_text(&mut app, "typed early");
    app.rooms[1].draft = "for k".to_owned();
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!k", "Knocked", RoomCategory::Room, 0),
        summary("!other", "Other", RoomCategory::Room, 0),
    ]));
    assert_eq!(app.rooms[app.active].id, "!k");
    assert_eq!(app.composer.text(), "for k\n\ntyped early");
    assert!(app.rooms[app.active].draft.is_empty());
    // Leaving `!k` and coming back preserves both texts.
    app.open_room(2);
    assert_eq!(app.rooms[app.active].id, "!other");
    assert_eq!(app.rooms[1].draft, "for k\n\ntyped early");
    app.open_room(1);
    assert_eq!(app.composer.text(), "for k\n\ntyped early");

    // If the sole auto-opened pending invite vanishes, stale composer text is cleared.
    app.rooms.clear();
    app.composer.set_text("");
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        "!i",
        "Invited",
        RoomCategory::Invite,
        0,
    )]));
    assert_eq!(app.rooms[app.active].id, "!i");
    type_text(&mut app, "stale text");
    app.on_matrix(MatrixEvent::Rooms(vec![]));
    assert!(app.rooms.is_empty());
    assert!(
        app.composer.is_empty(),
        "vanishing auto-opened pending room must clear the composer"
    );
}

#[test]
fn previous_room_tracks_history_skips_left_reopens_closed_and_redacts_debug() {
    let mut app = App::demo();
    app.rooms = vec![
        Room::new("!alpha:example.org", "Alpha", RoomKind::Room),
        Room::new("!beta:example.org", "Beta", RoomKind::Room),
        Room::new("!gamma:example.org", "Gamma", RoomKind::Room),
    ];
    app.active = 0;

    // No previous room yet -> plain toast.
    app.perform(Action::LastRoom);
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("No previous room")
    );
    assert_eq!(app.open_index(), Some(0));

    // A -> B -> LastRoom -> A -> LastRoom -> B.
    app.show_room(1);
    assert_eq!(app.open_index(), Some(1));
    app.perform(Action::LastRoom);
    assert_eq!(app.open_index(), Some(0));
    // Also via Alt-P keybinding.
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('p'),
        KeyModifiers::ALT,
    )));
    assert_eq!(app.open_index(), Some(1));

    // Debug redacts all room IDs in history.
    let dbg = format!("{app:?}");
    assert!(dbg.contains("room_history: 2"), "{dbg}");
    assert!(!dbg.contains("!alpha:example.org"), "{dbg}");
    assert!(!dbg.contains("!beta:example.org"), "{dbg}");

    // A -> B -> C, then B removed (left) -> LastRoom skips B and opens A.
    app.show_room(2);
    assert_eq!(app.open_index(), Some(2));
    app.rooms.remove(1);
    // `active` shifted from 2 to 1 after removing index 1.
    app.active = 1;
    app.perform(Action::LastRoom);
    assert_eq!(
        app.room().map(|r| r.id.as_str()),
        Some("!alpha:example.org")
    );

    // close_chat -> LastRoom reopens the closed room.
    app.perform(Action::CloseChat);
    assert!(app.chat_closed);
    assert_eq!(app.open_index(), None);
    app.perform(Action::LastRoom);
    assert!(!app.chat_closed);
    assert_eq!(
        app.room().map(|r| r.id.as_str()),
        Some("!alpha:example.org")
    );

    // reset_session clears room history.
    app.reset_session();
    assert!(app.room_history.is_empty());
    assert_eq!(app.last_room_index(), None);
}

#[test]
fn previous_room_bounded_at_32_and_palette_reflects_has_last_room() {
    let mut app = App::demo();
    assert!(!app.palette_context().has_last_room);
    for i in 0..40 {
        app.record_room_history(format!("!r{i}:example.org"));
    }
    assert_eq!(app.room_history.len(), 32);
    assert_eq!(
        app.room_history.first().map(String::as_str),
        Some("!r8:example.org")
    );
    assert_eq!(
        app.room_history.last().map(String::as_str),
        Some("!r39:example.org")
    );

    // Palette entry disabled when no previous room, enabled once one exists.
    let pal_none = crate::palette::Palette::open(app.palette_context());
    let entry_none = pal_none
        .entries
        .iter()
        .find(|e| e.target == crate::palette::Target::Action(Action::LastRoom))
        .expect("LastRoom in palette");
    assert!(!entry_none.enabled);

    app.show_room(1);
    let pal_some = crate::palette::Palette::open(app.palette_context());
    let entry_some = pal_some
        .entries
        .iter()
        .find(|e| e.target == crate::palette::Target::Action(Action::LastRoom))
        .expect("LastRoom in palette");
    assert!(entry_some.enabled);
    assert_eq!(entry_some.hint.as_deref(), Some("Alt-P"));
}

#[test]
fn browser_evicts_inactive_room_messages_beyond_lru_cap() {
    let mut app = App::demo();
    let (handle, _commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.platform = crate::platform::Platform::Browser;
    let msg = |i: usize| {
        vec![Message {
            id: format!("m{i}"),
            sender: "alice".to_owned(),
            body: format!("msg {i}"),
            ..Message::default()
        }]
    };
    app.rooms = (0..6)
        .map(|i| {
            Room::new(
                &format!("!r{i}:example.org"),
                &format!("R{i}"),
                RoomKind::Room,
            )
        })
        .collect();
    app.active = 0;
    app.rooms[0].messages = msg(0);

    // Visit 0 -> 1 -> 2 -> 3 -> 4 -> 5 sequentially, populating each room's timeline
    // as it opens (matching real `MatrixEvent::Timeline` delivery).
    for idx in 1..6 {
        app.open_room(idx);
        app.rooms[idx].messages = msg(idx);
        if idx == 1 {
            // Give room 1 an active in-flight upload so it must be spared while sending.
            app.rooms[1].messages.push(Message {
                id: "u1".to_owned(),
                sender: "me".to_owned(),
                state: SendState::Sending,
                upload: Some((50, 100)),
                ..Message::default()
            });
        }
    }

    // Open room (5) + two most recent (4, 3) stay populated; room 1 drops regular
    // messages and keeps ONLY its active upload message (`H3-5`); rooms 0 and 2 were
    // evicted and shrunk to capacity 0.
    assert!(app.rooms[0].messages.is_empty());
    assert_eq!(app.rooms[0].messages.capacity(), 0);
    assert_eq!(
        app.rooms[1]
            .messages
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        vec!["u1"]
    );
    assert!(app.rooms[2].messages.is_empty());
    assert_eq!(app.rooms[2].messages.capacity(), 0);
    assert!(!app.rooms[3].messages.is_empty());
    assert!(!app.rooms[4].messages.is_empty());
    assert!(!app.rooms[5].messages.is_empty());

    // `close_chat` runs eviction too (leaving 3 most recent in history populated).
    app.rooms[0].messages = msg(0);
    app.close_chat();
    assert!(app.rooms[0].messages.is_empty());
    assert!(!app.rooms[5].messages.is_empty());
    assert!(!app.rooms[4].messages.is_empty());
    assert!(!app.rooms[3].messages.is_empty());

    // Jumping to another room via `switch_room_state` also evicts past the cap.
    app.switch_room_state(0, true);
    app.rooms[0].messages = msg(0);
    // Active is 0, history tail is 5, 4, 3 -> keep {0, 5, 4}; room 3 gets evicted.
    assert!(!app.rooms[0].messages.is_empty());
    assert!(!app.rooms[5].messages.is_empty());
    assert!(!app.rooms[4].messages.is_empty());
    assert!(app.rooms[3].messages.is_empty());

    // Native terminals do NOT evict inactive room messages (`H3-6`).
    let mut native = App::demo();
    let (nh, _nc) = MatrixHandle::for_test();
    native.matrix = Some(nh);
    native.platform = crate::platform::Platform::Terminal;
    native.rooms = (0..8)
        .map(|i| {
            Room::new(
                &format!("!n{i}:example.org"),
                &format!("N{i}"),
                RoomKind::Room,
            )
        })
        .collect();
    native.active = 0;
    native.rooms[0].messages = msg(0);
    for idx in 1..8 {
        native.open_room(idx);
        native.rooms[idx].messages = msg(idx);
    }
    for (idx, room) in native.rooms.iter().enumerate() {
        assert!(
            !room.messages.is_empty(),
            "terminal should retain cached room {idx}"
        );
    }

    // Demo mode (`matrix.is_none()`) never evicts inactive rooms.
    let mut demo = App::demo();
    demo.platform = crate::platform::Platform::Browser;
    let initial_non_empty: Vec<bool> = demo.rooms.iter().map(|r| !r.messages.is_empty()).collect();
    for idx in 0..demo.rooms.len() {
        demo.open_room(idx);
    }
    let after_non_empty: Vec<bool> = demo.rooms.iter().map(|r| !r.messages.is_empty()).collect();
    assert_eq!(initial_non_empty, after_non_empty);
}
