use super::*;
use crate::engine::Platform;
use crate::model::{Message, Room, RoomKind, SendState};
use std::time::Duration;

/// The Restart pill of a stopped connection was not counted, so that the end of what
/// stood after it was cut; and what did not fit took the place of the pill. The gap after
/// a reminder was not counted either, without which it is not drawn.
#[test]
fn the_status_line_says_all_of_it_whole_and_keeps_restart_of_a_stopped_connection() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    type Case = (&'static str, fn(&mut App), &'static str, Option<HitId>);
    let cases: [Case; 4] = [
        ("nothing else", |_| {}, "", None),
        (
            "do not disturb",
            |app| app.do_not_disturb = true,
            "do not disturb",
            None,
        ),
        (
            "a reminder",
            |app| {
                app.bookmarks
                    .store
                    .add(crate::saved::SavedItem {
                        room_id: "rust".into(),
                        event_id: "$e1".into(),
                        thread: None,
                        saved_at: 0,
                        remind_at: Some(0),
                        done: false,
                    })
                    .unwrap();
            },
            "1 ",
            Some(HitId::ReminderDue),
        ),
        (
            "encryption",
            |app| {
                app.verify.security = Some(crate::matrix::Security {
                    identity: crate::matrix::Identity::Missing,
                    device: crate::matrix::DeviceTrust::Unverified,
                    ..Default::default()
                });
            },
            "encryption",
            Some(HitId::Do(Action::StartVerification)),
        ),
    ];
    let mut wrong = Vec::new();
    for (name, set, words, hit) in cases {
        for width in 24..=110u16 {
            for (stopped, height) in [(true, 4), (true, 24), (false, 24)] {
                let mut app = App::demo();
                if stopped {
                    app.on_worker_crashed(false);
                    app.toast = None;
                }
                set(&mut app);
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal
                    .draw(|frame| crate::ui::draw(frame, &mut app))
                    .unwrap();
                let buffer = terminal.backend().buffer();
                let rows = super::height(&app, width, height);
                let lines: Vec<String> = (height - rows..height)
                    .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
                    .collect();
                let restart = lines[0].contains("✕")
                    && lines[0].contains(RESTART_PILL)
                    && app.hits.rect_of(HitId::WorkerRestart).is_some();
                // In a window this low there is one row, and Restart comes first.
                let whole = height < 5
                    || lines.iter().any(|line| line.contains(words))
                        && hit.is_none_or(|hit| app.hits.rect_of(hit).is_some());
                let blank = lines.iter().any(|line| line.trim().is_empty());
                if restart != stopped || !whole || blank {
                    wrong.push(format!("{name}, {width}x{height}: {lines:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn packed_item_hit_rects_centres_single_short_item() {
    // "@2" alone centred at 41 wide sits at columns [19, 21).
    let rects = packed_item_hit_rects(&[(19, 2)], 0, 41);
    let (hx, hw) = rects[0].expect("hit rect");
    assert!(
        hw >= MIN_ACTIVITY_HIT_W,
        "width {hw} < {MIN_ACTIVITY_HIT_W}"
    );
    assert_eq!((hx, hw), (17, 6));
    // Centred on [19, 21): 2 cells left and 2 cells right of text.
    assert_eq!(hx + hw / 2, 20);
    assert!(hx <= 19 && hx + hw >= 21);
}

#[test]
fn packed_item_hit_rects_splits_gaps_without_overlap() {
    // Two adjacent short items separated by a 2-cell gap: [16, 18) and [20, 22).
    let rects = packed_item_hit_rects(&[(16, 2), (20, 2)], 0, 41);
    let (x0, w0) = rects[0].unwrap();
    let (x1, w1) = rects[1].unwrap();
    assert_eq!((x0, w0), (14, 5));
    assert_eq!((x1, w1), (19, 5));
    assert!(x0 + w0 <= x1, "adjacent rects must not overlap");

    // Three adjacent short items: middle item cannot exceed gap midpoints.
    let three = packed_item_hit_rects(&[(10, 2), (14, 2), (18, 2)], 0, 41);
    let (a0, aw0) = three[0].unwrap();
    let (a1, aw1) = three[1].unwrap();
    let (a2, aw2) = three[2].unwrap();
    assert_eq!((a0, aw0), (8, 5));
    assert_eq!((a1, aw1), (13, 4));
    assert_eq!((a2, aw2), (17, 5));
    assert!(a0 + aw0 <= a1 && a1 + aw1 <= a2);
}

#[test]
fn packed_item_hit_rects_clamps_to_row_edges() {
    // Item flush with left edge.
    let left = packed_item_hit_rects(&[(0, 2)], 0, 41);
    assert_eq!(left[0], Some((0, 5)));

    // Item flush with right edge.
    let right = packed_item_hit_rects(&[(39, 2)], 0, 41);
    assert_eq!(right[0], Some((36, 5)));

    // Row narrower than MIN_ACTIVITY_HIT_W clamps to the row.
    let tiny = packed_item_hit_rects(&[(2, 2)], 2, 5);
    assert_eq!(tiny[0], Some((2, 3)));

    // Monitor left area capped before right-side buttons (row_right = 20).
    let mon = packed_item_hit_rects(&[(1, 2), (18, 2)], 0, 20);
    let (m0x, m0w) = mon[0].unwrap();
    let (m1x, m1w) = mon[1].unwrap();
    assert!(m0x == 0 && m0x + m0w <= m1x && m1x + m1w == 20);
}

#[test]
fn browser_phone_and_monitor_items_share_urgency_order() {
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.sync = Some(SyncStatus::Offline);
    let _rec_rx = app.start_test_recording(Duration::from_secs(7));
    app.play_test_sound_in_browser(true, Duration::from_secs(12), Duration::from_secs(45));
    let mut ops = Room::new("ops", "ops", RoomKind::Room);
    ops.unread = 1;
    ops.mention = true;
    ops.mentions = 1;
    let up = Message {
        id: "u1".into(),
        sender: "you".into(),
        body: "pic.png".into(),
        time: "10:00".into(),
        own: true,
        state: SendState::Sending,
        upload: Some((40, 100)),
        ..Message::default()
    };
    ops.messages.push(up);
    app.rooms.push(ops);
    app.bookmarks
        .store
        .add(crate::saved::SavedItem {
            room_id: "rust".into(),
            event_id: "$e1".into(),
            thread: None,
            saved_at: 0,
            remind_at: Some(0),
            done: false,
        })
        .unwrap();
    app.do_not_disturb = true;
    app.page_note = Some("note");
    app.verify.security = Some(crate::matrix::Security {
        identity: crate::matrix::Identity::Present,
        device: crate::matrix::DeviceTrust::Unverified,
        ..Default::default()
    });

    let phone_items = browser_phone_items(&app);
    let monitor_items = browser_monitor_items(&app);
    assert_eq!(phone_items.len(), 10);
    assert_eq!(monitor_items.len(), 10);
    let phone_hits: Vec<Option<HitId>> = phone_items.iter().map(|i| i.hit).collect();
    let monitor_hits: Vec<Option<HitId>> = monitor_items.iter().map(|i| i.hit).collect();
    assert_eq!(phone_hits, monitor_hits);
    assert_eq!(
        phone_hits,
        vec![
            None,                         // connection
            Some(HitId::StatusRecording), // recording
            Some(HitId::StatusPlayback),  // playback
            Some(HitId::AudioSpeed),      // playback speed
            Some(HitId::StatusUpload),    // upload
            Some(HitId::StatusMentions),  // mentions
            Some(HitId::ReminderDue),     // due reminders
            None,                         // DND
            None,                         // page note
            Some(HitId::Do(Action::StartVerification)),
        ]
    );

    // Adding a validated crash note appends it in shared urgency order in both views.
    let note = crate::crash::format_note(
        Platform::Browser,
        crate::crash::CrashPart::WebShell,
        Some("1.7.0+717c556"),
        Some("wasm32-unknown-unknown"),
        Some("web/src/shell.rs"),
        Some(42),
        Some(1_797_430_925),
    );
    app.set_crash_note(Some(note));
    let phone_with = browser_phone_items(&app);
    let monitor_with = browser_monitor_items(&app);
    assert_eq!(phone_with.len(), 11);
    assert_eq!(monitor_with.len(), 11);
    assert_eq!(phone_with[10].hit, Some(HitId::CrashNoteView));
    assert_eq!(monitor_with[10].hit, Some(HitId::CrashNoteView));

    // A session that could not be saved takes the note's place and keeps the crash
    // item in both views.
    app.session_unsaved = true;
    for items in [browser_phone_items(&app), browser_monitor_items(&app)] {
        assert_eq!(items.len(), 11);
        assert_eq!(
            items[8].short,
            vec![("session not saved: trying again".to_owned(), Role::Banner)]
        );
        assert_eq!(items[10].hit, Some(HitId::CrashNoteView));
    }
}
