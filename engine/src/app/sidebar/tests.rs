use std::path::PathBuf;

use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::tests::{
    click, connected, drain, drawn, find, key, key_mod, redraw, screen_text, summary, type_text,
};
use crate::config::Config;
use crate::input::{KeyCode, KeyModifiers};
use crate::matrix::{MatrixEvent, RoomCategory};

#[test]
fn the_room_that_was_left_is_filtered_like_any_other() {
    let (mut app, _terminal) = drawn();
    let left = app.active;
    assert!(!app.rooms[left].shows_unread());
    // Open, it stays in the list whatever the quick filters say...
    app.perform(Action::FilterUnread);
    assert!(app.visible_rooms().contains(&left));
    app.perform(Action::FilterUnread);
    // ...left, it is a room like the others.
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    assert_eq!(app.cursor_room(), Some(left));
    app.perform(Action::FilterUnread);
    assert!(!app.visible_rooms().contains(&left));
    assert!(app.cursor_room().is_some_and(|room| room != left));
    // Closed with the filter on, the cursor is on a room that is listed.
    let (mut app, _terminal) = drawn();
    app.perform(Action::FilterUnread);
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    assert!(app.cursor_room().is_some_and(|room| room != left));
}

#[test]
fn filter_then_enter_opens_the_match() {
    let (mut app, _) = drawn();
    app.on_event(key_mod(KeyCode::Char('r'), KeyModifiers::ALT));
    type_text(&mut app, "nix");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.rooms[app.active].name, "nixos");
    assert_eq!(app.focus, Pane::Composer);
    assert!(app.sidebar.filter.is_empty());
}

/// A phone's keyboard puts a space after every word that it offers. It stays in the field.
#[test]
fn spaces_around_what_is_typed_for_a_room_are_not_looked_for() {
    let (mut app, _) = drawn();
    let all = app.visible_rooms();
    let looks_for = |app: &mut App, typed: &str| {
        app.on_event(key_mod(KeyCode::Char('r'), KeyModifiers::ALT));
        type_text(app, typed);
        assert_eq!(app.sidebar.filter, typed);
        app.visible_rooms()
    };
    let found = looks_for(&mut app, "nix");
    assert_eq!(found.len(), 1);
    for typed in ["nix ", " nix", "  nix  "] {
        assert_eq!(looks_for(&mut app, typed), found, "{typed:?}");
    }
    assert_eq!(looks_for(&mut app, "  "), all);
    // One between two words is looked for.
    assert!(looks_for(&mut app, "nix o").is_empty());
    app.rooms[found[0]].name = "nix os".to_owned();
    assert_eq!(looks_for(&mut app, "nix o"), found);

    looks_for(&mut app, "nix ");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.active, found[0]);
    assert_eq!(app.focus, Pane::Composer);
}

#[test]
fn room_updates_keep_the_open_room_and_its_draft() {
    let (mut app, mut terminal) = drawn();
    app.rooms.clear();
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 0),
        summary("!b", "Beta", RoomCategory::Person, 2),
        summary("!c", "Gamma", RoomCategory::Invite, 0),
    ]));
    redraw(&mut app, &mut terminal);
    assert_eq!(app.rooms[app.active].id, "!a");
    app.open_room(1);
    type_text(&mut app, "draft");
    // The server reorders and renames; Beta moves to the front, Alpha disappears.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!b", "Beta renamed", RoomCategory::Favourite, 0),
        summary("!c", "Gamma", RoomCategory::Invite, 0),
        summary("!d", "Delta", RoomCategory::Room, 7),
    ]));
    assert_eq!(app.rooms[app.active].id, "!b");
    assert_eq!(app.rooms[app.active].name, "Beta renamed");
    assert_eq!(app.composer.text(), "draft");
    assert_eq!(app.rooms[2].unread, 7);
    redraw(&mut app, &mut terminal);
    find(&terminal, "Invites");

    // The open room vanishes: fall back to the first one without panicking.
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        "!d",
        "Delta",
        RoomCategory::Room,
        0,
    )]));
    assert_eq!(app.rooms[app.active].id, "!d");
    app.on_matrix(MatrixEvent::Rooms(Vec::new()));
    redraw(&mut app, &mut terminal);
}

