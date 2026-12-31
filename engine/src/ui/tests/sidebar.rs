//! The room list: its cursor, its filters, previews, spaces and the rooms of low priority, and what
//! stands there (and where the chat would be) while there are no rooms to show.

use super::*;

#[test]
fn room_filter() {
    let mut app = App::demo();
    app.perform(Action::FocusRoomFilter);
    for c in "ma".chars() {
        app.type_char(c);
    }
    insta::assert_snapshot!(render(&mut app, 100, 16));
}

#[test]
fn sidebar_cursor_on_open_and_other_room() {
    let mut app = App::demo();
    app.perform(Action::Focus(Pane::Sidebar));
    insta::assert_snapshot!("sidebar_cursor_on_open_room", render(&mut app, 100, 16));
    app.perform(Action::SidebarDown);
    insta::assert_snapshot!("sidebar_cursor_on_other_room", render(&mut app, 100, 16));
}

#[test]
fn room_previews() {
    let mut app = App::demo();
    app.room_previews = true;
    app.rooms[2].preview = Some("bob: are you coming tonight? we start at eight".into());
    insta::assert_snapshot!(render(&mut app, 100, 30));
    // Narrow and low windows cut the lines but keep the pairs together.
    for (width, height) in [(40, 9), (24, 6), (12, 4)] {
        render(&mut app, width, height);
    }
}

#[test]
fn triage_sidebar_spaces_low_priority_and_filters() {
    use crate::action::Action;
    use crate::matrix::SpaceSummary;
    use crate::model::{Room, RoomKind};

    let mut app = App::demo();
    let mut quiet = Room::new("!quiet:example.org", "archive", RoomKind::LowPriority);
    quiet.unread = 1;
    quiet.bold = true;
    let mut direct_low = Room::new("!dm_low:example.org", "erin", RoomKind::LowPriority);
    direct_low.direct = true;
    direct_low.unread = 2;
    direct_low.bold = true;
    app.rooms.push(quiet);
    app.rooms.push(direct_low);
    app.spaces = vec![
        SpaceSummary {
            id: "!work:example.org".into(),
            name: "Work".into(),
            level: 0,
            rooms: vec!["rust".into(), "bob".into(), "!dm_low:example.org".into()],
            ..Default::default()
        },
        SpaceSummary {
            id: "!misc:example.org".into(),
            name: "Misc".into(),
            level: 0,
            rooms: vec!["design".into(), "!quiet:example.org".into()],
            ..Default::default()
        },
    ];
    app.select_space(Some(0));
    app.perform(Action::FilterUnread);
    app.timeline.detached = true;
    app.timeline.detached_new = 3;
    app.timeline.reached_end = false;
    app.perform(Action::SelectOlder);
    app.perform(Action::SelectOlder);
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn narrow_sidebar_quick_filters() {
    use crate::action::Action;

    let mut app = App::demo();
    app.sidebar.width = 16;
    app.perform(Action::FilterUnread);
    app.perform(Action::FilterPeople);
    insta::assert_snapshot!(render(&mut app, 80, 24));
}

#[test]
fn empty_account_shows_connecting_until_synced_and_keeps_login_text() {
    use crate::config::Config;
    use crate::matrix::{MatrixEvent, MatrixHandle, SyncStatus};

    // Before LoggedIn or NeedLogin nobody knows yet whether there are rooms: at every
    // start the saved login is opened first.
    let (handle, _rx) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
    let before_login = render(&mut app, 100, 30);
    assert!(before_login.contains("│ connecting…"), "{before_login}");
    assert!(before_login.contains("│ Connecting…"), "{before_login}");
    assert!(!before_login.contains("│ no rooms yet"), "{before_login}");
    assert!(!before_login.contains("│ No rooms yet."), "{before_login}");

    // Real worker order: LoggedIn -> Sync(Connecting) -> Sync(Synced) stays connecting
    // until MatrixEvent::CaughtUp arrives.
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Connecting));
    let connecting = render(&mut app, 100, 30);
    assert!(connecting.contains("│ connecting…"), "{connecting}");
    assert!(connecting.contains("│ Connecting…"), "{connecting}");
    assert!(!connecting.contains("│ no rooms yet"), "{connecting}");
    assert!(!connecting.contains("│ No rooms yet."), "{connecting}");

    app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    let synced_not_caught_up = render(&mut app, 100, 30);
    assert!(
        synced_not_caught_up.contains("│ connecting…"),
        "{synced_not_caught_up}"
    );
    assert!(
        synced_not_caught_up.contains("│ Connecting…"),
        "{synced_not_caught_up}"
    );

    app.on_matrix(MatrixEvent::CaughtUp);
    let caught_up = render(&mut app, 100, 30);
    assert!(caught_up.contains("│ no rooms yet"), "{caught_up}");
    assert!(caught_up.contains("│ No rooms yet."), "{caught_up}");
    assert!(!caught_up.contains("│ connecting…"), "{caught_up}");
    assert!(!caught_up.contains("│ Connecting…"), "{caught_up}");

    // Re-login clears caught_up so connecting text returns until the new CaughtUp.
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Connecting));
    let relogin = render(&mut app, 100, 30);
    assert!(relogin.contains("│ connecting…"), "{relogin}");
    assert!(relogin.contains("│ Connecting…"), "{relogin}");

    // Offline, Error, and Stopped suppress connecting text even before CaughtUp.
    for status in [
        SyncStatus::Offline,
        SyncStatus::Error("network: failed".into()),
        SyncStatus::Stopped,
    ] {
        app.on_matrix(MatrixEvent::Sync(status));
        let text = render(&mut app, 100, 30);
        assert!(text.contains("│ no rooms yet"), "{text}");
        assert!(text.contains("│ No rooms yet."), "{text}");
        assert!(!text.contains("│ connecting…"), "{text}");
        assert!(!text.contains("│ Connecting…"), "{text}");
    }

    // NeedLogin / logged-out states keep existing text.
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Connecting));
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    let login = render(&mut app, 100, 30);
    assert!(login.contains("│ no rooms yet"), "{login}");
    assert!(login.contains("│ No rooms yet."), "{login}");

    // Filtered or space-scoped views keep their specific empty-state labels.
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Connecting));
    app.sidebar.filter.set("zzz");
    let filtered = render(&mut app, 100, 30);
    assert!(filtered.contains("│ no rooms match"), "{filtered}");
    app.sidebar.filter.set("  ");
    let only_spaces = render(&mut app, 100, 30);
    assert!(!only_spaces.contains("no rooms match"), "{only_spaces}");
    app.sidebar.filter.clear();
    app.space = Some("!space:example.org".to_owned());
    let scoped = render(&mut app, 100, 30);
    assert!(scoped.contains("│ no rooms here"), "{scoped}");
}
