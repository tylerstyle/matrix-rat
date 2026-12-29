use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::app::question::About;
use crate::matrix::{RoomDetails, RoomMember};
use crate::modal::Modal;
use crate::person::{Own, Person};

/// However few rows the list of roles has: whoever is asked whether to give up the last
/// admin reads the whole of the role they choose.
#[test]
fn the_last_admin_is_asked_beside_the_whole_of_the_role_they_choose() {
    const WIDTH: u16 = 30;
    let me = RoomMember {
        user_id: "@alice:example.org".into(),
        name: "Alice".into(),
        power_level: 100,
        own: true,
        ..RoomMember::default()
    };
    let own = Own {
        creator: true,
        level: 100,
        admins: 1,
    };
    let mut chooser = RoleChooser::new(&Person::from_member(&me, true), own);
    for (label, chosen) in [("Guard", 1), ("Guard of the house and all its rooms", 2)] {
        chooser.options = vec![(100, "Admin"), (50, label), (0, "Member")];
        chooser.selected = 1;
        let lines = role_lines(&chooser, WIDTH.into());
        let own: Vec<&String> = lines
            .iter()
            .filter(|it| it.0 == 1)
            .map(|it| &it.1)
            .collect();
        assert_eq!(own.len(), chosen);
        let mut asked = Vec::new();
        for rows in 0..=8 {
            let mut app = App::demo();
            let mut info =
                InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
            info.on_top = OnTop::Roles(chooser.clone());
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            app.set_window_asks(Some(About::LastAdmin {
                user_id: me.user_id.clone(),
                level: 50,
            }));
            let mut terminal = Terminal::new(TestBackend::new(WIDTH, 10)).unwrap();
            let theme = app.theme.clone();
            let mut list = chooser.clone();
            let hit = HitId::UserInfoRoleOption;
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    let question = RoleQuestion::open(&app, WIDTH.into());
                    let rows = RoleRows::new(&list, WIDTH.into(), rows, question.as_ref());
                    draw_role_chooser(frame, &mut app, &theme, area, rows, &mut list, hit);
                })
                .unwrap();
            app.question_frame_done();
            if app.question().is_none() {
                continue;
            }
            asked.push(rows);
            let text = terminal.backend().to_string();
            assert!(text.contains(last_admin(false)), "{rows}\n{text}");
            for line in &own {
                assert!(text.contains(line.as_str()), "{rows}\n{text}");
            }
        }
        assert_eq!(asked, (chosen + 1..=8).collect::<Vec<_>>(), "{label}");
    }
}

/// The name comes first, then the beginning of the ID, then which window it is: each as far as
/// the columns go, and never more of them than there are.
#[test]
fn a_title_names_somebody_in_any_number_of_columns() {
    let title = |name: &str, room: usize| title_naming("Room info", name, "@bob:example.org", room);
    for (name, room, expected) in [
        ("Bob", 80, "Room info · Bob (@bob:example.org)"),
        ("Bob", 34, "Room info · Bob (@bob:example.org)"),
        ("Bob", 33, "Room info · Bob (@bob:example.o…)"),
        ("Bob", 30, "Room info · Bob (@bob:exampl…)"),
        ("Bob", 29, "Bob (@bob:example.org)"),
        ("Bob", 18, "Bob (@bob:exampl…)"),
        ("Bob", 17, "Bob"),
        ("Bob", 2, "B…"),
        (
            "Bob of the seven rivers",
            30,
            "Bob of the sev… (@bob:exampl…)",
        ),
        ("Bob of the seven rivers", 20, "Bob of the seven ri…"),
        ("", 30, "Room info · @bob:example.org"),
        ("", 20, "@bob:example.org"),
        ("@bob:example.org", 80, "Room info · @bob:example.org"),
    ] {
        assert_eq!(title(name, room), expected, "{name:?} {room}");
    }
    for name in [
        "Bob",
        "",
        "日本語のとても長い名前です",
        "B\u{202e}ob\tof\nthe rats",
    ] {
        for room in 0..90 {
            let title = title(name, room);
            assert!(width(&title) <= room, "{name:?} {room}: {title}");
            assert!(!title.contains(['\u{202e}', '\n', '\t']), "{room}");
        }
    }
}

/// However many rows there are, and however long a role is: the question moves no role, and
/// it is there with all of its words beside the whole of the chosen one, or not at all.
#[test]
fn what_a_role_asks_moves_none_and_is_whole_or_not_there() {
    let who = RoomMember {
        user_id: "@bob:example.org".into(),
        name: "Bob".into(),
        ..RoomMember::default()
    };
    let own = Own {
        creator: false,
        level: 100,
        admins: 1,
    };
    let mut chooser = RoleChooser::new(&Person::from_member(&who, false), own);
    let mut seen = [0; 2];
    for label in [
        "Moderator",
        "Moderator of the house and all of its many rooms",
    ] {
        chooser.options = vec![(100, "Admin"), (50, label), (0, "Default")];
        for (selected, room, for_good) in (0..3)
            .flat_map(|it| (12..=80).map(move |room| (it, room)))
            .flat_map(|(it, room)| [false, true].map(|for_good| (it, room, for_good)))
        {
            chooser.selected = selected;
            let lines = role_lines(&chooser, room);
            let chosen = lines.iter().filter(|it| it.0 == selected).count();
            let question = RoleQuestion {
                lines: wrap_words(&raise_words(100, for_good, false), room),
                is_heading: false,
            };
            let words = question.lines.len();
            for most in 0..=12 {
                let at = format!("{label} {selected}, {room} columns, {most} rows, {words}");
                let quiet = RoleRows::new(&chooser, room, most, None);
                let asks = RoleRows::new(&chooser, room, most, Some(&question));
                assert!(quiet.all() <= most, "{at}: {quiet:?}");
                assert!(asks.all() <= most + 1, "{at}: {asks:?}");
                assert_eq!(asks.options, quiet.options, "{at}");
                let has_room = quiet.options >= chosen && quiet.options + words <= most + 1;
                assert_eq!(asks.asked, if has_room { words } else { 0 }, "{at}");
                if !has_room {
                    assert_eq!(asks, quiet, "{at}");
                }
                seen[usize::from(has_room)] += 1;
            }
        }
    }
    assert!(seen.iter().all(|it| *it > 100), "{seen:?}");
}

/// A newline or a tab in a hint ends a word as a space does, and no blank line and no
/// orphan comes of it.
#[test]
fn a_hint_is_wrapped_at_its_words_whatever_stands_between_them() {
    assert_eq!(
        wrap_words("one\ttwo\nthree  four", 9),
        ["one two", "three", "four"]
    );
    assert_eq!(
        wrap_words("\n one\ttwo\r\n\nthree four\n", 40),
        ["one two three four"]
    );
    // What is wider than a line by itself is split, and what follows goes on its last.
    assert_eq!(
        wrap_words("ab abcdefghij\nc", 4),
        ["ab", "abcd", "efgh", "ij c"]
    );
    assert_eq!(wrap_words("", 9), [""]);
    assert_eq!(wrap_words("\t\n ", 9), [""]);
}