#[test]
fn ctrl_arrows_walk_through_the_rooms_from_anywhere() {
    let (mut app, mut terminal) = drawn();
    let order = app.visible_rooms();
    assert_eq!(app.active, order[0]);
    assert_eq!(app.focus, Pane::Composer);
    type_text(&mut app, "draft");
    app.on_event(key_mod(KeyCode::Down, KeyModifiers::CONTROL));
    assert_eq!(app.active, order[1]);
    assert_eq!(app.focus, Pane::Composer);
    assert!(app.composer.is_empty());
    // Back again: the draft waited in its room; the top wraps to the bottom.
    app.on_event(key_mod(KeyCode::Up, KeyModifiers::CONTROL));
    assert_eq!(app.composer.text(), "draft");
    app.on_event(key_mod(KeyCode::Up, KeyModifiers::CONTROL));
    assert_eq!(app.active, *order.last().unwrap());
    assert_eq!(app.cursor_room(), Some(app.active));
    // From the room list the focus stays in the list.
    app.on_event(key_mod(KeyCode::Char('1'), KeyModifiers::ALT));
    app.on_event(key_mod(KeyCode::Down, KeyModifiers::CONTROL));
    assert_eq!((app.active, app.focus), (order[0], Pane::Sidebar));
    redraw(&mut app, &mut terminal);
}

#[test]
fn spaces_narrow_the_room_list() {
    use crate::matrix::SpaceSummary;
    let (mut app, mut terminal, _commands) = connected();
    let space = |id: &str, name: &str, level: u8, rooms: &[&str]| SpaceSummary {
        id: id.into(),
        name: name.into(),
        level,
        rooms: rooms.iter().map(|r| (*r).to_owned()).collect(),
        ..Default::default()
    };
    // No spaces: no header line, and the key says so.
    app.on_event(key_mod(KeyCode::Char('s'), KeyModifiers::ALT));
    assert!(app.space.is_none() && app.toast.is_some());
    app.on_matrix(MatrixEvent::Spaces(vec![
        space("!work", "Work", 0, &["!team"]),
        space("!team", "Team", 1, &["!a"]),
        space("!fun", "Fun", 0, &["!b"]),
    ]));
    let names = |app: &App| -> Vec<String> {
        app.visible_rooms()
            .into_iter()
            .map(|i| app.rooms[i].name.clone())
            .collect()
    };
    assert_eq!(names(&app), ["Invited", "Alpha", "Beta"]);
    // A top-level space shows the rooms of the spaces inside it too; invitations
    // stay visible everywhere.
    app.on_event(key_mod(KeyCode::Char('s'), KeyModifiers::ALT));
    assert_eq!(app.space_name().as_deref(), Some("Work"));
    assert_eq!(names(&app), ["Invited", "Alpha"]);
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "▸");
    // The arrow in the list steps on: Team, then Fun, then all rooms again.
    app.on_event(click(col, row));
    assert_eq!(app.space_name().as_deref(), Some("Work › Team"));
    app.on_event(key_mod(KeyCode::Char('s'), KeyModifiers::ALT));
    assert_eq!(app.space_name().as_deref(), Some("Fun"));
    assert_eq!(names(&app), ["Invited", "Beta"]);
    app.on_event(key_mod(KeyCode::Char('s'), KeyModifiers::ALT));
    assert!(app.space.is_none());
    // A space that disappears while selected gives the whole list back.
    app.select_space(Some(2));
    app.on_matrix(MatrixEvent::Spaces(vec![space(
        "!work",
        "Work",
        0,
        &["!a"],
    )]));
    assert!(app.space.is_none());
    assert_eq!(names(&app).len(), 3);

    // A space inside two others is listed twice; stepping still visits every
    // entry and comes back to all rooms, forwards and backwards.
    app.on_matrix(MatrixEvent::Spaces(vec![
        space("!one", "One", 0, &[]),
        space("!shared", "Shared", 1, &["!a"]),
        space("!two", "Two", 0, &[]),
        space("!shared", "Shared", 1, &["!a"]),
        space("!three", "Three", 0, &["!b"]),
    ]));
    let mut seen = Vec::new();
    for _ in 0..6 {
        app.perform(Action::SpaceNext);
        seen.push(app.space_name().unwrap_or_else(|| "All".into()));
    }
    assert_eq!(
        seen,
        ["One", "One › Shared", "Two", "Two › Shared", "Three", "All"]
    );
    app.perform(Action::SpacePrev);
    assert_eq!(app.space_name().as_deref(), Some("Three"));
    app.perform(Action::SpacePrev);
    assert_eq!(app.space_name().as_deref(), Some("Two › Shared"));
    // An update keeps that very entry selected, and an empty space says so.
    app.on_matrix(MatrixEvent::Spaces(vec![
        space("!one", "One", 0, &[]),
        space("!shared", "Shared", 1, &["!a"]),
        space("!two", "Two", 0, &[]),
        space("!shared", "Shared", 1, &["!a"]),
        space("!empty", "Empty", 0, &[]),
    ]));
    assert_eq!(app.space_name().as_deref(), Some("Two › Shared"));
    app.select_space(Some(4));
    app.rooms.retain(|room| !room.is_pending());
    redraw(&mut app, &mut terminal);
    find(&terminal, "no rooms here");

    // While all rooms are shown, an update leaves the cursor where it is.
    app.select_space(None);
    app.sidebar.cursor = 1;
    app.on_matrix(MatrixEvent::Spaces(vec![space("!one", "One", 0, &[])]));
    assert_eq!(app.sidebar.cursor, 1);
}

