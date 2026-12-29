use std::time::Duration;

use super::{NOTICE_MOST, SESSION_SETTLE};
use crate::action::{Action, Pane};
use crate::app::tests::{commands_sent, connected, drain, drawn, summary, type_text, with_worker};
use crate::app::{App, OsRequest};
use crate::input::InputEvent;
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixHandle, RecoveryStatus, RoomCategory, RoomSummary, SyncStatus,
};
use crate::modal::{Modal, Setting};
use crate::model::{ItemRef, Message};
use crate::time::Instant;
use crate::ui;

#[test]
fn do_not_disturb_holds_every_notification_back_and_says_that_it_is_on() {
    use crate::matrix::Notice;
    use crate::notify::NotifyMode;
    let (mut app, mut terminal, _commands) = connected();
    let mut screen = |app: &mut App| {
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
        format!("{}", terminal.backend())
    };
    app.notify_mode = NotifyMode::Terminal;
    let notice = |highlight| {
        MatrixEvent::Notice(Notice {
            room_id: "!b".into(),
            room: "Beta".into(),
            sender: "ann".into(),
            body: "hello".into(),
            highlight,
            thread: None,
        })
    };
    // One is waiting when the switch is turned on: it is not shown later either.
    app.on_matrix(notice(false));
    assert_eq!(app.pending_notices.len(), 1);
    app.perform(Action::Setting(Setting::DoNotDisturb));
    assert!(app.do_not_disturb);
    assert!(app.pending_notices.is_empty());
    app.shown_notices.clear();
    app.on_matrix(notice(false));
    app.on_matrix(notice(true));
    assert!(app.pending_notices.is_empty());
    app.toast = None;
    assert!(screen(&mut app).contains("do not disturb"));

    // Off again: notifications come back, the mark goes.
    app.perform(Action::Setting(Setting::DoNotDisturb));
    app.shown_notices.clear();
    app.on_matrix(notice(false));
    assert_eq!(app.pending_notices.len(), 1);
    app.toast = None;
    assert!(!screen(&mut app).contains("do not disturb"));
}

/// A notification that comes some time after its message (its room's members were not
/// known) is shown as any other. If the room's count was told meanwhile the user knows
/// already: not a second time for the same message.
#[test]
fn a_late_notification_is_not_shown_again_for_what_the_count_has_told() {
    use crate::matrix::Notice;
    use crate::notify::NotifyMode;
    let (mut app, _terminal, _commands) = connected();
    app.notify_mode = NotifyMode::Terminal;
    app.session_started = Instant::now().checked_sub(SESSION_SETTLE);
    let late = |body: &str| {
        MatrixEvent::LateNotice(Notice {
            room_id: "!b".into(),
            room: "Beta".into(),
            sender: "ann".into(),
            body: body.into(),
            highlight: false,
            thread: None,
        })
    };
    let counted = |count: u64| {
        let mut beta = summary("!b", "Beta", RoomCategory::Room, 0);
        beta.server_notifications = count;
        MatrixEvent::Rooms(vec![summary("!a", "Alpha", RoomCategory::Room, 0), beta])
    };
    let shown = |app: &mut App| -> Vec<String> {
        // (The pause of the room is over.)
        app.shown_notices.clear();
        let (notices, ..) = app.take_notices();
        notices.into_iter().map(|notice| notice.body).collect()
    };
    // The members came at once: the count that waits goes, the message is shown.
    app.on_matrix(counted(1));
    app.on_matrix(late("one"));
    app.release_count_notices(Duration::ZERO);
    assert_eq!(shown(&mut app), ["one"]);
    app.detailed_notices.clear();
    // They took their time, and the count was told.
    app.on_matrix(counted(2));
    app.release_count_notices(Duration::ZERO);
    assert_eq!(shown(&mut app), ["2 new messages"]);
    app.on_matrix(late("two"));
    assert_eq!(shown(&mut app), [""; 0]);
    // One more message came, and its count waits still.
    app.on_matrix(counted(3));
    app.on_matrix(late("three"));
    app.release_count_notices(Duration::ZERO);
    assert_eq!(shown(&mut app), ["three"]);
    // Do not disturb holds a late one back as well.
    app.counted_notices.clear();
    app.do_not_disturb = true;
    app.on_matrix(late("four"));
    assert_eq!(shown(&mut app), [""; 0]);
}

