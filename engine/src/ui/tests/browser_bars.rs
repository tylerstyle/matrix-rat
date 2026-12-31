//! The bars at the top and at the bottom in the browser, on a phone and on a monitor: what goes on
//! is shown in them, in which order, and what a tap on it does. The terminal's bars stay as they
//! are.

use super::*;

#[test]
fn browser_bars_phone_monitor_interactions_and_snapshots() {
    use std::time::Duration;

    use crate::app::{AudioView, OsRequest, UpdateBanner};
    use crate::audio::record::RecordControl;
    use crate::audio::{Control, PlayerEvent, PlayerUpdate, Reported};
    use crate::input::{MouseButton, MouseEvent, MouseEventKind};
    use crate::matrix::SyncStatus;
    use crate::modal::{Modal, Setting, SettingsMenu};
    use crate::model::{Message, Room, RoomKind, SendState};
    use crate::platform::Platform;
    use crate::ui::hit::{Button, HitId};

    let click = |app: &mut App, col: u16, row: u16| {
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }));
    };
    let click_hit = |app: &mut App, hit: HitId| {
        let rect = app
            .hits
            .rect_of(hit)
            .unwrap_or_else(|| panic!("missing hit {hit:?}"));
        click(app, rect.x, rect.y);
    };

    // 1. Phone layout (36, 41, 60 wide): centered activity items, no sync dot or F-keys,
    //    "‹ Rooms" at top, blank 1-row bar when synced and idle.
    let mut phone = App::demo();
    phone.set_platform(Platform::Browser);
    phone.set_key_bar(true);
    phone.sync = Some(SyncStatus::Synced);
    // Add a second mentioned room and an uploading message.
    let mut ops = Room::new("ops", "ops", RoomKind::Room);
    ops.unread = 2;
    ops.mention = true;
    ops.mentions = 1;
    ops.messages.push(Message {
        id: "up-1".into(),
        sender: "you".into(),
        own: true,
        state: SendState::Sending,
        upload: Some((40, 100)),
        ..Message::default()
    });
    phone.rooms.push(ops);
    // A voice message plays in the page, 12 s into its 45 (as its element said).
    let sound =
        phone.play_test_sound_in_browser(true, Duration::from_secs(12), Duration::from_secs(45));
    let _rec_rx = phone.start_test_recording(Duration::from_secs(7));

    for width in [36u16, 41, 60] {
        phone.sidebar.hidden = width >= 60;
        let view = render(&mut phone, width, 23);
        let lines: Vec<&str> = view.lines().collect();
        let top_line = lines[0];
        let bot_line = lines[lines.len() - 1];
        assert!(
            top_line.contains("‹ Rooms") && !top_line.contains("☰ Rooms"),
            "top at {width}:\n{view}"
        );
        assert!(
            !bot_line.contains("demo data")
                && !bot_line.contains("synced")
                && !bot_line.contains("Ctrl-P")
                && !bot_line.contains("F1")
                && !bot_line.contains("F2")
                && !bot_line.contains("F3")
                && !bot_line.contains("☰"),
            "bot at {width}:\n{view}"
        );
        assert!(
            bot_line.contains("● 0:07") && bot_line.contains("▶ 0:12"),
            "active recording + playback at {width}:\n{view}"
        );
        if width >= 41 {
            assert!(
                bot_line.contains("⬆ 40%") && bot_line.contains("@2"),
                "upload + mentions at {width}:\n{view}"
            );
        }
        insta::assert_snapshot!(format!("browser_phone_active_{width}"), view);
    }

    // Phone offline + centered update banner + blank synced row keeps height 1.
    let mut phone_off = App::demo();
    phone_off.set_platform(Platform::Browser);
    phone_off.set_key_bar(true);
    phone_off.sync = Some(SyncStatus::Offline);
    let off_view = render(&mut phone_off, 41, 23);
    let off_bot = off_view.lines().last().unwrap();
    assert!(off_bot.contains("offline") && !off_bot.contains('○'));
    insta::assert_snapshot!("browser_phone_offline_41", off_view);

    phone_off.set_update_banner(UpdateBanner::Offer);
    let upd_view = render(&mut phone_off, 41, 23);
    assert!(
        upd_view
            .lines()
            .last()
            .unwrap()
            .contains("Update available")
    );
    assert!(upd_view.lines().last().unwrap().contains("Reload"));
    insta::assert_snapshot!("browser_phone_update_41", upd_view);

    // Idle synced phone: blank 1-row bottom bar.
    let mut phone_idle = App::demo();
    phone_idle.set_platform(Platform::Browser);
    phone_idle.set_key_bar(true);
    phone_idle.sync = Some(SyncStatus::Synced);
    for room in &mut phone_idle.rooms {
        room.mention = false;
        room.mentions = 0;
    }
    let idle_view = render(&mut phone_idle, 41, 23);
    assert_eq!(super::status::height(&phone_idle, 41, 23), 1);
    assert_eq!(
        idle_view.lines().last().unwrap().trim_matches(['"', ' ']),
        ""
    );

    // 2. Monitor layout (100 and 140 wide): idle synced has blank left + 4 fixed right buttons;
    //    active shows long forms and shortens cleanly as items accumulate.
    let mut mon_idle = App::demo();
    mon_idle.set_platform(Platform::Browser);
    mon_idle.sync = Some(SyncStatus::Synced);
    for room in &mut mon_idle.rooms {
        room.mention = false;
        room.mentions = 0;
    }
    for width in [100u16, 140] {
        let v = render(&mut mon_idle, width, 30);
        let bot = v.lines().last().unwrap();
        assert!(
            bot.contains("Ctrl-P commands")
                && bot.contains("F1 help")
                && bot.contains("F2 settings")
                && bot.contains("F3 rat-dark"),
            "right buttons at {width}:\n{v}"
        );
        assert!(
            !bot.contains("● synced") && !bot.contains("demo data") && !bot.contains("Enter send"),
            "monitor idle left must be blank at {width}:\n{v}"
        );
        insta::assert_snapshot!(format!("browser_monitor_idle_{width}"), v);
    }

    let mut mon_active = phone;
    mon_active.sidebar.hidden = false;
    mon_active.set_key_bar(false);
    let mut mon_rec_rx = mon_active.start_test_recording(Duration::from_secs(7));
    let v140 = render(&mut mon_active, 140, 30);
    let bot140 = v140.lines().last().unwrap();
    assert!(bot140.contains("@2 in 2 rooms") && bot140.contains("▶ voice 0:12 / 0:45"));
    assert!(bot140.contains("● 0:07") && bot140.contains("⬆ 40%"));
    // Monitor uses the same urgency order as phone: recording, playback, upload, mentions.
    let p_rec = bot140.find("● 0:07").unwrap();
    let p_play = bot140.find("▶ voice 0:12 / 0:45").unwrap();
    let p_up = bot140.find("⬆ 40%").unwrap();
    let p_men = bot140.find("@2 in 2 rooms").unwrap();
    assert!(
        p_rec < p_play && p_play < p_up && p_up < p_men,
        "monitor order mismatch: {bot140}"
    );
    insta::assert_snapshot!("browser_monitor_active_140", v140);

    let v100 = render(&mut mon_active, 100, 30);
    let bot100 = v100.lines().last().unwrap();
    assert!(bot100.contains("Ctrl-P commands") && bot100.contains("F3 rat-dark"));
    assert!(bot100.contains("● 0:07") && bot100.contains("⬆ 40%"));
    insta::assert_snapshot!("browser_monitor_active_100", v100);

    // 2b. Phone & monitor hit-target expansion: min 5 cells, centred, no overlap, row-clamped.
    let mut hit_app = App::demo();
    hit_app.set_platform(Platform::Browser);
    hit_app.set_key_bar(true);
    hit_app.sync = Some(SyncStatus::Synced);
    let mut ops_hit = Room::new("ops", "ops", RoomKind::Room);
    ops_hit.unread = 1;
    ops_hit.mention = true;
    ops_hit.mentions = 1;
    hit_app.rooms.push(ops_hit);
    let solo_view = render(&mut hit_app, 41, 23);
    let solo_bot = solo_view.lines().last().unwrap().trim_matches('"');
    let at_col = solo_bot.find("@2").expect("@2 on phone bottom row") as u16;
    let solo_rect = hit_app
        .hits
        .rect_of(HitId::StatusMentions)
        .expect("StatusMentions hit rect");
    assert!(
        solo_rect.width >= 5,
        "solo @2 hit rect too narrow: {solo_rect:?}"
    );
    // Centred on [at_col, at_col + 2): includes 2 cells right of "@2"'s text.
    assert_eq!(solo_rect.x + solo_rect.width / 2, at_col + 1);
    assert_eq!(
        hit_app.hits.at(at_col + 3, 22),
        Some(HitId::StatusMentions),
        "2 cells right of @2 text must hit StatusMentions (rect={solo_rect:?}, at_col={at_col})"
    );

    // Two adjacent short items on phone (`@2` and `1 due`): non-overlapping hit rects.
    hit_app
        .bookmarks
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
    let _ = render(&mut hit_app, 41, 23);
    let men_rect = hit_app
        .hits
        .rect_of(HitId::StatusMentions)
        .expect("mentions hit rect");
    let rem_rect = hit_app
        .hits
        .rect_of(HitId::ReminderDue)
        .expect("reminder hit rect");
    assert!(men_rect.width >= 5 && rem_rect.width >= 5);
    assert!(
        men_rect.right() <= rem_rect.x,
        "adjacent hit rects must not overlap: {men_rect:?} vs {rem_rect:?}"
    );

    // Item flush with left row edge on monitor stays clamped to row bounds (x = 0) and
    // never intrudes on the right-hand buttons.
    let mut edge_mon = App::demo();
    edge_mon.set_platform(Platform::Browser);
    edge_mon.sync = Some(SyncStatus::Synced);
    let _ = render(&mut edge_mon, 100, 30);
    let mon_men = edge_mon
        .hits
        .rect_of(HitId::StatusMentions)
        .expect("monitor mentions hit rect");
    let mon_pal = edge_mon
        .hits
        .rect_of(HitId::Button(Button::Palette))
        .expect("monitor palette hit rect");
    assert_eq!(mon_men.x, 0, "first monitor item clamps cleanly at x=0");
    assert!(mon_men.right() <= mon_pal.x);

    // Monitor offline / connecting.
    mon_idle.sync = Some(SyncStatus::Offline);
    assert!(
        render(&mut mon_idle, 100, 30)
            .lines()
            .last()
            .unwrap()
            .contains("○ offline")
    );
    mon_idle.sync = Some(SyncStatus::Connecting);
    assert!(
        render(&mut mon_idle, 100, 30)
            .lines()
            .last()
            .unwrap()
            .contains("◌ connecting…")
    );

    // 3. Click/tap interactions: StatusPlayback, StatusRecording, StatusUpload,
    //    StatusMentions cycling, ‹ Rooms, and Button::Palette.
    let _ = render(&mut mon_active, 140, 30);
    let _ = mon_active.take_os_requests();
    click_hit(&mut mon_active, HitId::StatusPlayback);
    // The tap goes to the page's element (through the sound's control channel), which
    // then says it paused.
    assert_eq!(
        mon_active.take_os_requests(),
        [OsRequest::AudioControl {
            id: sound,
            control: Control::TogglePause,
        }]
    );
    mon_active.on_audio(PlayerUpdate {
        id: sound,
        event: PlayerEvent::State(Reported {
            position: Some(Duration::from_secs(12)),
            paused: true,
            length: Some(Duration::from_secs(45)),
        }),
    });
    assert_eq!(
        mon_active.playback_bar().unwrap().view,
        AudioView::Playing {
            position: Duration::from_secs(12),
            length: Some(Duration::from_secs(45)),
            paused: true,
        }
    );
    assert!(
        render(&mut mon_active, 140, 30)
            .lines()
            .last()
            .unwrap()
            .contains("‖ voice 0:12 / 0:45")
    );
    click_hit(&mut mon_active, HitId::StatusRecording);
    assert_eq!(mon_rec_rx.try_recv().ok(), Some(RecordControl::Stop));

    // StatusUpload jumps to the uploading room (`ops`).
    let ops_idx = mon_active.rooms.iter().position(|r| r.id == "ops").unwrap();
    assert_ne!(mon_active.open_index(), Some(ops_idx));
    click_hit(&mut mon_active, HitId::StatusUpload);
    assert_eq!(mon_active.open_index(), Some(ops_idx));

    // StatusMentions cycles through multiple mentioned rooms even if server restores counts.
    let mut cyc = App::demo();
    cyc.set_platform(Platform::Browser);
    cyc.set_key_bar(true);
    let mut ops2 = Room::new("ops", "ops", RoomKind::Room);
    ops2.unread = 1;
    ops2.mention = true;
    ops2.mentions = 2;
    cyc.rooms.push(ops2);
    let design_idx = cyc.rooms.iter().position(|r| r.id == "design").unwrap();
    let ops2_idx = cyc.rooms.iter().position(|r| r.id == "ops").unwrap();
    let _ = render(&mut cyc, 41, 23);
    click_hit(&mut cyc, HitId::StatusMentions);
    assert_eq!(cyc.open_index(), Some(design_idx));
    // Simulate server re-sending stale mention count on design while still open.
    cyc.rooms[design_idx].mention = true;
    cyc.rooms[design_idx].mentions = 1;
    let _ = render(&mut cyc, 41, 23);
    click_hit(&mut cyc, HitId::StatusMentions);
    assert_eq!(cyc.open_index(), Some(ops2_idx));

    // ‹ Rooms opens room list, Button::Palette opens Command palette.
    click_hit(&mut cyc, HitId::Do(Action::CloseChat));
    assert!(cyc.open_index().is_none());
    assert_eq!(cyc.focus, Pane::Sidebar);

    let _ = render(&mut mon_idle, 100, 30);
    click_hit(&mut mon_idle, HitId::Button(Button::Palette));
    assert!(matches!(mon_idle.modal, Some(Modal::Palette(_))));

    // 4. Browser Settings "Connection" row: all 6 states, read-only, absent on Terminal.
    let mut set_app = App::demo();
    set_app.set_platform(Platform::Browser);
    set_app.modal = Some(Modal::Settings(SettingsMenu::select_on(
        Setting::Connection,
        false,
        Platform::Browser,
    )));
    for (sync, expected) in [
        (None, "● demo data"),
        (Some(SyncStatus::Synced), "● synced"),
        (Some(SyncStatus::Connecting), "◌ connecting…"),
        (Some(SyncStatus::NoAnswer), "○ no answer"),
        (Some(SyncStatus::Offline), "○ offline"),
        (Some(SyncStatus::Stopped), "○ stopped"),
        (Some(SyncStatus::Error("err".into())), "✕ sync error"),
    ] {
        set_app.sync = sync;
        let screen = render(&mut set_app, 90, 50);
        assert!(
            screen.contains("Connection") && screen.contains(expected),
            "missing {expected} in:\n{screen}"
        );
    }
    set_app.sync = Some(SyncStatus::Synced);
    insta::assert_snapshot!("browser_settings_connection", render(&mut set_app, 90, 44));

    // Terminal keeps its original status bar and rooms bar untouched.
    let mut term = App::demo();
    term.set_platform(Platform::Terminal);
    let term_view = render(&mut term, 100, 30);
    let term_bot = term_view.lines().last().unwrap();
    assert!(
        term_bot.contains("● demo data")
            && term_bot.contains("Ctrl-P palette")
            && !term_bot.contains("Ctrl-P commands"),
        "{term_view}"
    );
}