#[test]
fn sidebar_filter_edits_mid_text_handles_graphemes_and_clicks_to_place() {
    let (mut app, mut terminal, _commands) = connected();
    let ctrl = |c: char| key_mod(KeyCode::Char(c), KeyModifiers::CONTROL);
    let ctrl_key = |code: KeyCode| key_mod(code, KeyModifiers::CONTROL);

    app.set_focus(Pane::Sidebar);
    type_text(&mut app, "cafe");
    app.on_event(key(KeyCode::Char('\u{0301}'))); // combining acute -> "cafe\u{0301}"
    type_text(&mut app, " 👍🏽 alp");
    app.on_event(ctrl_key(KeyCode::Left));
    app.on_event(ctrl('a'));
    app.on_event(key(KeyCode::Delete)); // drops 'c'
    app.on_event(key(KeyCode::Char('C')));
    app.on_event(ctrl('e'));
    app.on_event(ctrl('w')); // drops "alp"
    assert_eq!(app.sidebar.filter, "Cafe\u{0301} 👍🏽 ");
    // One Backspace after space removes ' ', next single Backspace removes whole 👍🏽.
    app.on_event(key(KeyCode::Backspace));
    app.on_event(key(KeyCode::Backspace));
    assert_eq!(app.sidebar.filter, "Cafe\u{0301} ");

    // Redraw and click at column 2 of the filter text (between 'a' and 'f').
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, " / Cafe\u{0301}");
    app.on_event(click(col + 3 + 2, row));
    app.on_event(key(KeyCode::Char('X')));
    assert_eq!(app.sidebar.filter, "CaXfe\u{0301} ");
}