#[test]
fn notifications_only_for_what_is_not_being_watched() {
    use crate::matrix::Notice;
    use crate::notify::NotifyMode;
    let (mut app, _terminal, _commands) = connected();
    app.notify_mode = NotifyMode::Terminal;
    let notice = |room: &str| {
        MatrixEvent::Notice(Notice {
            room_id: room.into(),
            room: "Beta".into(),
            sender: "ann".into(),
            body: "hello".into(),
            highlight: false,
            thread: None,
        })
    };
    // The open room, window focused: the message is on screen already.
    app.on_matrix(notice("!a"));
    assert!(app.pending_notices.is_empty());
    // Another room, or the same room with the window in the background.
    app.on_matrix(notice("!b"));
    app.on_event(InputEvent::FocusLost);
    app.on_matrix(notice("!a"));
    let (notices, mode, preview) = app.take_notices();
    assert_eq!(
        (notices.len(), mode, preview),
        (2, NotifyMode::Terminal, true)
    );
    assert!(app.pending_notices.is_empty());
    // A risen unread count is news too, shown after a short wait, once the
    // session has settled (right after login it is only the backlog arriving)...
    app.detailed_notices.clear();
    app.shown_notices.clear();
    app.session_started = Some(Instant::now());
    let mut early = summary("!b", "Beta", RoomCategory::Room, 1);
    early.server_notifications = 1;
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 0),
        early,
        summary("!i", "Invited", RoomCategory::Invite, 3),
    ]));
    app.release_count_notices(Duration::ZERO);
    assert!(app.pending_notices.is_empty());
    app.session_started = Instant::now().checked_sub(SESSION_SETTLE);
    let mut beta = summary("!b", "Beta", RoomCategory::Room, 0);
    let rooms = |beta: &RoomSummary| {
        MatrixEvent::Rooms(vec![
            summary("!a", "Alpha", RoomCategory::Room, 0),
            beta.clone(),
            summary("!i", "Invited", RoomCategory::Invite, 3),
        ])
    };
    beta.notifications = 2;
    beta.server_notifications = 2;
    app.on_matrix(rooms(&beta));
    assert!(app.pending_notices.is_empty());
    app.release_count_notices(Duration::ZERO);
    let (notices, ..) = app.take_notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(
        (notices[0].room.as_str(), notices[0].body.as_str()),
        ("Beta", "2 new messages")
    );
    // ...the same count again is not, and a detailed notice replaces the plain one.
    app.on_matrix(rooms(&beta));
    beta.server_notifications = 3;
    app.on_matrix(rooms(&beta));
    // (The per-room pause is over by then.)
    app.shown_notices.clear();
    app.on_matrix(notice("!b"));
    app.release_count_notices(Duration::ZERO);
    let (notices, ..) = app.take_notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].body, "hello");
    // A busy room gets one notification per pause, a flood from many rooms is cut
    // short, and neither limit is reset by the event loop taking them.
    app.shown_notices.clear();
    for _ in 0..20 {
        app.on_matrix(notice("!b"));
        app.take_notices();
    }
    assert_eq!(app.shown_notices.len(), 1);
    let mut shown = 1;
    for n in 0..20 {
        app.on_matrix(notice(&format!("!room{n}")));
        shown += app.take_notices().0.len();
    }
    assert_eq!(shown, NOTICE_MOST);
    // Not while scrolled back or behind the help: then it is not on screen.
    app.shown_notices.clear();
    app.on_event(InputEvent::FocusGained);
    app.help_open = true;
    app.on_matrix(notice("!a"));
    assert_eq!(app.take_notices().0.len(), 1);
    app.help_open = false;
    // Logging out forgets what was waiting.
    app.shown_notices.clear();
    app.on_matrix(notice("!b"));
    app.reset_session();
    assert!(app.pending_notices.is_empty());
    app.on_matrix(rooms(&beta));
    assert!(app.rooms.is_empty());
    app.notify_mode = NotifyMode::Off;
    app.on_matrix(notice("!b"));
    assert!(app.pending_notices.is_empty());
}