#[test]
fn a_join_request_still_partly_in_sight_is_brought_back_by_a_resize() {
    let mut app = App::demo();
    let mut info = InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
    let mut details = full_settings_details();
    details.knock_requests = (0..30)
        .map(|i| RoomKnockRequest {
            user_id: format!("@k{i:02}:example.org"),
            name: format!("K{i:02}"),
            reason: Some("Let me in, please. ".repeat(20)),
            acceptable: true,
            declinable: true,
            bannable: true,
        })
        .collect();
    info.details = Some(details);
    info.selected = info
        .rows()
        .iter()
        .position(|r| matches!(r, InfoRow::KnockRequest(5)))
        .expect("knock row");
    info.reveal = true;
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    let draw = |app: &mut App, height| {
        let mut terminal = Terminal::new(TestBackend::new(80, height)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    };
    let popup = |app: &mut App| match &mut app.modal {
        Some(Modal::RoomInfo(info)) => (info.line, info.scroll),
        _ => panic!("closed"),
    };
    draw(&mut app, 24);
    let (first, last) = popup(&mut app).0.expect("drawn");
    assert!(last > first);
    // Scrolled by the wheel: its first line has left, the others are still there.
    if let Some(Modal::RoomInfo(info)) = &mut app.modal {
        info.scroll = first + 1;
    }
    draw(&mut app, 24);
    assert_eq!(popup(&mut app).1, first + 1);
    draw(&mut app, 30);
    assert!(popup(&mut app).1 <= first);
}

/// Two names at most, and every other condition counted.
#[test]
fn the_spaces_of_a_join_rule_fit_one_line_and_none_is_left_out_unsaid() {
    let line = |names: &[Option<&str>], others| {
        allowed_spaces(&RoomAllow {
            spaces: names
                .iter()
                .enumerate()
                .map(|(n, name)| crate::matrix::AllowedSpace {
                    id: format!("!hidden{n}:example.org"),
                    name: name.map(str::to_owned),
                })
                .collect(),
            others,
            locked: None,
        })
        .map(|(names, more)| format!("{names}{more}"))
    };
    assert_eq!(line(&[], 0), None);
    assert_eq!(line(&[], 1).as_deref(), Some("1 other condition"));
    assert_eq!(line(&[], 3).as_deref(), Some("3 other conditions"));
    assert_eq!(line(&[Some("A")], 0).as_deref(), Some("A"));
    assert_eq!(
        line(&[Some("A"), None], 0).as_deref(),
        Some("A, a space you are not in")
    );
    assert_eq!(
        line(&[None, None], 0).as_deref(),
        Some("a space you are not in (+1)")
    );
    assert_eq!(
        line(&[Some("A"), Some("B"), Some("C")], 2).as_deref(),
        Some("A, B (+3)")
    );
}

/// A question that is open can be read, on the last rows or right above its own row,
/// which is in sight to be pressed again. It is withdrawn only where neither place has
/// the rows for it.
#[test]
fn a_question_can_be_read_beside_its_row_at_every_size() {
    const WIDEST: u16 = 48;
    const HIGHEST: u16 = 8;
    let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
    let backend = TestBackend::new(WIDEST, HIGHEST);
    let mut terminal = Terminal::new(backend).unwrap();
    for prompt in [
        "Click again to start one, Esc to stay · no chat with Bob yet; they get an invitation",
        "Del again to remove, Esc to keep · Bob will be out of the room",
        "Confirm unignore, Esc to stay · Bob's messages will show again",
        "Enter again to leave, Esc to stay",
    ] {
        let keys = confirm_keys(prompt);
        for (room, height) in (8..=WIDEST).flat_map(|w| (2..=HIGHEST).map(move |h| (w, h))) {
            let rows = 0..height;
            for (row, blank) in rows.flat_map(|row| [(row, 0), (row, row.min(1))]) {
                // What the list has below the row, from nothing to more than fits.
                for below in [0, 1, 2, 3, 9] {
                    let stay = Stay {
                        row,
                        first: if blank > 0 { 0 } else { 3 },
                        blank,
                    };
                    let line = stay.first + usize::from(row - blank);
                    let total = line + 1 + below;
                    let at = format!("{room}x{height}, {stay:?} of {total}, {prompt}");
                    let list = (line, stay.first, total);
                    let Some((stayed, words)) = ask(prompt, room.into(), height, Some(stay), list)
                    else {
                        let needed = wrap_words(keys, room.into()).len();
                        let side = usize::from(row.max(height - row - 1));
                        assert!(needed + 1 > side.min(MOST_HINT_ROWS), "withdrawn: {at}");
                        continue;
                    };
                    assert_eq!(stayed, stay, "{at}");
                    assert!(usize::from(row) < words.listed, "{at}");
                    let on = words.rows();
                    assert!(on.end == height || on.end == row, "a gap: {on:?}, {at}");
                    assert!(!on.contains(&row), "covered: {on:?}, {at}");
                    // Above its row, the sign stands wherever the list goes on.
                    if on.end == row && words.listed < usize::from(height) {
                        let shown = stay.first + words.listed - usize::from(blank);
                        assert_eq!(words.more, more_after(shown, total), "{at}");
                    }
                    let inner = Rect::new(0, 0, room, height);
                    let drawn = terminal
                        .draw(|frame| draw_words(frame, &theme, inner, &words, Role::Error))
                        .unwrap();
                    let text: Vec<String> = on
                        .map(|y| (0..room).map(|x| drawn.buffer[(x, y)].symbol()).collect())
                        .collect();
                    let text = text.join(" ");
                    let text: Vec<&str> = text.split_whitespace().collect();
                    let read = text.join(" ");
                    assert!(read.starts_with(keys), "{read:?}, {at}");
                }
            }
        }
    }
}

#[test]
fn retention_duration_formats_units_and_composites() {
    assert_eq!(format_retention_duration(Duration::ZERO), "0 seconds");
    assert_eq!(
        format_retention_duration(Duration::from_millis(500)),
        "0 seconds"
    );
    assert_eq!(
        format_retention_duration(Duration::from_secs(1)),
        "1 second"
    );
    assert_eq!(
        format_retention_duration(Duration::from_secs(45)),
        "45 seconds"
    );
    assert_eq!(
        format_retention_duration(Duration::from_secs(60)),
        "1 minute"
    );
    assert_eq!(
        format_retention_duration(Duration::from_secs(120)),
        "2 minutes"
    );
    assert_eq!(
        format_retention_duration(Duration::from_secs(3600)),
        "1 hour"
    );
    assert_eq!(
        format_retention_duration(Duration::from_secs(7200)),
        "2 hours"
    );
    assert_eq!(
        format_retention_duration(Duration::from_secs(86_400)),
        "1 day"
    );
    assert_eq!(
        format_retention_duration(Duration::from_secs(7 * 86_400)),
        "7 days"
    );
    assert_eq!(
        format_retention_duration(Duration::from_secs(365 * 86_400)),
        "1 year"
    );
    assert_eq!(
        format_retention_duration(Duration::from_secs(2 * 365 * 86_400)),
        "2 years"
    );
    assert_eq!(
        format_retention_duration(Duration::from_secs(400 * 86_400)),
        "400 days"
    );
    assert_eq!(
        format_retention_duration(Duration::from_secs(86_400 + 12 * 3600)),
        "1 day 12 hours"
    );
    assert_eq!(
        format_retention_duration(Duration::from_secs(2 * 3600 + 30 * 60)),
        "2 hours 30 minutes"
    );
    assert_eq!(
        format_retention_duration(Duration::from_secs(86_400 + 2 * 3600 + 30 * 60 + 5)),
        "1 day 2 hours"
    );
}

#[test]
fn retention_wording_covers_all_combinations() {
    assert_eq!(
        format_retention(RoomRetention {
            min_lifetime: None,
            max_lifetime: None,
        }),
        None
    );
    assert_eq!(
        format_retention(RoomRetention {
            min_lifetime: Some(Duration::from_secs(86_400)),
            max_lifetime: None,
        })
        .as_deref(),
        Some("Messages kept for at least 1 day")
    );
    assert_eq!(
        format_retention(RoomRetention {
            min_lifetime: None,
            max_lifetime: Some(Duration::from_secs(30 * 86_400)),
        })
        .as_deref(),
        Some("Messages kept for up to 30 days")
    );
    assert_eq!(
        format_retention(RoomRetention {
            min_lifetime: Some(Duration::from_secs(7 * 86_400)),
            max_lifetime: Some(Duration::from_secs(7 * 86_400)),
        })
        .as_deref(),
        Some("Messages kept for 7 days")
    );
    assert_eq!(
        format_retention(RoomRetention {
            min_lifetime: Some(Duration::from_secs(86_400)),
            max_lifetime: Some(Duration::from_secs(365 * 86_400)),
        })
        .as_deref(),
        Some("Messages kept for 1 day to 1 year")
    );
}

fn render_info_inner_lines(
    details: RoomDetails,
    screen_w: u16,
    screen_h: u16,
) -> (usize, Vec<String>) {
    let mut app = App::demo();
    let room = app.rooms[app.active].clone();
    let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
    info.details = Some(details);
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    let mut terminal = Terminal::new(TestBackend::new(screen_w, screen_h)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let overlay = app.hits.rect_of(HitId::Overlay).expect("room info overlay");
    let buf = terminal.backend().buffer();
    let inner_w = overlay.width.saturating_sub(4) as usize;
    let lines = (overlay.y + 1..overlay.bottom().saturating_sub(1))
        .map(|y| {
            (overlay.x + 2..overlay.right().saturating_sub(2))
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    (inner_w, lines)
}

#[test]
fn draw_info_shows_and_wraps_spaces_and_retention_without_truncating() {
    let (_, absent_lines) = render_info_inner_lines(
        RoomDetails {
            name: "rust".into(),
            joined: 3,
            ..RoomDetails::default()
        },
        80,
        30,
    );
    let absent = absent_lines.join("\n");
    assert!(!absent.contains("In spaces"), "{absent}");
    assert!(!absent.contains("Retention"), "{absent}");
    assert!(!absent.contains("Messages kept"), "{absent}");

    let details = RoomDetails {
        name: "rust".into(),
        joined: 3,
        in_spaces: vec![
            "Engineering".into(),
            "Rust Working Group".into(),
            "Platform Team".into(),
        ],
        retention: Some(RoomRetention {
            min_lifetime: Some(Duration::from_secs(7 * 86_400)),
            max_lifetime: Some(Duration::from_secs(365 * 86_400)),
        }),
        ..RoomDetails::default()
    };

    // Screen widths 36 and 41 (phone viewports) plus 42 and 47 (where `inner.width` is 36 and 41).
    for (screen_w, expected_inner_w) in [(36, 30), (41, 35), (42, 36), (47, 41)] {
        let (inner_w, inner_lines) = render_info_inner_lines(details.clone(), screen_w, 30);
        assert_eq!(inner_w, expected_inner_w);
        for row in &inner_lines {
            assert!(
                width(row.trim_end()) <= inner_w,
                "overflow at w={screen_w}: {row:?}"
            );
            if row.starts_with("In spaces")
                || row.starts_with("Retention")
                || row.starts_with("            ")
            {
                assert!(!row.contains('…'), "truncated row at w={screen_w}: {row:?}");
            }
        }
        let joined = inner_lines
            .iter()
            .map(|line| line.trim())
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            joined.contains("In spaces   Engineering, Rust Working Group, Platform Team"),
            "w={screen_w}: {inner_lines:?}"
        );
        assert!(
            joined.contains("Retention   Messages kept for 7 days to 1 year"),
            "w={screen_w}: {inner_lines:?}"
        );
    }
}

#[test]
fn draw_info_shows_image_packs_section_and_redacts_debug() {
    use crate::matrix::RoomImagePackInfo;

    let pack_off = RoomImagePackInfo {
        state_key: "secret_state_key".into(),
        name: "Room Cats".into(),
        emojis: 3,
        stickers: 2,
        is_enabled_globally: false,
    };
    let pack_on = RoomImagePackInfo {
        state_key: "secret_global_key".into(),
        name: "Global Rats".into(),
        emojis: 1,
        stickers: 4,
        is_enabled_globally: true,
    };
    let dbg = format!("{pack_off:?}");
    assert!(dbg.contains("emojis: 3"), "{dbg}");
    assert!(dbg.contains("stickers: 2"), "{dbg}");
    assert!(dbg.contains("is_enabled_globally: false"), "{dbg}");
    assert!(!dbg.contains("secret_state_key"), "{dbg}");
    assert!(!dbg.contains("Room Cats"), "{dbg}");

    let details = RoomDetails {
        name: "rust".into(),
        joined: 3,
        image_packs: vec![pack_off, pack_on],
        ..RoomDetails::default()
    };

    let mut app = App::demo();
    let room = app.rooms[app.active].clone();
    let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
    info.details = Some(details);
    info.select(InfoRow::ImagePack(0));
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    let mut terminal = Terminal::new(TestBackend::new(72, 34)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let overlay = app.hits.rect_of(HitId::Overlay).expect("room info overlay");
    let buf = terminal.backend().buffer();
    let lines: Vec<String> = (overlay.y + 1..overlay.bottom().saturating_sub(1))
        .map(|y| {
            (overlay.x + 2..overlay.right().saturating_sub(2))
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    let text = lines.join("\n");
    let packs_pos = text.find("Image packs").expect("Image packs heading");
    let settings_pos = text.find("Room settings").expect("Room settings row");
    assert!(packs_pos < settings_pos, "{text}");
    assert!(text.contains("Room Cats"), "{text}");
    assert!(text.contains("○ this room"), "{text}");
    assert!(text.contains("Global Rats"), "{text}");
    assert!(text.contains("● all rooms"), "{text}");
    assert!(
        text.contains("Use this pack in all rooms — Enter to turn on."),
        "{text}"
    );

    if let Some(Modal::RoomInfo(info)) = &mut app.modal {
        info.select(InfoRow::ImagePack(1));
    }
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let buf = terminal.backend().buffer();
    let text2: String = (overlay.y + 1..overlay.bottom().saturating_sub(1))
        .map(|y| {
            (overlay.x + 2..overlay.right().saturating_sub(2))
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text2.contains("Used in all rooms — Enter to use only here."),
        "{text2}"
    );
}

#[test]
fn draw_info_notifications_row_keeps_both_arrows_and_hits_at_phone_widths() {
    use crate::matrix::NotifyLevel;
    // Desktop (80, key_bar=false) keeps exact 2-cell arrow hits; phone widths
    // (48 landscape, 41 portrait 15 px, 36 narrow, 27 at 23 px) widen `◂` across
    // the gap left of it and `▸` to the row's right edge while keeping `Click::Row`
    // for the label part.
    for (screen_w, phone, expect_full_mentions) in [
        (80u16, false, true),
        (48u16, true, true),
        (41u16, true, true),
        (36u16, true, false),
        (27u16, true, false),
    ] {
        let mut visual_left_cols = Vec::new();
        for level in [NotifyLevel::All, NotifyLevel::Mentions, NotifyLevel::Mute] {
            let mut app = App::demo();
            app.set_platform(crate::engine::Platform::Browser);
            app.set_key_bar(phone);
            let room = app.rooms[app.active].clone();
            let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
            info.details = Some(RoomDetails {
                name: room.name.clone(),
                joined: 3,
                notify: Some(level),
                ..RoomDetails::default()
            });
            let notify_idx = info
                .rows()
                .iter()
                .position(|r| *r == InfoRow::Notify)
                .expect("Notify row");
            info.select(InfoRow::Notify);
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            let mut terminal = Terminal::new(TestBackend::new(screen_w, 30)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let overlay = app.hits.rect_of(HitId::Overlay).expect("room info overlay");
            let buf = terminal.backend().buffer();
            let (row_y, notify_line) = (overlay.y + 1..overlay.bottom().saturating_sub(1))
                .map(|y| {
                    let line = (overlay.x + 1..overlay.right().saturating_sub(1))
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>();
                    (y, line)
                })
                .find(|(_, l)| l.contains('◂'))
                .unwrap_or_else(|| panic!("no ◂ row at width {screen_w} ({level:?})"));
            assert!(
                notify_line.contains('◂') && notify_line.contains('▸'),
                "width {screen_w} ({level:?}) lost an arrow: {notify_line:?}"
            );
            if expect_full_mentions && level == NotifyLevel::Mentions {
                assert!(
                    notify_line.contains("◂ Mentions only ▸"),
                    "width {screen_w} should keep full '◂ Mentions only ▸': {notify_line:?}"
                );
            }
            let row_hit = HitId::Do(Action::Manage(crate::manage::Click::Row(notify_idx)));
            let prev_hit = HitId::Do(Action::Manage(crate::manage::Click::Step(notify_idx, -1)));
            let next_hit = HitId::Do(Action::Manage(crate::manage::Click::Step(notify_idx, 1)));
            let row_rect = app.hits.rect_of(row_hit).expect("Notify row hit");
            let step_prev = app
                .hits
                .rect_of(prev_hit)
                .unwrap_or_else(|| panic!("width {screen_w} ({level:?}) missing prev hit"));
            let step_next = app
                .hits
                .rect_of(next_hit)
                .unwrap_or_else(|| panic!("width {screen_w} ({level:?}) missing next hit"));
            assert_eq!(row_rect.y, row_y);
            assert_eq!(step_prev.y, row_y);
            assert_eq!(step_next.y, row_y);

            let arrow_left_x = (row_rect.x..row_rect.right())
                .find(|&x| buf[(x, row_y)].symbol() == "◂")
                .expect("◂ cell on row");
            let arrow_right_x = (row_rect.x..row_rect.right())
                .find(|&x| buf[(x, row_y)].symbol() == "▸")
                .expect("▸ cell on row");
            visual_left_cols.push(arrow_left_x);

            // Label stays `Click::Row` on every width.
            assert_eq!(
                app.hits.at(row_rect.x + 2, row_y),
                Some(row_hit),
                "width {screen_w} ({level:?}) label must stay Click::Row"
            );
            if phone {
                // `◂` extends left across the blank gap (without covering the label).
                assert_eq!(step_prev.right(), arrow_left_x + 2);
                assert!(
                    step_prev.x > row_rect.x + 2 && step_prev.x <= arrow_left_x,
                    "width {screen_w} ({level:?}): prev={step_prev:?}, row={row_rect:?}, arrow_left={arrow_left_x}"
                );
                assert_eq!(
                    app.hits.at(step_prev.x.saturating_sub(1), row_y),
                    Some(row_hit),
                    "width {screen_w} ({level:?}): last label cell must stay Click::Row"
                );
                assert_eq!(app.hits.at(step_prev.x, row_y), Some(prev_hit));
                assert_eq!(app.hits.at(arrow_left_x, row_y), Some(prev_hit));
                // `▸` extends right over the padding column to the border.
                assert_eq!(step_next.x, arrow_right_x - 1);
                assert_eq!(step_next.right(), row_rect.right() + 1);
                assert_eq!(
                    buf[(step_next.right(), row_y)].symbol(),
                    "│",
                    "width {screen_w} ({level:?}): ▸ reaches the border, no dead cell"
                );
                assert_eq!(app.hits.at(row_rect.right() - 1, row_y), Some(next_hit));
                assert_eq!(app.hits.at(row_rect.right(), row_y), Some(next_hit));
                // On widths with a visible gap / trailing space, both targets widen > 2 cells.
                if screen_w >= 41 && level == NotifyLevel::Mute {
                    assert!(
                        step_prev.width > 2 && step_next.width > 2,
                        "width {screen_w} ({level:?}) should widen both arrows: prev={step_prev:?} next={step_next:?}"
                    );
                }
            } else {
                assert_eq!(step_prev, Rect::new(arrow_left_x, row_y, 2, 1));
                assert_eq!(step_next, Rect::new(arrow_right_x - 1, row_y, 2, 1));
            }
        }
        if expect_full_mentions {
            // `◂` stays at the same column across All / Mentions only / Muted.
            assert!(
                visual_left_cols.windows(2).all(|w| w[0] == w[1]),
                "width {screen_w} ◂ shifted across notify levels: {visual_left_cols:?}"
            );
        }
    }
}

fn render_setting_subview_with_info_error(
    details: RoomDetails,
    subview: SettingSubview,
    platform: crate::platform::Platform,
    (info_error, asks_to_delete): (Option<&str>, Option<&str>),
    screen_w: u16,
    screen_h: u16,
) -> (App, Rect, Vec<String>) {
    let mut app = App::demo();
    app.set_platform(platform);
    let room = app.rooms[app.active].clone();
    let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
    info.details = Some(details);
    info.on_top = OnTop::Page(subview);
    info.error = info_error.map(str::to_owned);
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    if let Some(address) = asks_to_delete {
        app.set_window_asks(Some(About::Address(address.to_owned())));
    }
    let mut terminal = Terminal::new(TestBackend::new(screen_w, screen_h)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let overlay = app
        .hits
        .last_rect_of(HitId::Overlay)
        .unwrap_or_else(|| panic!("missing overlay at {screen_w}x{screen_h}"));
    let buf = terminal.backend().buffer();
    let inner = Rect::new(
        overlay.x + 2,
        overlay.y + 1,
        overlay.width.saturating_sub(4),
        overlay.height.saturating_sub(2),
    );
    let lines = (inner.y..inner.bottom())
        .map(|y| {
            (inner.x..inner.right())
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    (app, inner, lines)
}

fn render_setting_subview(
    details: RoomDetails,
    subview: SettingSubview,
    platform: crate::platform::Platform,
    screen_w: u16,
    screen_h: u16,
) -> (App, Rect, Vec<String>) {
    let says = (None, None);
    render_setting_subview_with_info_error(details, subview, platform, says, screen_w, screen_h)
}

fn assert_subview_hits_inside(app: &App, inner: Rect, ctx: &str) {
    let mut ids = Vec::new();
    for i in 0..5 {
        ids.push(hit(Click::SettingChoice(i)));
        ids.push(hit(Click::SettingSlot(i)));
        ids.push(hit(Click::AddressRow(i)));
        ids.push(hit(Click::AddressMakeMain(i)));
        ids.push(hit(Click::AddressPublishAlt(i)));
        ids.push(hit(Click::AddressUnpublish(i)));
        ids.push(hit(Click::AddressDeleteLocal(i)));
    }
    for row_idx in 0..PermAction::ALL.len() {
        for &(level, _) in &PermAction::LEVELS {
            ids.push(hit(Click::PermSet(row_idx, level)));
        }
    }
    for target in [
        InputTarget::RoomSettingEncrypt,
        InputTarget::RoomSettingAvatar,
        InputTarget::RoomSettingAlias,
    ] {
        ids.push(HitId::Input(target));
        ids.push(HitId::InputLabel(target));
    }
    for id in ids {
        if let Some(r) = app.hits.rect_of(id) {
            assert!(
                r.x >= inner.x
                    && r.right() <= inner.right()
                    && r.y >= inner.y
                    && r.bottom() <= inner.bottom(),
                "{ctx}: hit {id:?} rect {r:?} lies outside inner {inner:?}"
            );
        }
    }
}

fn full_settings_details() -> RoomDetails {
    use crate::matrix::{KnownRules, RoomPermissions, RoomSettingsPower};
    RoomDetails {
        name: "rust".into(),
        joined: 3,
        encrypted: Some(false),
        join_rule: Some(RoomJoinRule::Invite),
        known_rules: Some(KnownRules {
            knock: true,
            restricted: true,
            knock_restricted: true,
        }),
        history_visibility: Some(RoomHistory::Shared),
        canonical_alias: Some("#main:example.org".into()),
        alt_aliases: vec!["#alt1:example.org".into(), "#alt2:example.org".into()],
        local_aliases: vec!["#local:example.org".into()],
        own_homeserver: Some("example.org".into()),
        version: Some("10".into()),
        settings_power: RoomSettingsPower {
            can_join_rule: true,
            can_history: true,
            can_guests: true,
            can_encrypt: true,
            can_avatar: true,
            can_aliases: true,
            can_permissions: true,
            can_upgrade: true,
        },
        permissions: RoomPermissions::default(),
        own_power_level: 100,
        ..RoomDetails::default()
    }
}

/// Tab went to `[Back]` of the room's picture on a phone, where there was no room for it.
#[test]
fn a_button_tab_reaches_in_a_room_setting_is_drawn_at_every_width_of_a_phone() {
    use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
    use crate::lineedit::LineEdit;
    use crate::matrix::PermissionsEdit;
    use crate::platform::Platform;

    let focused = |app: &App| -> Option<usize> {
        let Some(Modal::RoomInfo(info)) = &app.modal else {
            panic!("room info is not open");
        };
        match info.on_top.page().expect("a setting is open") {
            SettingSubview::EncryptConfirm { focus, .. }
            | SettingSubview::JoinSpaces { focus, .. }
            | SettingSubview::ListConfirm { focus, .. }
            | SettingSubview::UpgradeConfirm { focus, .. }
            | SettingSubview::Picture { focus, .. }
            | SettingSubview::Addresses { focus, .. } => (*focus > 0).then_some(*focus),
            SettingSubview::Permissions { selected, .. } => {
                selected.checked_sub(PermAction::ALL.len())
            }
            SettingSubview::JoinRule { .. }
            | SettingSubview::GuestAccess { .. }
            | SettingSubview::History { .. } => None,
        }
    };
    let settings = || {
        let picture = || SettingSubview::Picture {
            path: LineEdit::default(),
            focus: 0,
            error: None,
            notice: None,
            picked: None,
        };
        [
            (
                "encryption",
                2,
                SettingSubview::EncryptConfirm {
                    confirm: LineEdit::default(),
                    focus: 0,
                    error: None,
                },
            ),
            (
                "spaces",
                2,
                SettingSubview::JoinSpaces {
                    rule: RoomJoinRule::Restricted,
                    rows: Vec::new(),
                    selected: 0,
                    focus: 0,
                    error: None,
                },
            ),
            (
                "listed",
                2,
                SettingSubview::ListConfirm {
                    focus: 1,
                    scroll: 0,
                },
            ),
            (
                "upgrade",
                2,
                SettingSubview::UpgradeConfirm {
                    focus: 1,
                    error: None,
                    scroll: 0,
                },
            ),
            ("no picture", 2, picture()),
            ("picture", 3, picture()),
            (
                "addresses",
                3,
                SettingSubview::Addresses {
                    input: LineEdit::default(),
                    focus: 0,
                    selected: 0,
                    error: None,
                    notice: None,
                },
            ),
            (
                "permissions",
                2,
                SettingSubview::Permissions {
                    draft: PermissionsEdit::default(),
                    selected: 0,
                    error: None,
                },
            ),
        ]
    };
    let mut wrong = Vec::new();
    for (width, height) in [(36, 7), (36, 23), (41, 7), (41, 23), (60, 20), (80, 24)] {
        for (name, buttons, subview) in settings() {
            let mut details = full_settings_details();
            details.avatar_url = (name == "picture").then(|| "mxc://example.org/pic".to_owned());
            let (mut app, ..) =
                render_setting_subview(details, subview, Platform::Terminal, width, height);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut reached = std::collections::BTreeSet::new();
            for _ in 0..5 {
                app.on_event(InputEvent::Key(KeyEvent::new(
                    KeyCode::Tab,
                    KeyModifiers::NONE,
                )));
                terminal
                    .draw(|frame| crate::ui::draw(frame, &mut app))
                    .unwrap();
                let Some(slot) = focused(&app) else {
                    continue;
                };
                reached.insert(slot);
                if app.hits.rect_of(hit(Click::SettingSlot(slot))).is_none() {
                    wrong.push(format!("{name}, button {slot}, {width}x{height}"));
                }
            }
            assert_eq!(reached.len(), buttons, "{name}: {reached:?}");
        }
    }
    assert!(wrong.is_empty(), "not drawn: {wrong:#?}");
}

/// The preview of a room counted its rows, and placed its buttons, for a popup two
/// columns wider than the one it is drawn in where the window is no wider than that.
#[test]
fn a_room_preview_shows_all_it_says_in_a_narrow_window() {
    use crate::matrix::{PreviewJoinRule, RoomPreview};
    let mut wrong = Vec::new();
    for screen in 30..=80u16 {
        // The popup is at most 66 columns wide, with four of them for its border.
        let inner = usize::from(66.min(screen - 2) - 4);
        // On two lines, the second with only this word: one line with two columns more.
        let text = |last: &str| format!("{} {last}", "y".repeat(inner + 1 - last.len()));
        let found = || RoomPreview {
            room_id: "!club:example.org".into(),
            canonical_alias: None,
            name: Some("Tea Club".into()),
            topic: None,
            avatar: None,
            joined_members: 4,
            join_rule: PreviewJoinRule::Public,
            encrypted: Some(true),
            world_readable: false,
            membership: PreviewMembership::None,
            via: Vec::new(),
            space: false,
        };
        let topic = RoomPreview {
            topic: Some(text("tea")),
            ..found()
        };
        for (name, preview, error, wanted) in [
            ("the topic", Some(topic), None, vec!["tea", "History"]),
            (
                "the message",
                Some(found()),
                Some(text("full")),
                vec!["full", "History"],
            ),
            (
                "the message without a preview",
                None,
                Some(text("full")),
                vec!["full"],
            ),
        ] {
            let mut app = App::demo();
            let mut popup = NewPopup::new(Stage::Preview);
            popup.preview = preview;
            popup.error = error;
            let labels: Vec<_> = popup
                .preview_buttons()
                .into_iter()
                .map(|button| button.label())
                .collect();
            app.modal = Some(Modal::New(Box::new(popup)));
            let mut terminal = Terminal::new(TestBackend::new(screen, 40)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let overlay = app.hits.last_rect_of(HitId::Overlay).unwrap();
            let buffer = terminal.backend().buffer();
            let shown = |area: Rect| -> Vec<String> {
                (area.y..area.bottom())
                    .map(|y| {
                        (area.x..area.right())
                            .map(|x| buffer[(x, y)].symbol())
                            .collect()
                    })
                    .collect()
            };
            let lines = shown(overlay);
            for word in wanted {
                if !lines.iter().any(|line| line.contains(word)) {
                    wrong.push(format!("{name}, {screen} columns: no {word:?}"));
                }
            }
            for (index, label) in labels.into_iter().enumerate() {
                let drawn = app
                    .hits
                    .rect_of(hit(Click::PreviewBtn(index)))
                    .map(|rect| shown(rect).concat());
                if drawn.as_deref() != Some(label) {
                    wrong.push(format!("{name}, {screen} columns: {label:?} is {drawn:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn every_room_setting_subview_stays_usable_in_short_windows() {
    use crate::lineedit::LineEdit;
    use crate::matrix::{KnownRules, PermissionsEdit};
    use crate::platform::Platform;

    let sample_spaces = vec![
        SpaceChoice {
            id: "!s0:example.org".into(),
            name: Some("Alpha Space".into()),
            on: true,
            was: true,
        },
        SpaceChoice {
            id: "!s1:example.org".into(),
            name: Some("Beta Space".into()),
            on: false,
            was: false,
        },
        SpaceChoice {
            id: "!s2:example.org".into(),
            name: Some("Gamma Space".into()),
            on: false,
            was: false,
        },
        SpaceChoice {
            id: "!s3:example.org".into(),
            name: Some("Delta Space".into()),
            on: true,
            was: true,
        },
        SpaceChoice {
            id: "!s4:example.org".into(),
            name: Some("Omega Space".into()),
            on: false,
            was: false,
        },
    ];

    let widths = [36u16, 41, 60, 80, 100];
    let heights = 6u16..=24;

    for w in widths {
        for h in heights.clone() {
            let ctx = format!("{w}x{h}");
            let base = full_settings_details();

            // 1. JoinRule (first & last)
            for (sel, needle) in [(0, "▸ Invite only"), (4, "▸ Space members")] {
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::JoinRule { selected: sel },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(text.contains(needle), "JoinRule({sel}) {ctx}:\n{text}");
                assert!(
                    app.hits.rect_of(hit(Click::SettingChoice(sel))).is_some(),
                    "JoinRule({sel}) missing hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("JoinRule({sel}) {ctx}"));
            }

            // 2. GuestAccess (first & last)
            for (sel, needle) in [(0, "▸ Forbidden"), (1, "▸ Can join")] {
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::GuestAccess { selected: sel },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(text.contains(needle), "GuestAccess({sel}) {ctx}:\n{text}");
                assert!(
                    app.hits.rect_of(hit(Click::SettingChoice(sel))).is_some(),
                    "GuestAccess({sel}) missing hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("GuestAccess({sel}) {ctx}"));
            }

            // 3. History (first & last)
            for (sel, needle) in [(0, "▸ Shared"), (3, "▸ World readable")] {
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::History { selected: sel },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(text.contains(needle), "History({sel}) {ctx}:\n{text}");
                assert!(
                    app.hits.rect_of(hit(Click::SettingChoice(sel))).is_some(),
                    "History({sel}) missing hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("History({sel}) {ctx}"));
            }

            // 4. JoinSpaces (populated first/last + empty)
            for (sel, needle) in [(0, "Alpha Space"), (4, "Omega Space")] {
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::JoinSpaces {
                        rule: RoomJoinRule::Restricted,
                        rows: sample_spaces.clone(),
                        selected: sel,
                        focus: 0,
                        error: None,
                    },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(text.contains(needle), "JoinSpaces({sel}) {ctx}:\n{text}");
                assert!(
                    text.contains("[Save]"),
                    "JoinSpaces({sel}) [Save] {ctx}:\n{text}"
                );
                assert!(
                    app.hits.rect_of(hit(Click::SettingChoice(sel))).is_some(),
                    "JoinSpaces({sel}) choice hit {ctx}"
                );
                assert!(
                    app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                    "JoinSpaces({sel}) Save hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("JoinSpaces({sel}) {ctx}"));
            }
            {
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::JoinSpaces {
                        rule: RoomJoinRule::KnockRestricted,
                        rows: Vec::new(),
                        selected: 0,
                        focus: 0,
                        error: None,
                    },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(
                    text.contains("You are not in any space"),
                    "JoinSpaces(empty) {ctx}:\n{text}"
                );
                assert!(
                    app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                    "JoinSpaces(empty) Save hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("JoinSpaces(empty) {ctx}"));
            }

            // 5. ListConfirm
            {
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::ListConfirm {
                        focus: 1,
                        scroll: 0,
                    },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(
                    !lines[0].trim().is_empty(),
                    "ListConfirm top {ctx}:\n{text}"
                );
                assert!(text.contains("[List room]"), "ListConfirm {ctx}:\n{text}");
                assert!(
                    app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                    "ListConfirm hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("ListConfirm {ctx}"));
            }

            // 6. UpgradeConfirm (top & bottom scroll)
            for scroll in [0usize, usize::MAX] {
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::UpgradeConfirm {
                        focus: 1,
                        error: None,
                        scroll,
                    },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(
                    !lines[0].trim().is_empty(),
                    "UpgradeConfirm({scroll}) top {ctx}:\n{text}"
                );
                assert!(
                    text.contains("[Upgrade room]"),
                    "UpgradeConfirm({scroll}) {ctx}:\n{text}"
                );
                assert!(
                    app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                    "UpgradeConfirm({scroll}) hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("UpgradeConfirm({scroll}) {ctx}"));
            }

            // 7. EncryptConfirm
            {
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::EncryptConfirm {
                        confirm: LineEdit::default(),
                        focus: 0,
                        error: None,
                    },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(
                    text.contains("Type ENCRYPT"),
                    "EncryptConfirm field {ctx}:\n{text}"
                );
                assert!(
                    text.contains("[Turn encryption on]"),
                    "EncryptConfirm button {ctx}:\n{text}"
                );
                assert!(
                    app.hits
                        .rect_of(HitId::Input(InputTarget::RoomSettingEncrypt))
                        .is_some(),
                    "EncryptConfirm input hit {ctx}"
                );
                assert!(
                    app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                    "EncryptConfirm slot hit {ctx}"
                );
                let btn_rect = app
                    .hits
                    .rect_of(hit(Click::SettingSlot(1)))
                    .expect("encrypt button");
                assert!(
                    btn_rect.y < inner.bottom() - 1,
                    "EncryptConfirm button collided with status at {ctx} (inner={inner:?}, btn={btn_rect:?}):\n{text}"
                );
                if inner.height == 3 {
                    let expected = if inner.width >= 39 {
                        "Turning on encryption cannot be undone."
                    } else {
                        "This cannot be undone."
                    };
                    assert!(
                        lines.last().unwrap().contains(expected),
                        "EncryptConfirm h=3 lost warning {ctx}:\n{text}"
                    );
                }
                if inner.height == 6 {
                    assert!(
                        lines[4].contains("[Turn encryption on]")
                            && lines[5].contains("Type ENCRYPT in capitals"),
                        "EncryptConfirm inner.height=6 mismatch {ctx}:\n{text}"
                    );
                }
                assert_subview_hits_inside(&app, inner, &format!("EncryptConfirm {ctx}"));
            }

            // 8. Picture (native & browser)
            for (platform, has_pic, label) in [
                (Platform::Terminal, false, "Image path"),
                (Platform::Browser, true, "Picture"),
            ] {
                let mut details = base.clone();
                details.avatar_url = has_pic.then(|| "mxc://example.org/pic".to_owned());
                let (app, inner, lines) = render_setting_subview(
                    details,
                    SettingSubview::Picture {
                        path: LineEdit::default(),
                        focus: 0,
                        error: None,
                        notice: None,
                        picked: None,
                    },
                    platform,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(
                    text.contains(label),
                    "Picture({platform:?}) label {ctx}:\n{text}"
                );
                assert!(
                    text.contains("[Set picture]"),
                    "Picture({platform:?}) button {ctx}:\n{text}"
                );
                assert!(
                    app.hits
                        .rect_of(HitId::Input(InputTarget::RoomSettingAvatar))
                        .is_some(),
                    "Picture({platform:?}) input hit {ctx}"
                );
                assert!(
                    app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                    "Picture({platform:?}) slot hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("Picture({platform:?}) {ctx}"));
            }

            // 9. Addresses (editable, empty, confirm_delete, error+confirm_delete, read-only)
            for (sel, focus) in [(0, 0), (3, 0), (3, 1)] {
                let expected = ["#main", "#alt1", "#alt2", "#local"][sel];
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::Addresses {
                        input: LineEdit::default(),
                        focus,
                        selected: sel,
                        error: None,
                        notice: None,
                    },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                let row_r = app
                    .hits
                    .rect_of(hit(Click::AddressRow(sel)))
                    .unwrap_or_else(|| panic!("Addresses({sel},{focus}) row hit {ctx}"));
                let row_line = &lines[(row_r.y - inner.y) as usize];
                assert!(
                    row_line.contains(expected),
                    "Addresses({sel},{focus}) row {ctx} missing {expected}:\n{text}"
                );
                assert_subview_hits_inside(&app, inner, &format!("Addresses({sel},{focus}) {ctx}"));
                if sel == 3 && (w == 36 || w == 41) {
                    let has_two_rows = inner.height == 5 || inner.height == 6 || inner.height >= 8;
                    for click in [
                        Click::AddressMakeMain(3),
                        Click::AddressPublishAlt(3),
                        Click::AddressDeleteLocal(3),
                    ] {
                        let pill_r = app.hits.rect_of(hit(click));
                        if has_two_rows {
                            let pr = pill_r.unwrap_or_else(|| {
                                panic!("Addresses(3,{focus}) missing {click:?} at {ctx} (inner={inner:?}):\n{text}")
                            });
                            assert!(
                                pr.y == row_r.y + 1 && pr.y < inner.bottom() - 1,
                                "Addresses(3,{focus}) {click:?} wrong row at {ctx} (row={row_r:?}, pill={pr:?}, inner={inner:?}):\n{text}"
                            );
                        } else {
                            assert!(
                                pill_r.is_none(),
                                "Addresses(3,{focus}) unexpected inline {click:?} when avail==1 at {ctx} (inner={inner:?}):\n{text}"
                            );
                        }
                    }
                }
                if inner.height >= 4 || focus == 0 {
                    assert!(
                        app.hits
                            .rect_of(HitId::Input(InputTarget::RoomSettingAlias))
                            .is_some(),
                        "Addresses({sel},{focus}) input hit {ctx}"
                    );
                }
                if inner.height >= 4 || focus > 0 {
                    assert!(
                        app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                        "Addresses({sel},{focus}) button hit {ctx}"
                    );
                }
            }
            {
                let mut empty = base.clone();
                empty.canonical_alias = None;
                empty.alt_aliases.clear();
                empty.local_aliases.clear();
                let (app, inner, lines) = render_setting_subview(
                    empty,
                    SettingSubview::Addresses {
                        input: LineEdit::default(),
                        focus: 0,
                        selected: 0,
                        error: None,
                        notice: None,
                    },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(text.contains("Address"), "Addresses(empty) {ctx}:\n{text}");
                assert!(
                    text.contains("[Create local]"),
                    "Addresses(empty) button {ctx}:\n{text}"
                );
                assert!(
                    app.hits
                        .rect_of(HitId::Input(InputTarget::RoomSettingAlias))
                        .is_some(),
                    "Addresses(empty) input hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("Addresses(empty) {ctx}"));
            }
            for with_local_err in [false, true] {
                let mut details = base.clone();
                if with_local_err {
                    details.local_aliases_error = Some("Alias fetch failed".into());
                }
                let (app, inner, lines) = render_setting_subview_with_info_error(
                    details,
                    SettingSubview::Addresses {
                        input: LineEdit::default(),
                        focus: 0,
                        selected: 3,
                        error: None,
                        notice: None,
                    },
                    Platform::Terminal,
                    (None, Some("#local:example.org")),
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(
                    text.contains("click again to confirm."),
                    "Addresses(confirm,err={with_local_err}) {ctx}:\n{text}"
                );
                if inner.height >= 7 {
                    assert!(
                        text.contains("Delete local"),
                        "Addresses(confirm,err={with_local_err}) heading {ctx}:\n{text}"
                    );
                }
                let row_r = app
                    .hits
                    .rect_of(hit(Click::AddressRow(3)))
                    .unwrap_or_else(|| panic!("Addresses(confirm,err={with_local_err}) hit {ctx}"));
                let row_line = &lines[(row_r.y - inner.y) as usize];
                assert!(
                    row_line.contains("#local"),
                    "Addresses(confirm,err={with_local_err}) row {ctx}:\n{text}"
                );
                assert_subview_hits_inside(
                    &app,
                    inner,
                    &format!("Addresses(confirm,err={with_local_err}) {ctx}"),
                );
                if with_local_err && inner.height >= 7 {
                    assert!(
                        text.contains("Alias fetch failed"),
                        "Addresses(confirm+err) lost local error {ctx}:\n{text}"
                    );
                }
            }
            // An error, of the room before or in this window since, does not hide the
            // question in short windows.
            for error in [None, Some("Could not publish it")] {
                let (app, inner, lines) = render_setting_subview_with_info_error(
                    base.clone(),
                    SettingSubview::Addresses {
                        input: LineEdit::default(),
                        focus: 0,
                        selected: 3,
                        error: error.map(str::to_owned),
                        notice: None,
                    },
                    Platform::Terminal,
                    (Some("Old room error"), Some("#local:example.org")),
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(
                    text.contains("click again to confirm."),
                    "Addresses(confirm+old info.error) {ctx}:\n{text}"
                );
                if inner.height >= 7 {
                    assert!(
                        text.contains("Delete local"),
                        "Addresses(confirm+old info.error) heading {ctx}:\n{text}"
                    );
                }
                let row_r = app
                    .hits
                    .rect_of(hit(Click::AddressRow(3)))
                    .unwrap_or_else(|| panic!("Addresses(confirm+old info.error) row hit {ctx}"));
                assert!(
                    lines[(row_r.y - inner.y) as usize].contains("#local"),
                    "Addresses(confirm+old info.error) row {ctx}:\n{text}"
                );
                assert_subview_hits_inside(
                    &app,
                    inner,
                    &format!("Addresses(confirm+old info.error) {ctx}"),
                );
            }
            {
                let mut ro = base.clone();
                ro.settings_power.can_aliases = false;
                ro.local_aliases_error = Some("Alias fetch failed".into());
                let (app, inner, lines) = render_setting_subview(
                    ro,
                    SettingSubview::Addresses {
                        input: LineEdit::default(),
                        focus: 0,
                        selected: 3,
                        error: None,
                        notice: None,
                    },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(
                    text.contains("Main address:"),
                    "Addresses(ro) {ctx}:\n{text}"
                );
                assert!(text.contains("#local"), "Addresses(ro) row {ctx}:\n{text}");
                assert!(
                    app.hits.rect_of(hit(Click::AddressRow(3))).is_some(),
                    "Addresses(ro) hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("Addresses(ro) {ctx}"));
                if inner.height >= 4 {
                    assert!(
                        text.contains("Alias fetch failed"),
                        "Addresses(ro) lost local error {ctx}:\n{text}"
                    );
                }
            }

            // 10. Permissions (editable: first, last action, Save button; read-only)
            for sel in [0usize, 5, 6] {
                let action_idx = sel.min(PermAction::ALL.len() - 1);
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::Permissions {
                        draft: PermissionsEdit::default(),
                        selected: sel,
                        error: None,
                    },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(
                    text.contains(PermAction::ALL[action_idx].label()),
                    "Permissions({sel}) label {ctx}:\n{text}"
                );
                assert!(
                    text.contains("[Save]"),
                    "Permissions({sel}) Save {ctx}:\n{text}"
                );
                if inner.width >= 32 {
                    assert!(
                        app.hits
                            .rect_of(hit(Click::PermSet(action_idx, 0)))
                            .is_some(),
                        "Permissions({sel}) perm hit {ctx}"
                    );
                }
                let save_rect = app
                    .hits
                    .rect_of(hit(Click::SettingSlot(0)))
                    .expect("Permissions Save hit");
                assert!(
                    save_rect.y < inner.bottom() - 1,
                    "Permissions({sel}) Save collided with status at {ctx} (inner={inner:?}, save={save_rect:?}):\n{text}"
                );
                assert_subview_hits_inside(&app, inner, &format!("Permissions({sel}) {ctx}"));
            }
            {
                let mut ro = base;
                ro.settings_power.can_permissions = false;
                ro.known_rules = Some(KnownRules {
                    knock: true,
                    restricted: true,
                    knock_restricted: true,
                });
                for sel in [0usize, 5] {
                    let (app, inner, lines) = render_setting_subview(
                        ro.clone(),
                        SettingSubview::Permissions {
                            draft: PermissionsEdit::default(),
                            selected: sel,
                            error: None,
                        },
                        Platform::Terminal,
                        w,
                        h,
                    );
                    let text = lines.join("\n");
                    assert!(
                        text.contains(PermAction::ALL[sel].label()),
                        "Permissions(ro,{sel}) {ctx}:\n{text}"
                    );
                    assert!(
                        app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                        "Permissions(ro,{sel}) Back hit {ctx}"
                    );
                    assert_subview_hits_inside(
                        &app,
                        inner,
                        &format!("Permissions(ro,{sel}) {ctx}"),
                    );
                }
            }
        }
    }
}

#[test]
fn setting_picker_keeps_selected_choice_visible_across_heights_and_widths() {
    use crate::matrix::KnownRules;
    use crate::platform::Platform;

    let mut details = full_settings_details();
    details.known_rules = Some(KnownRules {
        knock: false,
        restricted: false,
        knock_restricted: false,
    });

    for w in [36u16, 41, 60, 80, 100] {
        for h in 6u16..=24 {
            for (sel, rule) in RoomJoinRule::EDITABLE.iter().enumerate() {
                let (app, _, lines) = render_setting_subview(
                    details.clone(),
                    SettingSubview::JoinRule { selected: sel },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                let start = format!("▸ {}", rule.label().split(' ').next().unwrap());
                assert!(
                    lines.iter().any(|l| l.starts_with(&start)),
                    "JoinRule wrapped selected choice {sel} ({rule:?}) lost its label line at {w}x{h}:\n{text}"
                );
                assert!(
                    app.hits.rect_of(hit(Click::SettingChoice(sel))).is_some(),
                    "JoinRule wrapped selected choice {sel} missing hit at {w}x{h}"
                );
            }
        }
    }
}

/// R8 #1: tapping [Delete] / [Delete local] twice at the exact same screen coordinates
/// must confirm and delete the local alias, and the confirmation question must be whole
/// (not truncated) at upright phone widths (36 and 41 columns) as well as desktop.
#[test]
fn address_delete_button_stays_under_finger_and_question_is_whole() {
    use crate::config::Config;
    use crate::input::{InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use crate::lineedit::LineEdit;
    use crate::matrix::{ManageCmd, MatrixCmd, MatrixHandle};
    use crate::platform::Platform;

    let click_at = |column: u16, row: u16| {
        InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };
    let rejoin = |lines: &[String]| -> String {
        lines
            .iter()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    };

    let long_alias = "#very-long-local-room-address-name-for-phone-testing-12345:example.org";
    assert_eq!(long_alias.len(), 70);

    for (w, h, many_aliases, local_alias) in [
        (36u16, 23u16, false, "#local:example.org"),
        (41, 23, false, "#local:example.org"),
        (41, 23, true, "#local:example.org"),
        (36, 23, false, long_alias),
        (41, 23, false, long_alias),
        (60, 23, false, "#local:example.org"),
        (80, 24, false, "#local:example.org"),
        (80, 24, false, long_alias),
    ] {
        let (handle, mut rx) = MatrixHandle::for_test();
        let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
        app.set_platform(Platform::Browser);
        app.set_key_bar(w < 60);
        app.rooms.push(crate::model::Room::new(
            "!room:example.org",
            "rust",
            crate::model::RoomKind::Room,
        ));
        app.active = 0;

        let mut details = full_settings_details();
        details.local_aliases = vec![local_alias.to_owned()];
        if many_aliases {
            details.alt_aliases = (1..=16)
                .map(|i| format!("#alt{i:02}:example.org"))
                .collect();
        }
        let target_idx = 1 + details.alt_aliases.len();

        let mut info = InfoPopup::new("!room:example.org", "rust", crate::model::RoomKind::Room);
        info.details = Some(details);
        info.on_top = OnTop::Page(SettingSubview::Addresses {
            input: LineEdit::default(),
            focus: 0,
            selected: target_idx,
            error: None,
            notice: None,
        });
        app.modal = Some(Modal::RoomInfo(Box::new(info)));

        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        let draw_inner =
            |app: &mut App, terminal: &mut Terminal<TestBackend>| -> (Rect, Vec<String>) {
                terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
                let buf = terminal.backend().buffer();
                let top = (0..h)
                    .find(|&y| {
                        let row_str: String = (0..w).map(|x| buf[(x, y)].symbol()).collect();
                        row_str.contains(" Room addresses ")
                    })
                    .unwrap_or_else(|| panic!("missing Room addresses popup at {w}x{h}"));
                let left = (0..w)
                    .take_while(|&x| {
                        let prefix: String = (0..=x).map(|c| buf[(c, top)].symbol()).collect();
                        !prefix.contains(" Room addresses ")
                    })
                    .filter(|&x| buf[(x, top)].symbol() == "╭")
                    .last()
                    .unwrap_or_else(|| panic!("missing popup left border at {w}x{h}"));
                let right = (left + 1..w)
                    .find(|&x| buf[(x, top)].symbol() == "╮")
                    .unwrap_or_else(|| panic!("missing popup right border at {w}x{h}"));
                let bottom = (top + 1..h)
                    .find(|&y| buf[(left, y)].symbol() == "╰")
                    .unwrap_or_else(|| panic!("missing popup bottom border at {w}x{h}"));
                let inner = Rect::new(
                    left + 2,
                    top + 1,
                    (right - left + 1).saturating_sub(4),
                    (bottom - top + 1).saturating_sub(2),
                );
                let lines = (inner.y..inner.bottom())
                    .map(|y| {
                        (inner.x..inner.right())
                            .map(|x| buf[(x, y)].symbol())
                            .collect::<String>()
                    })
                    .collect();
                (inner, lines)
            };

        let (inner1, lines1) = draw_inner(&mut app, &mut terminal);
        let del1 = app
            .hits
            .rect_of(hit(Click::AddressDeleteLocal(target_idx)))
            .unwrap_or_else(|| {
                panic!(
                    "missing Delete hit before tap 1 at {w}x{h} (many={many_aliases}):\n{}",
                    lines1.join("\n")
                )
            });
        assert!(
            del1.x >= inner1.x
                && del1.right() <= inner1.right()
                && del1.y >= inner1.y
                && del1.bottom() <= inner1.bottom(),
            "Delete hit outside inner at {w}x{h} (many={many_aliases}): del1={del1:?} inner1={inner1:?}"
        );
        assert_subview_hits_inside(&app, inner1, &format!("tap1 {w}x{h} many={many_aliases}"));

        // First tap arms confirmation without sending a delete command.
        app.on_event(click_at(del1.x, del1.y));
        let mut cmds = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            cmds.push(cmd);
        }
        assert!(
            cmds.is_empty(),
            "first tap should only ask at {w}x{h} (many={many_aliases})"
        );

        let (inner2, lines2) = draw_inner(&mut app, &mut terminal);
        let del2 = app
            .hits
            .rect_of(hit(Click::AddressDeleteLocal(target_idx)))
            .unwrap_or_else(|| {
                panic!(
                    "missing Delete hit after tap 1 at {w}x{h} (many={many_aliases}):\n{}",
                    lines2.join("\n")
                )
            });
        assert_eq!(
            del2,
            del1,
            "Delete button moved under the finger at {w}x{h} (many={many_aliases}):\nbefore:\n{}\nafter:\n{}",
            lines1.join("\n"),
            lines2.join("\n")
        );
        // L1: the Address field and all three action buttons stay visible and clickable
        // while the confirmation is up (even with a 70-character address).
        assert!(
            app.hits
                .rect_of(HitId::Input(InputTarget::RoomSettingAlias))
                .is_some(),
            "Address input hidden while confirming at {w}x{h} ({local_alias}):\n{}",
            lines2.join("\n")
        );
        for slot in [1usize, 2, 3] {
            assert!(
                app.hits.rect_of(hit(Click::SettingSlot(slot))).is_some(),
                "SettingSlot({slot}) hidden while confirming at {w}x{h} ({local_alias}):\n{}",
                lines2.join("\n")
            );
        }
        assert_subview_hits_inside(&app, inner2, &format!("tap2 {w}x{h} many={many_aliases}"));

        // L2: the action prompt stays whole even with a 70-char address at 36 and 41 columns.
        let whole = rejoin(&lines2);
        let expected_short = short_confirm(w < 60);
        assert!(
            whole.contains("Delete local ") && whole.contains(expected_short),
            "confirmation question truncated at {w}x{h} ({local_alias}):\n{}",
            lines2.join("\n")
        );
        if w >= 80 && local_alias == "#local:example.org" {
            assert!(
                whole.contains(
                    "Delete local #local:example.org? Press Del or click again to confirm."
                ),
                "wide confirmation question changed at {w}x{h}:\n{}",
                lines2.join("\n")
            );
        }

        // Second tap at the exact same coordinates must delete the alias.
        app.clicks_apart();
        app.on_event(click_at(del1.x, del1.y));
        while let Ok(cmd) = rx.try_recv() {
            cmds.push(cmd);
        }
        assert!(
            cmds.iter().any(|cmd| matches!(
                cmd,
                MatrixCmd::Manage(ManageCmd::DeleteLocalAlias { room_id, alias })
                    if room_id == "!room:example.org" && alias == local_alias
            )),
            "second tap at same coords did not delete at {w}x{h} (many={many_aliases}): cmds={cmds:?}"
        );
    }

    // (The last address of the list is the long one.)
    let with_long_alias = || crate::matrix::RoomDetails {
        local_aliases: vec![long_alias.to_owned()],
        ..full_settings_details()
    };

    // L2 short sideways phone (41x9, 41x10, with/without key bar): the short confirmation
    // stays whole on the status row without shifting the list.
    for (w, h, key_bar) in [
        (41u16, 9u16, true),
        (41, 9, false),
        (41, 10, true),
        (41, 10, false),
        (36, 9, true),
    ] {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_key_bar(key_bar);
        let room = app.rooms[app.active].clone();
        let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
        info.details = Some(with_long_alias());
        info.on_top = OnTop::Page(SettingSubview::Addresses {
            input: LineEdit::default(),
            focus: 0,
            selected: 3,
            error: None,
            notice: None,
        });
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        app.set_window_asks(Some(About::Address(long_alias.to_owned())));
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let screen_text: String = (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        let expected_short = short_confirm(key_bar);
        assert!(
            screen_text.contains(expected_short),
            "short confirmation truncated at {w}x{h} key_bar={key_bar}:\n{screen_text}"
        );
    }

    // Narrow widths (< 36 cols): short confirmation wraps cleanly across two lines
    // without truncating or moving the delete pill between presses.
    for (w, h, key_bar, check_btn) in [
        (35u16, 20u16, false, true),
        (34, 20, false, true),
        (32, 20, false, true),
        (24, 20, false, false),
        (24, 20, true, false),
    ] {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_key_bar(key_bar);
        let room = app.rooms[app.active].clone();
        let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
        info.details = Some(with_long_alias());
        info.on_top = OnTop::Page(SettingSubview::Addresses {
            input: LineEdit::default(),
            focus: 0,
            selected: 3,
            error: None,
            notice: None,
        });
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let before = check_btn.then(|| {
            app.hits
                .rect_of(hit(Click::AddressDeleteLocal(3)))
                .expect("delete button")
        });
        app.set_window_asks(Some(About::Address(long_alias.to_owned())));
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        if let Some(before) = before {
            assert_eq!(
                app.hits.rect_of(hit(Click::AddressDeleteLocal(3))),
                Some(before),
                "delete button shifted at {w}x{h}"
            );
        }
        let buf = terminal.backend().buffer();
        let words = (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join(" ")
            .split(|c: char| c.is_whitespace() || matches!(c, '│' | '╭' | '╮' | '╰' | '╯'))
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let expected_short = short_confirm(key_bar);
        assert!(
            words.contains(expected_short),
            "short_confirm({key_bar}) cut at {w}x{h}: {words}"
        );
    }

    // When a narrow short window (24x16 + key_bar -> 4 inner rows, room=18 < 21) cannot fit
    // the wrapped confirmation without covering the field, buttons, or selected row, the
    // pending confirmation is withdrawn rather than shown truncated.
    {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_key_bar(true);
        let room = app.rooms[app.active].clone();
        let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
        info.details = Some(with_long_alias());
        info.on_top = OnTop::Page(SettingSubview::Addresses {
            input: LineEdit::default(),
            focus: 0,
            selected: 3,
            error: None,
            notice: None,
        });
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        app.set_window_asks(Some(About::Address(long_alias.to_owned())));
        let mut terminal = Terminal::new(TestBackend::new(24, 16)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert_eq!(
            app.window_asks(),
            None,
            "unreadable confirmation should be cleared at 24x16+key_bar"
        );
    }
}

/// R8 #2 + L3: both irreversible encryption warning sentences must wrap and stay whole at
/// upright phone widths (36 and 41 columns), and at short sideways heights (e.g. 41x8)
/// "cannot be undone." stays whole without being cut off mid-word.
#[test]
fn encrypt_warning_is_whole_at_phone_width() {
    use crate::lineedit::LineEdit;
    use crate::platform::Platform;

    let draw_encrypt = |w: u16, h: u16, key_bar: bool| -> (App, Rect, Vec<String>) {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_key_bar(key_bar);
        let room = app.rooms[app.active].clone();
        let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
        info.details = Some(full_settings_details());
        info.on_top = OnTop::Page(SettingSubview::EncryptConfirm {
            confirm: LineEdit::default(),
            focus: 0,
            error: None,
        });
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let top = (0..h)
            .find(|&y| {
                let row_str: String = (0..w).map(|x| buf[(x, y)].symbol()).collect();
                row_str.contains(" Turn encryption ON ")
            })
            .unwrap_or_else(|| panic!("missing Turn encryption ON popup at {w}x{h}"));
        let left = (0..w)
            .take_while(|&x| {
                let prefix: String = (0..=x).map(|c| buf[(c, top)].symbol()).collect();
                !prefix.contains(" Turn encryption ON ")
            })
            .filter(|&x| buf[(x, top)].symbol() == "╭")
            .last()
            .unwrap_or_else(|| panic!("missing popup left border at {w}x{h}"));
        let right = (left + 1..w)
            .find(|&x| buf[(x, top)].symbol() == "╮")
            .unwrap_or_else(|| panic!("missing popup right border at {w}x{h}"));
        let bottom = (top + 1..h)
            .find(|&y| buf[(left, y)].symbol() == "╰")
            .unwrap_or_else(|| panic!("missing popup bottom border at {w}x{h}"));
        let inner = Rect::new(
            left + 2,
            top + 1,
            (right - left + 1).saturating_sub(4),
            (bottom - top + 1).saturating_sub(2),
        );
        let lines: Vec<String> = (inner.y..inner.bottom())
            .map(|y| {
                (inner.x..inner.right())
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect();
        (app, inner, lines)
    };

    for (w, h) in [(36u16, 23u16), (41, 23), (60, 23), (80, 24)] {
        let (app, inner, lines) = draw_encrypt(w, h, w < 60);
        let joined = lines
            .iter()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        for sentence in [
            "Turning on encryption cannot be undone.",
            "You will not be able to turn encryption off later.",
        ] {
            assert!(
                joined.contains(sentence),
                "EncryptConfirm lost {sentence:?} at {w}x{h}:\n{}",
                lines.join("\n")
            );
        }
        assert!(
            joined.contains("Type ENCRYPT") && joined.contains("[Turn encryption on]"),
            "EncryptConfirm missing field/buttons at {w}x{h}:\n{}",
            lines.join("\n")
        );
        assert_subview_hits_inside(&app, inner, &format!("EncryptConfirm whole {w}x{h}"));
    }

    // L3: short sideways heights (3..=5 inner rows) keep "cannot be undone." whole.
    for (w, h, key_bar) in [
        (41u16, 8u16, true),
        (41, 9, true),
        (41, 8, false),
        (41, 7, false),
        (36, 8, true),
        (36, 9, true),
        (36, 7, false),
    ] {
        let (app, inner, lines) = draw_encrypt(w, h, key_bar);
        let joined = lines
            .iter()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            joined.contains("cannot be undone."),
            "EncryptConfirm cut warning at {w}x{h} key_bar={key_bar} (inner={inner:?}):\n{}",
            lines.join("\n")
        );
        assert!(
            joined.contains("Type ENCRYPT") && joined.contains("[Turn encryption on]"),
            "EncryptConfirm missing field/buttons at {w}x{h} key_bar={key_bar}:\n{}",
            lines.join("\n")
        );
        assert_subview_hits_inside(
            &app,
            inner,
            &format!("EncryptConfirm short {w}x{h} kb={key_bar}"),
        );
    }
}

#[test]
fn addresses_and_permissions_subviews_show_loading_without_details() {
    for subview in [
        SettingSubview::Addresses {
            input: crate::lineedit::LineEdit::new(),
            focus: 0,
            selected: 0,
            error: None,
            notice: None,
        },
        SettingSubview::Permissions {
            draft: crate::matrix::PermissionsEdit::default(),
            selected: 0,
            error: None,
        },
    ] {
        let mut app = App::demo();
        let mut info = InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
        info.on_top = OnTop::Page(subview);
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert!(format!("{}", terminal.backend()).contains("Loading…"));
    }
}

#[test]
fn invite_footer_mentions_tab_with_results_and_specific_enter_verb() {
    let mut form = NewPopup::new(Stage::Invite);
    form.single = true;
    form.past = Some(crate::matrix::PastMessages::Shareable);
    form.user_results.push(crate::matrix::UserMatch {
        user_id: "@bob:example.org".to_owned(),
        display_name: Some("Bob".to_owned()),
        avatar: None,
    });
    assert_eq!(footer(&form), "↑↓ pick · Tab sharing · Enter · Esc close");

    form.past = Some(crate::matrix::PastMessages::NoCrossSigning);
    assert_eq!(footer(&form), "↑↓ pick · Enter · Esc close");

    form.user_results.clear();
    assert_eq!(footer(&form), "Enter invite · Esc close");

    form.user.set("@bob:example.org");
    form.join_request = Some("@bob:example.org".to_owned());
    assert_eq!(footer(&form), "Enter accept · Esc close");
}

#[test]
fn room_info_at_80x24_leaves_two_row_toast_uncovered() {
    let mut app = App::demo();
    let room = app.rooms[app.active].clone();
    let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
    info.details = Some(full_settings_details());
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let row0_before = app.hits.rect_of(hit(Click::Row(0))).expect("row 0 before");
    let overlay_before = app.hits.rect_of(HitId::Overlay).expect("overlay before");

    app.show_toast(
        "Warning: a long waiting notice that wraps onto two lines at eighty columns so both \
         rows must stay visible beneath room info.",
    );
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let overlay = app.hits.rect_of(HitId::Overlay).expect("room info overlay");
    let row0_during = app.hits.rect_of(hit(Click::Row(0))).expect("row 0 during");
    assert_eq!(
        overlay.y, overlay_before.y,
        "room info top moved with 2-row toast"
    );
    assert_eq!(
        (row0_during.x, row0_during.y),
        (row0_before.x, row0_before.y),
        "row 0 shifted with 2-row toast"
    );
    assert!(
        overlay.bottom() <= 22,
        "room info covered row 22: {overlay:?}"
    );
    let buf = terminal.backend().buffer();
    let row_text = |y: u16| (0..80).map(|x| buf[(x, y)].symbol()).collect::<String>();
    let row22 = row_text(22);
    let row23 = row_text(23);
    assert!(
        row22.contains("Warning: a long waiting notice"),
        "row 22: {row22:?}"
    );
    assert!(row23.contains("beneath room info."), "row 23: {row23:?}");

    app.toast = None;
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let overlay_after = app.hits.rect_of(HitId::Overlay).expect("overlay after");
    let row0_after = app.hits.rect_of(hit(Click::Row(0))).expect("row 0 after");
    assert_eq!(
        overlay_after.y, overlay_before.y,
        "room info top moved after toast cleared"
    );
    assert_eq!(
        (row0_after.x, row0_after.y),
        (row0_before.x, row0_before.y),
        "row 0 shifted after toast cleared"
    );
}

#[test]
fn join_request_reasons_are_bounded_and_unselected_capped_at_41_cols() {
    use crate::config::Config;
    use crate::matrix::{MatrixHandle, RoomKnockRequest};
    use crate::platform::Platform;

    let huge_reason = format!(
        "{}END500 {}BEYOND500 {}",
        "word ".repeat(88),
        "x ".repeat(40),
        "extra ".repeat(11_000)
    );
    assert!(huge_reason.len() > 60 * 1024);

    let (handle, _rx) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
    app.set_platform(Platform::Browser);
    app.set_key_bar(true);
    app.rooms.push(crate::model::Room::new(
        "!room:example.org",
        "Room",
        crate::model::RoomKind::Room,
    ));
    app.active = 0;

    let mut info = InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
    let mut details = full_settings_details();
    details.knock_requests = (0..200)
        .map(|i| RoomKnockRequest {
            user_id: format!("@k{i:03}:example.org"),
            name: format!("K{i:03}"),
            reason: Some(huge_reason.clone()),
            acceptable: true,
            declinable: true,
            bannable: true,
        })
        .collect();
    let rows = {
        info.details = Some(details);
        info.rows()
    };
    let leave_idx = rows
        .iter()
        .position(|r| matches!(r, InfoRow::Leave))
        .expect("leave row");
    let knock0_idx = rows
        .iter()
        .position(|r| matches!(r, InfoRow::KnockRequest(0)))
        .expect("knock 0 row");
    let knock199_idx = rows
        .iter()
        .position(|r| matches!(r, InfoRow::KnockRequest(199)))
        .expect("knock 199 row");

    info.selected = leave_idx;
    info.reveal = true;
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    let mut terminal = Terminal::new(TestBackend::new(41, 23)).unwrap();
    let read_rows = |terminal: &Terminal<TestBackend>| {
        let buf = terminal.backend().buffer();
        (0..23)
            .map(|y| (0..41).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
    };

    // Bring `Leave` into view, then scroll down past it so unselected K000 and K001 are shown.
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    app.on_event(crate::input::InputEvent::Scroll {
        column: 20,
        row: 10,
        lines: 8,
    });
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let screen_rows = read_rows(&terminal);
    let y0 = screen_rows
        .iter()
        .position(|line| line.contains("K000"))
        .unwrap_or_else(|| panic!("K000 row missing:\n{}", screen_rows.join("\n")));
    let y1 = screen_rows
        .iter()
        .position(|line| line.contains("K001"))
        .unwrap_or_else(|| panic!("K001 row missing:\n{}", screen_rows.join("\n")));
    assert_eq!(
        y1 - y0,
        3,
        "unselected K000 should emit 1 row + 2 reason lines:\n{}",
        screen_rows.join("\n")
    );
    assert!(
        screen_rows[y0 + 2].contains('…'),
        "truncated unselected reason missing ellipsis: {:?}",
        screen_rows[y0 + 2]
    );

    // Selected knock request displays the full bounded 500-col reason, never 60 KB.
    if let Some(Modal::RoomInfo(info)) = &mut app.modal {
        info.selected = knock0_idx;
        info.reveal = true;
    }
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let mut selected_text = read_rows(&terminal).join("\n");
    // Scroll through the bounded 500-col reason (~17 wrapped lines + buttons at 41×23)
    // so both its tail and K001 immediately after it are verified.
    for _ in 0..2 {
        app.on_event(crate::input::InputEvent::Scroll {
            column: 20,
            row: 10,
            lines: 8,
        });
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        selected_text.push('\n');
        selected_text.push_str(&read_rows(&terminal).join("\n"));
    }
    assert!(
        selected_text.contains("END500"),
        "selected reason did not show bounded tail:\n{selected_text}"
    );
    assert!(
        selected_text.contains("K001"),
        "K001 did not follow K000's bounded reason:\n{selected_text}"
    );
    assert!(
        !selected_text.contains("BEYOND500"),
        "selected reason exceeded 500-col bound:\n{selected_text}"
    );
    assert!(
        !selected_text.contains("extra"),
        "selected reason leaked text beyond 500-col bound:\n{selected_text}"
    );

    // Selecting the last of 200 requests keeps scroll small (proving all 199 unselected
    // 60 KB requests stayed capped instead of expanding to thousands of lines each).
    if let Some(Modal::RoomInfo(info)) = &mut app.modal {
        info.selected = knock199_idx;
        info.reveal = true;
    }
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    match &app.modal {
        Some(Modal::RoomInfo(info)) => {
            assert!(
                info.scroll <= 200 * 3 + 50,
                "unbounded unselected knock reasons inflated scroll to {}",
                info.scroll
            );
        }
        other => panic!("expected room info modal: {other:?}"),
    }
}

#[test]
fn join_request_shows_buttons_full_reason_and_touch_hints_at_41_cols() {
    use crate::config::Config;
    use crate::input::{InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use crate::matrix::{ManageCmd, MatrixCmd, MatrixHandle, RoomKnockRequest};
    use crate::platform::Platform;

    let reason = "Please let me join to help review the weekend notes together.";
    let (handle, mut rx) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
    app.set_platform(Platform::Browser);
    app.set_key_bar(true);
    app.rooms.push(crate::model::Room::new(
        "!room:example.org",
        "Room",
        crate::model::RoomKind::Room,
    ));
    app.active = 0;
    let mut info = InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
    let mut details = full_settings_details();
    details.knock_requests = vec![RoomKnockRequest {
        user_id: "@carol:example.org".to_owned(),
        name: "Carol".to_owned(),
        reason: Some(reason.to_owned()),
        acceptable: true,
        declinable: true,
        bannable: true,
    }];
    info.details = Some(details);
    info.selected = info
        .rows()
        .iter()
        .position(|r| matches!(r, InfoRow::KnockRequest(0)))
        .expect("knock row");
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    let mut terminal = Terminal::new(TestBackend::new(41, 23)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let buf = terminal.backend().buffer();
    let words = (0..23)
        .map(|y| (0..41).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
        .split([' ', '│'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(words.contains(reason), "reason clipped at 41 cols: {words}");
    assert!(!words.contains("Del"), "phone hint mentioned Del: {words}");
    assert!(
        !words.contains("Alt-B"),
        "phone hint mentioned Alt-B: {words}"
    );
    assert!(
        words.contains("Tap accept / decline / ban"),
        "missing touch hint: {words}"
    );
    assert!(app.hits.rect_of(hit(Click::KnockAccept)).is_some());
    let decline = app
        .hits
        .rect_of(hit(Click::KnockDecline))
        .expect("decline button");
    assert!(app.hits.rect_of(hit(Click::KnockBan)).is_some());

    let click = |column: u16, row: u16| {
        InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };
    app.on_event(click(decline.x, decline.y));
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let buf = terminal.backend().buffer();
    let confirm_words = (0..23)
        .map(|y| (0..41).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
        .split([' ', '│'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        confirm_words.contains("Tap again to decline, Esc to keep"),
        "missing touch decline prompt: {confirm_words}"
    );
    assert!(
        !confirm_words.contains("Del"),
        "touch decline prompt mentioned Del: {confirm_words}"
    );
    let decline_again = app
        .hits
        .rect_of(hit(Click::KnockDecline))
        .expect("decline button after confirm");
    assert_eq!(decline_again, decline);
    app.clicks_apart();
    app.on_event(click(decline_again.x, decline_again.y));
    let mut declined = false;
    while let Ok(cmd) = rx.try_recv() {
        if matches!(
            cmd,
            MatrixCmd::Manage(ManageCmd::DeclineKnock { room_id, user_id, .. })
                if room_id == "!room:example.org" && user_id == "@carol:example.org"
        ) {
            declined = true;
        }
    }
    assert!(declined, "tapping decline twice did not decline knock");
}

/// Also the questions that Enter or a click answers on a computer.
#[test]
fn every_question_about_a_room_asks_for_a_tap_on_a_phone() {
    use crate::model::RoomKind::{Invite, Knock, Person, Room};
    let bob = || "@bob:example.org".to_owned();
    for (kind, leave) in [
        (Room, "Tap again to leave, Esc to stay"),
        (Person, "Tap again to leave, Esc to stay"),
        (Invite, "Tap again to decline, Esc to keep it"),
        (Knock, "Tap again to withdraw, Esc to keep waiting"),
    ] {
        let info = InfoPopup::new("!room:example.org", "Room", kind);
        let tap = confirm_prompt(&info, &Confirm::Leave, true);
        assert_eq!(confirm_keys(&tap), leave);
        for confirm in [
            Confirm::Leave,
            Confirm::Remove(bob()),
            Confirm::DeclineKnock(bob()),
            Confirm::Unban(bob()),
            Confirm::NewChat(bob()),
            Confirm::RemoveFromSpace("!space:example.org".into()),
            Confirm::RemoveChild("!child:example.org".into()),
        ] {
            let tap = confirm_prompt(&info, &confirm, true);
            assert!(tap.starts_with("Tap again to "), "{tap}");
            let key = confirm_prompt(&info, &confirm, false);
            let (name, rest) = key.split_once(' ').unwrap();
            assert!(matches!(name, "Enter" | "Del" | "Click"), "{key}");
            assert_eq!(tap, format!("Tap {rest}"));
        }
    }
    let mut space = InfoPopup::new("!space:example.org", "Team", Room);
    space.space = true;
    assert_eq!(
        confirm_prompt(&space, &Confirm::Leave, true),
        "Tap again to leave, Esc to stay · the rooms in it are not left"
    );
}

#[test]
fn touch_confirm_questions_never_mention_del_at_41_cols() {
    use crate::keywords::KeywordsPopup;
    use crate::lineedit::LineEdit;
    use crate::matrix::{RoomKnockRequest, RoomMember, SpaceChild, SpaceDetails};
    use crate::platform::Platform;

    let check_screen = |label: &str, app: &mut App, expected: &str, allow_delete_word: bool| {
        app.set_platform(Platform::Browser);
        app.set_key_bar(true);
        let mut terminal = Terminal::new(TestBackend::new(41, 23)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        let buf = terminal.backend().buffer();
        let raw_lines: Vec<String> = (0..23)
            .map(|y| (0..41).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect();
        let joined = raw_lines
            .join(" ")
            .split(|c: char| c.is_whitespace() || matches!(c, '│' | '╭' | '╮' | '╰' | '╯'))
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            joined.contains(expected),
            "{label}: missing expected touch prompt {expected:?}:\n{}",
            raw_lines.join("\n")
        );
        let question = crate::ui::question_words(app)
            .unwrap_or_else(|| panic!("{label}: question_words was None"));
        assert!(
            question.starts_with("Tap again"),
            "{label}: question_words={question:?} did not start with 'Tap again'"
        );
        let has_del_token = raw_lines.iter().any(|line| {
            line.split(|c: char| !c.is_alphanumeric())
                .any(|word| word == "Del")
        });
        assert!(
            !has_del_token,
            "{label}: standalone 'Del' appeared on phone screen:\n{}",
            raw_lines.join("\n")
        );
        if !allow_delete_word {
            assert!(
                !joined.contains("Del"),
                "{label}: 'Del' appeared on phone screen:\n{}",
                raw_lines.join("\n")
            );
        }

        // Desktop counterpart without key bar keeps the Del wording.
        app.set_key_bar(false);
        let desktop = crate::ui::question_words(app)
            .unwrap_or_else(|| panic!("{label}: desktop question_words was None"));
        assert!(
            desktop.starts_with("Del "),
            "{label}: desktop question_words={desktop:?} did not start with 'Del '"
        );
    };

    // 1. Confirm::Remove (member removal)
    {
        let mut app = App::demo();
        let mut info = InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
        let mut details = full_settings_details();
        details.members = vec![RoomMember {
            user_id: "@bob:example.org".into(),
            name: "Bob".into(),
            role: crate::matrix::MemberRole::User,
            power_level: 0,
            invited: false,
            banned: false,
            own: false,
            removable: true,
            bannable: true,
            unbannable: false,
            role_editable: false,
        }];
        info.details = Some(details);
        let rows = info.rows();
        info.selected = rows
            .iter()
            .position(|r| matches!(r, InfoRow::Member(0)))
            .expect("member row");
        info.reveal = true;
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        app.set_window_asks(Some(About::Row(Confirm::Remove("@bob:example.org".into()))));
        check_screen(
            "Confirm::Remove",
            &mut app,
            "Tap again to remove, Esc to keep",
            false,
        );
    }

    // 2. Confirm::Unban (banned member)
    {
        let mut app = App::demo();
        let mut info = InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
        let mut details = full_settings_details();
        details.members = vec![RoomMember {
            user_id: "@mallory:example.org".into(),
            name: "Mallory".into(),
            role: crate::matrix::MemberRole::User,
            power_level: 0,
            invited: false,
            banned: true,
            own: false,
            removable: false,
            bannable: false,
            unbannable: true,
            role_editable: false,
        }];
        info.details = Some(details);
        let rows = info.rows();
        info.selected = rows
            .iter()
            .position(|r| matches!(r, InfoRow::Member(0)))
            .expect("banned member row");
        info.reveal = true;
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        app.set_window_asks(Some(About::Row(Confirm::Unban(
            "@mallory:example.org".into(),
        ))));
        check_screen(
            "Confirm::Unban",
            &mut app,
            "Tap again to unban, Esc to keep",
            false,
        );
    }

    // 3. Confirm::RemoveChild (space child)
    {
        let mut app = App::demo();
        let mut info = InfoPopup::new("!space:example.org", "Team", crate::model::RoomKind::Room);
        info.space = true;
        let mut details = full_settings_details();
        details.space = Some(SpaceDetails {
            children: vec![SpaceChild {
                room_id: "!child:example.org".into(),
                name: "General".into(),
                joined: true,
                space: false,
                suggested: false,
                via: vec!["example.org".into()],
            }],
            more: false,
            can_edit: true,
        });
        info.details = Some(details);
        let rows = info.rows();
        info.selected = rows
            .iter()
            .position(|r| matches!(r, InfoRow::Child(0)))
            .expect("child row");
        info.reveal = true;
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        app.set_window_asks(Some(About::Row(Confirm::RemoveChild(
            "!child:example.org".into(),
        ))));
        check_screen(
            "Confirm::RemoveChild",
            &mut app,
            "Tap again to remove, Esc to keep",
            false,
        );
    }

    // 4. Confirm::DeclineKnock
    {
        let mut app = App::demo();
        let mut info = InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
        let mut details = full_settings_details();
        details.knock_requests = vec![RoomKnockRequest {
            user_id: "@carol:example.org".into(),
            name: "Carol".into(),
            reason: Some("Let me in".into()),
            acceptable: true,
            declinable: true,
            bannable: true,
        }];
        info.details = Some(details);
        let rows = info.rows();
        info.selected = rows
            .iter()
            .position(|r| matches!(r, InfoRow::KnockRequest(0)))
            .expect("knock row");
        info.reveal = true;
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        app.set_window_asks(Some(About::Row(Confirm::DeclineKnock(
            "@carol:example.org".into(),
        ))));
        check_screen(
            "Confirm::DeclineKnock",
            &mut app,
            "Tap again to decline, Esc to keep",
            false,
        );
    }

    // 5. RoomInfo Addresses local-alias delete confirmation
    {
        let mut app = App::demo();
        let mut info = InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
        info.details = Some(full_settings_details());
        info.on_top = OnTop::Page(SettingSubview::Addresses {
            input: LineEdit::default(),
            focus: 0,
            selected: 3,
            error: None,
            notice: None,
        });
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        app.set_window_asks(Some(About::Address("#local:example.org".into())));
        check_screen("About::Address", &mut app, "Tap again to confirm.", true);
    }

    // 6. Keywords removal confirmation
    {
        let mut app = App::demo();
        let mut popup = KeywordsPopup::new(Some((vec!["alpha".into(), "beta".into()], 2)));
        popup.place.selected = 1;
        app.modal = Some(Modal::Keywords(popup));
        app.set_window_asks(Some(About::Keyword("beta".into())));
        check_screen(
            "About::Keyword",
            &mut app,
            "Tap again to remove, Esc to keep",
            false,
        );
    }
}