#[test]
fn room_list_quick_filters_combine_and_reset_on_esc_and_logout() {
    let (mut app, mut terminal, mut commands) = connected();
    let mut dm_fav = summary("!dmfav", "Alice", RoomCategory::Favourite, 1);
    dm_fav.direct = true;
    let mut dm_read = summary("!dm", "Dan", RoomCategory::Person, 0);
    dm_read.direct = true;
    let mut low_unread = summary("!low", "LowNews", RoomCategory::LowPriority, 4);
    low_unread.direct = false;
    let ch_unread = summary("!unread", "Rust", RoomCategory::Room, 2);
    let ch_open = summary("!open", "OpenChannel", RoomCategory::Room, 0);
    app.on_matrix(MatrixEvent::Rooms(vec![
        dm_fav, ch_open, dm_read, ch_unread, low_unread,
    ]));
    app.open_room(1); // OpenChannel (`!open`, read group room)
    drain(&mut commands);

    let names = |app: &App| -> Vec<String> {
        app.visible_rooms()
            .into_iter()
            .map(|i| app.rooms[i].name.clone())
            .collect()
    };
    assert_eq!(
        names(&app),
        ["Alice", "Dan", "OpenChannel", "Rust", "LowNews"]
    );

    // Alt-O ("Unread only"): keeps unread rooms + OpenChannel (active).
    app.on_event(key_mod(KeyCode::Char('o'), KeyModifiers::ALT));
    assert!(app.sidebar.unread_only);
    assert_eq!(names(&app), ["Alice", "OpenChannel", "Rust", "LowNews"]);

    // Alt-D ("People only"): combined AND filter -> direct unread (Alice) + OpenChannel (active).
    app.on_event(key_mod(KeyCode::Char('d'), KeyModifiers::ALT));
    assert!(app.sidebar.people_only);
    assert_eq!(names(&app), ["Alice", "OpenChannel"]);

    // Toggle Unread off via clicking chip -> People only (Alice in Favourites + Dan + OpenChannel).
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "● Unread");
    app.on_event(click(col + 2, row));
    assert!(!app.sidebar.unread_only);
    assert_eq!(names(&app), ["Alice", "Dan", "OpenChannel"]);

    // Combine with space + text filter.
    app.on_matrix(MatrixEvent::Spaces(vec![crate::matrix::SpaceSummary {
        id: "!sp".into(),
        name: "Friends".into(),
        level: 0,
        rooms: vec!["!dmfav".into(), "!open".into()],
        ..Default::default()
    }]));
    app.select_space(Some(0));
    assert_eq!(names(&app), ["Alice", "OpenChannel"]);
    app.sidebar.filter.set("ali");
    assert_eq!(names(&app), ["Alice"]);
    app.sidebar.filter.clear();

    // Command palette toggles People off cleanly.
    app.on_event(key_mod(KeyCode::Char('p'), KeyModifiers::CONTROL));
    type_text(&mut app, "Filter: People");
    app.on_event(key(KeyCode::Enter));
    assert!(!app.sidebar.people_only);

    // Narrow sidebar (inner.width < 18): compact indicator instead of chip strip.
    app.sidebar.width = 16;
    app.perform(Action::FilterUnread);
    app.perform(Action::FilterPeople);
    redraw(&mut app, &mut terminal);
    let screen = screen_text(&terminal);
    assert!(!screen.contains("● Unread"), "{screen}");
    find(&terminal, " UP");

    // Esc in sidebar resets quick filters and typed filter.
    app.sidebar.filter.set("rust");
    app.set_focus(Pane::Sidebar);
    app.on_event(key(KeyCode::Esc));
    assert!(app.sidebar.filter.is_empty());
    assert!(!app.sidebar.unread_only);
    assert!(!app.sidebar.people_only);

    // Unicode room names still filter case-insensitively and empty filter returns full order.
    app.select_space(None);
    app.rooms[0].name = "Übung".to_owned();
    app.sidebar.filter.set("üb");
    assert_eq!(names(&app), ["Übung"]);
    app.sidebar.filter.clear();
    assert_eq!(
        names(&app),
        ["Übung", "Dan", "OpenChannel", "Rust", "LowNews"]
    );

    // Session-only: reset_session clears quick filters, and Config ignores them.
    app.perform(Action::FilterUnread);
    app.perform(Action::FilterPeople);
    app.reset_session();
    assert!(!app.sidebar.unread_only);
    assert!(!app.sidebar.people_only);
    let cfg = Config::parse("unread_only = true\npeople_only = true\n").unwrap();
    let fresh = App::new(&cfg, PathBuf::new(), None);
    assert!(!fresh.sidebar.unread_only);
    assert!(!fresh.sidebar.people_only);
}

/// Forty rooms, for what depends on the place in a long list.
fn many_rooms(name: &str) -> MatrixEvent {
    let rooms = (0..40).map(|n| {
        let id = format!("!{name}{n}");
        summary(&id, &format!("{name} {n:02}"), RoomCategory::Room, 0)
    });
    MatrixEvent::Rooms(rooms.collect())
}

/// What was looked for among the rooms of a session is nothing to the next one, which
/// would list only what it matches.
#[test]
fn the_filter_of_the_room_list_goes_with_its_session() {
    let (mut app, mut terminal, _commands) = connected();
    app.on_event(key_mod(KeyCode::Char('r'), KeyModifiers::ALT));
    type_text(&mut app, "alpha");
    assert_eq!(app.visible_rooms().len(), 1);
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    redraw(&mut app, &mut terminal);
    let screen = screen_text(&terminal);
    assert!(!screen.contains("alpha"), "{screen}");
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@other:example.org".into(),
    });
    app.on_matrix(many_rooms("Harbour"));
    assert_eq!(app.visible_rooms().len(), 40);
}

/// Nor is the place in its list, far down as it may have been.
#[test]
fn the_next_session_begins_at_the_top_of_its_room_list() {
    let (mut app, mut terminal, _commands) = connected();
    app.on_matrix(many_rooms("Garden"));
    app.set_focus(Pane::Sidebar);
    for _ in 0..35 {
        app.on_event(key(KeyCode::Down));
    }
    redraw(&mut app, &mut terminal);
    assert!(app.sidebar.cursor > 0 && app.sidebar.scroll > 0);
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@other:example.org".into(),
    });
    app.on_matrix(many_rooms("Harbour"));
    assert_eq!(app.cursor_room(), app.open_index());
    redraw(&mut app, &mut terminal);
    find(&terminal, "Harbour 00");
}