#[test]
fn opening_a_room_ends_its_notice_cooldown_without_lifting_burst_limit() {
    use crate::matrix::Notice;
    use crate::notify::NotifyMode;

    let make_notice = |room: &str, body: &str| {
        MatrixEvent::Notice(Notice {
            room_id: room.into(),
            room: room.into(),
            sender: "bob".into(),
            body: body.into(),
            highlight: false,
            thread: None,
        })
    };

    // 1. Explicit `open_room` clears that room's `NOTICE_PER_ROOM` cooldown while
    // keeping other rooms' cooldowns intact.
    let (mut app, _terminal, _commands) = connected();
    app.notify_mode = NotifyMode::Terminal;
    app.on_matrix(make_notice("!b", "first"));
    app.on_matrix(make_notice("!c", "other first"));
    assert_eq!(app.take_notices().0.len(), 2);
    // Immediate repeat for `!b` is suppressed by `NOTICE_PER_ROOM`.
    app.on_matrix(make_notice("!b", "blocked"));
    assert!(app.take_notices().0.is_empty());
    // Opening `!b` and moving back to `!a` ends `!b`'s per-room cooldown, not `!c`'s.
    app.open_room(1);
    app.open_room(0);
    app.on_matrix(make_notice("!b", "after open"));
    app.on_matrix(make_notice("!c", "still cooled"));
    let shown = app.take_notices().0;
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].room_id, "!b");
    assert_eq!(shown[0].body, "after open");
    // Without opening `!b` again, the next immediate message is back on cooldown.
    app.on_matrix(make_notice("!b", "blocked again"));
    assert!(app.take_notices().0.is_empty());

    // 2. Initial auto-open in `apply_rooms` (e.g. a notice arriving before the first
    // room list on a fresh/takeover session) ends that room's cooldown; a later
    // `Rooms` update keeping the same room open does NOT clear cooldown.
    let (mut fresh, _fresh_terminal) = drawn();
    let (handle, _fresh_commands) = MatrixHandle::for_test();
    fresh.rooms.clear();
    fresh.matrix = Some(handle);
    fresh.sync = Some(SyncStatus::Synced);
    fresh.notify_mode = NotifyMode::Terminal;
    fresh.window_focused = false;
    fresh.on_matrix(make_notice("!a", "before room list"));
    assert_eq!(fresh.take_notices().0.len(), 1);
    let room_list = || {
        MatrixEvent::Rooms(vec![
            summary("!a", "Alpha", RoomCategory::Room, 0),
            summary("!b", "Beta", RoomCategory::Room, 0),
        ])
    };
    fresh.on_matrix(room_list());
    assert_eq!(fresh.open_room_id(), Some("!a"));
    fresh.on_matrix(make_notice("!a", "new after auto-open"));
    let shown = fresh.take_notices().0;
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].body, "new after auto-open");
    // Subsequent room-list updates with `!a` still open must keep `!a` on cooldown.
    fresh.on_matrix(room_list());
    fresh.on_matrix(make_notice("!a", "rate limited"));
    assert!(fresh.take_notices().0.is_empty());

    // 3. Regaining focus while viewing `open_room_at_main_bottom` clears cooldown;
    // regaining focus while covered (help open) does not.
    fresh.help_open = true;
    fresh.on_event(InputEvent::FocusGained);
    fresh.on_event(InputEvent::FocusLost);
    fresh.help_open = false;
    fresh.on_matrix(make_notice("!a", "still blocked after covered focus"));
    assert!(fresh.take_notices().0.is_empty());
    fresh.on_event(InputEvent::FocusGained);
    fresh.on_event(InputEvent::FocusLost);
    fresh.on_matrix(make_notice("!a", "after seeing room"));
    assert_eq!(fresh.take_notices().0.len(), 1);

    // 3b. L5: clicking a notification for the already-open room while window_focused
    // is true dismisses the covering overlay AND clears `!a`'s cooldown.
    fresh.on_event(InputEvent::FocusGained);
    fresh.help_open = true;
    fresh.on_matrix(make_notice("!a", "covered notice"));
    assert_eq!(fresh.take_notices().0.len(), 1);
    fresh.on_matrix(MatrixEvent::NoticeClicked {
        room_id: "!a".to_owned(),
        event: None,
    });
    assert!(!fresh.help_open);
    // Re-cover immediately: because clicking the notice cleared `!a`'s cooldown, the
    // next notice for `!a` is NOT suppressed.
    fresh.help_open = true;
    fresh.on_matrix(make_notice("!a", "after notice click"));
    assert_eq!(fresh.take_notices().0.len(), 1);
    fresh.help_open = false;

    // 4. Opening a room NEVER weakens the global `NOTICE_MOST`/`NOTICE_WINDOW` cap.
    app.shown_notices.clear();
    for n in 0..NOTICE_MOST {
        app.on_matrix(make_notice("!b", &format!("burst {n}")));
        assert_eq!(app.take_notices().0.len(), 1, "notice {n} within burst cap");
        app.open_room(1);
        app.open_room(0);
    }
    assert_eq!(app.shown_notices.len(), NOTICE_MOST);
    // Even after opening `!b` (and even in a brand-new room `!d`), the global burst
    // cap still holds.
    app.on_matrix(make_notice("!b", "over cap same room"));
    app.on_matrix(make_notice("!d", "over cap other room"));
    assert!(app.take_notices().0.is_empty());
}

#[test]
fn desktop_notification_icons_tile_fetch_upgrade_invite_and_logout_wipe() {
    use crate::images::Decoded;
    use crate::notify::{NotifyIcon, NotifyMode};
    use crate::shell::terminal::icon_cache::IconCache;

    let (mut app, _terminal, mut commands) = connected();
    let _ = drain(&mut commands);
    let temp_dir = std::env::temp_dir().join(format!(
        "matrix-rat-app-notify-icons-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&temp_dir);
    // The shell's: it writes the files of the icons the app resolved.
    let cache = IconCache::new(temp_dir.clone());
    app.notify_mode = NotifyMode::Desktop;

    let mut beta = summary("!b", "#beta", RoomCategory::Room, 0);
    beta.avatar = Some("mxc://example.org/beta".into());
    let mut invite = summary("!i", "InviteRoom", RoomCategory::Invite, 0);
    invite.avatar = Some("mxc://example.org/invite".into());
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 0),
        beta,
        invite,
    ]));
    let _ = drain(&mut commands);

    let make_notice = |room_id: &str, room: &str| {
        MatrixEvent::Notice(crate::matrix::Notice {
            room_id: room_id.into(),
            room: room.into(),
            sender: "ann".into(),
            body: "hello".into(),
            highlight: false,
            thread: None,
        })
    };

    // 1. Joined room without cached avatar: immediate Tile + background FetchAvatar.
    app.on_matrix(make_notice("!b", "#beta"));
    let ready = app.take_notices_with_icons();
    assert_eq!(
        (ready.items.len(), ready.mode, ready.preview),
        (1, NotifyMode::Desktop, true)
    );
    assert!(matches!(ready.items[0].1, NotifyIcon::Tile { ch: 'B', .. }));
    assert!(matches!(
        commands.try_recv(),
        Ok(MatrixCmd::FetchAvatar { url }) if url == "mxc://example.org/beta"
    ));
    assert!(drain(&mut commands).is_empty());
    let tile_path = cache.ensure_file(&ready.items[0].1, cache.epoch()).unwrap();
    assert!(tile_path.exists());

    // 2. Deliver avatar -> next notice uses the real Picture and writes PNG to cache.
    app.on_matrix(MatrixEvent::Avatar {
        url: "mxc://example.org/beta".into(),
        result: Ok(Decoded {
            pixels: std::sync::Arc::new(image::DynamicImage::new_rgba8(96, 96)),
            original: (96, 96),
            moves: false,
        }),
    });
    app.shown_notices.clear();
    app.on_matrix(make_notice("!b", "#beta"));
    let ready = app.take_notices_with_icons();
    assert_eq!(ready.items.len(), 1);
    assert!(matches!(
        &ready.items[0].1,
        NotifyIcon::Picture { key, .. } if key == "mxc://example.org/beta"
    ));
    let pic_path = cache.ensure_file(&ready.items[0].1, cache.epoch()).unwrap();
    assert!(pic_path.exists());

    // 3. Invitation room: never fetches avatar, uses letter tile only.
    app.shown_notices.clear();
    app.on_matrix(make_notice("!i", "InviteRoom"));
    let ready = app.take_notices_with_icons();
    assert_eq!(ready.items.len(), 1);
    assert!(matches!(ready.items[0].1, NotifyIcon::Tile { ch: 'I', .. }));
    assert!(drain(&mut commands).is_empty());

    // 4. Logout: the shell is asked to clear the icon files (which also invalidates
    // the old epoch, see the shell's test).
    let _ = app.take_os_requests();
    app.reset_session();
    assert_eq!(app.take_os_requests(), [OsRequest::ClearNoticeIcons]);
    cache.clear();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn hidden_preview_and_terminal_mode_skip_icon_fetch() {
    use crate::notify::{NotifyIcon, NotifyMode};

    let (mut app, _terminal, mut commands) = connected();
    let _ = drain(&mut commands);

    let mut beta = summary("!b", "Beta", RoomCategory::Room, 0);
    beta.avatar = Some("mxc://example.org/never-fetch".into());
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 0),
        beta,
    ]));
    let _ = drain(&mut commands);

    let make_notice = || {
        MatrixEvent::Notice(crate::matrix::Notice {
            room_id: "!b".into(),
            room: "Beta".into(),
            sender: "ann".into(),
            body: "secret".into(),
            highlight: false,
            thread: None,
        })
    };

    // Preview off in Desktop mode: Generic icon, no FetchAvatar.
    app.notify_mode = NotifyMode::Desktop;
    app.notification_preview = false;
    app.on_matrix(make_notice());
    let ready = app.take_notices_with_icons();
    assert_eq!(ready.items.len(), 1);
    assert!(matches!(ready.items[0].1, NotifyIcon::Generic));
    assert!(drain(&mut commands).is_empty());

    // Terminal mode even with preview on: Generic icon, no FetchAvatar.
    app.shown_notices.clear();
    app.notification_preview = true;
    app.notify_mode = NotifyMode::Terminal;
    app.on_matrix(make_notice());
    let ready = app.take_notices_with_icons();
    assert_eq!(ready.items.len(), 1);
    assert!(matches!(ready.items[0].1, NotifyIcon::Generic));
    assert!(drain(&mut commands).is_empty());

    // `auto` is what the probes said it is here: the terminal's, as above...
    app.shown_notices.clear();
    app.notify_mode = NotifyMode::Auto;
    app.notify_auto = NotifyMode::Terminal;
    app.on_matrix(make_notice());
    let ready = app.take_notices_with_icons();
    assert!(matches!(ready.items[0].1, NotifyIcon::Generic));
    assert!(drain(&mut commands).is_empty());
    // ...or the desktop's, whose notices show the room's picture: only now is it
    // asked for.
    app.shown_notices.clear();
    app.notify_auto = NotifyMode::Desktop;
    app.on_matrix(make_notice());
    let ready = app.take_notices_with_icons();
    assert!(matches!(ready.items[0].1, NotifyIcon::Tile { ch: 'B', .. }));
    assert!(matches!(
        commands.try_recv(),
        Ok(MatrixCmd::FetchAvatar { url }) if url == "mxc://example.org/never-fetch"
    ));
}