#[test]
fn space_unread_counts_subspaces_muted_shared_other_indicator_and_palette() {
    use crate::matrix::SpaceSummary;
    let (mut app, mut terminal, _commands) = connected();
    let r_parent = summary("!rp", "ParentRoom", RoomCategory::Room, 2);
    let mut r_sub = summary("!rs", "SubRoom", RoomCategory::Room, 3);
    r_sub.mention = true;
    let mut r_muted = summary("!rm", "MutedRoom", RoomCategory::Room, 9);
    r_muted.muted = true;
    r_muted.mention = true;
    let r_shared = summary("!rsh", "SharedRoom", RoomCategory::Room, 4);
    let mut r_marked = summary("!rmk", "MarkedRoom", RoomCategory::LowPriority, 0);
    r_marked.marked_unread = true;
    let mut r_direct_low = summary("!dl", "Dana", RoomCategory::LowPriority, 0);
    r_direct_low.direct = true;
    r_direct_low.marked_unread = true;

    app.on_matrix(MatrixEvent::Rooms(vec![
        r_parent,
        r_sub,
        r_muted,
        r_shared,
        r_marked,
        r_direct_low,
    ]));
    app.on_matrix(MatrixEvent::Spaces(vec![
        // Parent Work lists !rp AND !rs directly; Team also lists !rs and !rm and !rsh -> !rs must not double-count, !rm is muted!
        SpaceSummary {
            id: "!work".into(),
            name: "Work".into(),
            level: 0,
            rooms: vec!["!rp".into(), "!rs".into()],
            ..Default::default()
        },
        SpaceSummary {
            id: "!team".into(),
            name: "Team".into(),
            level: 1,
            rooms: vec!["!rs".into(), "!rm".into(), "!rsh".into()],
            ..Default::default()
        },
        // Second top-level space Play shares !rsh and contains marked-unread !rmk.
        SpaceSummary {
            id: "!play".into(),
            name: "Play".into(),
            level: 0,
            rooms: vec!["!rsh".into(), "!rmk".into()],
            ..Default::default()
        },
    ]));

    // Work (level 0): !rp(2) + !rs(3,@) + !rsh(4) = 9, mention = true (!rm muted excluded, !rs counted once!).
    assert_eq!(
        app.space_unread(0),
        crate::model::SpaceUnread {
            unread: true,
            notifications: 9,
            mention: true,
        }
    );
    // Team (sub-space): !rs(3,@) + !rsh(4) = 7, mention = true.
    assert_eq!(
        app.space_unread(1),
        crate::model::SpaceUnread {
            unread: true,
            notifications: 7,
            mention: true,
        }
    );
    // Play (level 0): !rsh(4) + !rmk(marked, 0) = 4, unread = true, mention = false (!rsh counts in BOTH Work and Play!).
    assert_eq!(
        app.space_unread(2),
        crate::model::SpaceUnread {
            unread: true,
            notifications: 4,
            mention: false,
        }
    );

    // Selecting Work: other_spaces_unread sees !rmk (marked_unread, 0 notifications -> unread: true), ignores Team rooms already in Work!
    app.select_space(Some(0));
    assert_eq!(
        app.other_spaces_unread(),
        crate::model::SpaceUnread {
            unread: true,
            notifications: 0,
            mention: false,
        }
    );
    redraw(&mut app, &mut terminal);
    find(&terminal, "◂ Work 9 ▸ •");

    // Selecting Play: other spaces (!rp 2 + !rs 3,@) -> 5 unread + mention indicator "+5".
    app.select_space(Some(2));
    assert_eq!(
        app.other_spaces_unread(),
        crate::model::SpaceUnread {
            unread: true,
            notifications: 5,
            mention: true,
        }
    );
    redraw(&mut app, &mut terminal);
    find(&terminal, "◂ Play 4 ▸ +5");

    // All rooms: no "other" indicator.
    app.select_space(None);
    assert!(!app.other_spaces_unread().unread);

    // Command palette shows spaces with unread counts and switches to Work › Team.
    app.on_event(key_mod(KeyCode::Char('p'), KeyModifiers::CONTROL));
    redraw(&mut app, &mut terminal);
    type_text(&mut app, "Work Team");
    redraw(&mut app, &mut terminal);
    find(&terminal, "7 unread · @");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.space_name().as_deref(), Some("Work › Team"));
}