fn clicked(room_id: &str) -> MatrixEvent {
    MatrixEvent::NoticeClicked {
        room_id: room_id.into(),
        event: None,
    }
}

/// The window is raised by the event loop, asked by the app: in tests, which
/// may run inside a desktop that would obey, nothing is asked at all.
#[test]
fn a_clicked_notification_asks_for_the_window_to_come_to_the_front() {
    let (mut app, _commands) = with_worker();
    app.on_matrix(clicked("!b"));
    assert_eq!(app.take_os_requests(), []);
    app.notification_click_command = Some("raise-me".to_owned());
    app.on_matrix(clicked("!a"));
    let asked = app.take_os_requests();
    assert_eq!(asked, [OsRequest::RaiseWindow("raise-me".to_owned())]);
    // Nothing of the command in debug output.
    assert_eq!(format!("{asked:?}"), "[RaiseWindow]");
    // A room that is gone raises nothing.
    app.on_matrix(clicked("!gone"));
    assert_eq!(app.take_os_requests(), []);
}

#[test]
fn a_clicked_notification_opens_its_room_like_the_room_list_does() {
    let (mut app, mut commands) = with_worker();
    assert_eq!(clicked("!b").describe(), "NoticeClicked(!b)");
    // Something half written, and a message selected, in the open room.
    type_text(&mut app, "half a thought");
    app.on_matrix(clicked("!b"));
    assert_eq!(app.active, 1);
    assert_eq!(app.focus, Pane::Composer);
    // The draft stays with its room, in the store as well.
    assert_eq!(app.composer.text(), "");
    assert_eq!(app.rooms[0].draft, "half a thought");
    assert_eq!(
        commands_sent(&mut commands),
        [
            "Typing(!a, true)",
            "Typing(!a, false)",
            "SaveDraft(!a, 14 bytes)",
            "FetchMembers(!b)",
            "OpenRoom(!b)"
        ]
    );

    // What was only being looked at makes way: the palette, a menu, the help.
    app.perform(Action::OpenPalette);
    assert!(app.modal.is_some());
    app.on_matrix(clicked("!a"));
    assert!(app.modal.is_none());
    assert_eq!(app.active, 0);
    assert_eq!(app.composer.text(), "half a thought");
    commands_sent(&mut commands);
    app.perform(Action::ToggleHelp);
    app.on_matrix(clicked("!b"));
    assert!(!app.help_open);
    assert_eq!(app.active, 1);
    // A search across rooms is ended properly.
    app.perform(Action::SearchEverywhere);
    commands_sent(&mut commands);
    app.on_matrix(clicked("!a"));
    assert!(app.modal.is_none());
    assert!(commands_sent(&mut commands).contains(&"CancelSearch".to_owned()));

    // A room that a space hides is shown in the list as well.
    app.on_matrix(MatrixEvent::Spaces(vec![crate::matrix::SpaceSummary {
        id: "!s".into(),
        name: "Space".into(),
        level: 0,
        rooms: vec!["!a".into()],
        ..Default::default()
    }]));
    app.select_space(Some(0));
    assert!(app.space.is_some());
    app.on_matrix(clicked("!b"));
    assert_eq!(app.active, 1);
    assert!(app.space.is_none());
    assert_eq!(app.cursor_room(), Some(1));
}

#[test]
fn a_click_for_the_open_room_or_a_room_that_is_gone_changes_nothing() {
    let (mut app, mut commands) = with_worker();
    // The open room: the place in the messages, a selection and a thread stay.
    app.perform(Action::Focus(Pane::Timeline));
    app.timeline.scroll = 3;
    let selected = app.timeline.selected;
    assert!(selected.is_some());
    let generation = app.generation;
    app.on_matrix(clicked("!a"));
    assert_eq!(
        (app.active, app.focus, app.timeline.scroll),
        (0, Pane::Timeline, 3)
    );
    assert_eq!(app.timeline.selected, selected);
    assert_eq!(app.generation, generation);
    app.perform(Action::OpenThread);
    assert!(app.thread_open());
    commands_sent(&mut commands);
    app.on_matrix(clicked("!a"));
    assert!(app.thread_open());
    assert_eq!(commands_sent(&mut commands), Vec::<String>::new());

    // A room that has left the list since (or never was in it): nothing, and a
    // popup that is open stays.
    app.perform(Action::OpenPalette);
    app.on_matrix(clicked("!gone"));
    assert!(matches!(app.modal, Some(Modal::Palette(_))));
    assert_eq!(app.active, 0);
    assert!(app.thread_open());
    assert_eq!(commands_sent(&mut commands), Vec::<String>::new());
}

#[test]
fn a_click_ends_a_jump_that_is_under_way_and_a_view_of_older_messages() {
    let slice = |generation: u64, room: &str| MatrixEvent::Timeline {
        room_id: room.into(),
        generation,
        messages: vec![Message {
            id: "old".into(),
            item: Some(ItemRef::Event("$old".into())),
            sender: "ann".into(),
            body: "long ago".into(),
            ..Message::default()
        }],
        reached_start: false,
        detached: Some(crate::matrix::DetachedTimeline {
            target_event: "$old".into(),
            thread_root: None,
            reached_end: false,
        }),
    };
    // The generation of the jump that was asked for last.
    let asked = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
        let mut found = None;
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::OpenEvent { generation, .. } = command {
                found = Some(generation);
            }
        }
        found.expect("no jump was asked for")
    };

    // A jump into the other room is on its way; the notification of the open
    // room is clicked. The jump is called off, and its late answer changes
    // nothing.
    let (mut app, mut commands) = with_worker();
    app.jump_to_event("!b".into(), "$old".into(), None);
    let jump = asked(&mut commands);
    app.on_matrix(clicked("!a"));
    assert_eq!(
        commands_sent(&mut commands),
        [format!("CancelOpenEvent(generation {jump})")]
    );
    app.on_matrix(slice(jump, "!b"));
    assert_eq!(app.active, 0);
    assert!(!app.timeline.detached);

    // The same with a click for another room: that room is opened, as from the
    // room list, and shows its newest messages.
    app.jump_to_event("!b".into(), "$old".into(), None);
    let jump = asked(&mut commands);
    app.on_matrix(clicked("!b"));
    assert_eq!(
        commands_sent(&mut commands),
        [
            format!("CancelOpenEvent(generation {jump})"),
            "FetchMembers(!b)".to_owned(),
            "OpenRoom(!b)".to_owned()
        ]
    );
    app.on_matrix(slice(jump, "!b"));
    assert!(!app.timeline.detached);
    assert!(app.messages().is_empty());

    // The view shows an older part of a room (a jump arrived). A click for
    // another room opens that one as usual.
    app.jump_to_event("!a".into(), "$old".into(), None);
    let jump = asked(&mut commands);
    app.on_matrix(slice(jump, "!a"));
    assert!(app.timeline.detached);
    assert_eq!(app.active, 0);
    commands_sent(&mut commands);
    app.on_matrix(clicked("!b"));
    assert_eq!(app.active, 1);
    assert!(!app.timeline.detached);
    assert_eq!(
        commands_sent(&mut commands),
        ["FetchMembers(!b)", "OpenRoom(!b)"]
    );
    // A click for the room itself goes back to its newest messages.
    app.jump_to_event("!b".into(), "$old".into(), None);
    let jump = asked(&mut commands);
    app.on_matrix(slice(jump, "!b"));
    assert!(app.timeline.detached);
    commands_sent(&mut commands);
    app.on_matrix(clicked("!b"));
    assert!(!app.timeline.detached);
    assert_eq!(commands_sent(&mut commands), ["OpenRoom(!b)"]);
}

#[test]
fn a_click_is_ignored_while_a_question_has_to_be_answered() {
    // The recovery key is asked for.
    let (mut app, mut commands) = with_worker();
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    app.on_matrix(clicked("!b"));
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    assert_eq!(app.active, 0);
    // A device verification is under way.
    app.modal = Some(Modal::Verify(crate::verify::VerifyPopup::flow()));
    app.on_matrix(clicked("!b"));
    assert!(matches!(app.modal, Some(Modal::Verify(_))));
    assert_eq!(app.active, 0);
    assert_eq!(commands_sent(&mut commands), Vec::<String>::new());

    // The session ended and the login form is up; the rooms of the old session
    // are not gone into, and neither are those of the next one before it is in.
    let (mut app, mut commands) = with_worker();
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(matches!(app.modal, Some(Modal::Login(_))));
    app.on_matrix(clicked("!b"));
    assert!(matches!(app.modal, Some(Modal::Login(_))));
    app.modal = None;
    app.on_matrix(clicked("!b"));
    assert_eq!(commands_sent(&mut commands), Vec::<String>::new());
}
