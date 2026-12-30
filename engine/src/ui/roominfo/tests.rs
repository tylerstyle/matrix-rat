use super::*;
use crate::app::question::About;
use crate::manage::{OnTop, SettingSubview, confirm_keys};
use crate::matrix::{RoomDetails, RoomHistory};
use crate::modal::Modal;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use std::time::Duration;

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

/// The app with a page of the room's settings, on a phone with its key bar or in a terminal.
/// `busy` is what is being done.
pub(super) fn setting_page(page: SettingSubview, phone: bool, busy: Option<&'static str>) -> App {
    let mut app = App::demo();
    if phone {
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
    }
    let room = app.rooms[app.active].clone();
    let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
    info.details = Some(full_settings_details());
    info.busy = busy;
    info.on_top = OnTop::Page(page);
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    app
}

pub(super) fn info_of(app: &mut App) -> &mut InfoPopup {
    match &mut app.modal {
        Some(Modal::RoomInfo(info)) => info,
        other => panic!("room info is not open: {other:?}"),
    }
}

/// A page of the room's settings on a screen.
pub(super) struct Shown {
    /// What it says, as one line.
    pub(super) words: String,
    /// The place inside its frame.
    pub(super) inside: Rect,
    pub(super) screen: Buffer,
}

/// The page on a screen of this size. `None` where the screen has no room for a window.
pub(super) fn shown(app: &mut App, (width, height): (u16, u16)) -> Option<Shown> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    // The page lies on the window of the room's info. (The key bar of a phone has ground of its
    // own, but never the five rows of the lowest window.)
    let window = |pair: &[(Rect, HitId)]| match pair {
        [(_, HitId::Backdrop), (window, HitId::Overlay)] => (window.height >= 5).then_some(*window),
        _ => None,
    };
    let window = app.hits.entries().windows(2).rev().find_map(window)?;
    let inside = Rect::new(
        window.x + 2,
        window.y + 1,
        window.width - 4,
        window.height - 2,
    );
    let screen = terminal.backend().buffer().clone();
    let text: String = inside
        .rows()
        .map(|row| {
            let row: String = row.positions().map(|at| screen[at].symbol()).collect();
            row + " "
        })
        .collect();
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(Shown {
        words,
        inside,
        screen,
    })
}

pub(super) fn full_settings_details() -> RoomDetails {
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

/// The keys as without it, then what is lost, and only then what else there is to know: in a
/// room, a chat and a space. Nothing is lost with an invitation or a request to join.
#[test]
fn what_is_lost_with_a_room_comes_right_after_the_keys() {
    use crate::model::RoomKind::{Invite, Knock, Person, Room};
    let lost = Some("1 draft is lost");
    for (kind, is_space, more) in [
        (Room, false, "this device forgets the room"),
        (Person, false, "this device forgets the room"),
        (Room, true, "the rooms in it are not left"),
    ] {
        let mut info = InfoPopup::new("!room:example.org", "Room", kind);
        info.space = is_space;
        let keys = "Enter again to leave, Esc to stay";
        for (older_rooms, older) in [(false, ""), (true, " · its older versions are left, too")] {
            info.details = Some(RoomDetails {
                older_rooms,
                ..RoomDetails::default()
            });
            assert_eq!(
                info.leave_confirm(lost, false),
                format!("{keys} · 1 draft is lost{older} · {more}")
            );
            assert_eq!(
                info.leave_confirm(None, false),
                format!("{keys}{older} · {more}")
            );
        }
    }
    for kind in [Invite, Knock] {
        let info = InfoPopup::new("!room:example.org", "Room", kind);
        let words = info.leave_confirm(lost, false);
        assert_eq!(words, info.leave_confirm(None, false));
    }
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

/// The row of a room of a space had no room for its buttons on a phone, which has no Del key
/// either: nobody could take the room out of the space there.
#[test]
fn a_room_of_a_space_has_its_buttons_on_a_phone() {
    use crate::matrix::{SpaceChild, SpaceDetails};

    let child = |room_id: &str, suggested| SpaceChild {
        room_id: room_id.into(),
        name: "A room with a long name".into(),
        suggested,
        via: vec!["example.org".into()],
        ..SpaceChild::default()
    };
    let clicks = [Click::ChildOpen, Click::ChildSuggest, Click::ChildRemove];
    for (row, words) in [
        (0, [" open ", " suggest ", " remove "]),
        (1, [" preview ", " unsuggest ", " remove "]),
    ] {
        for width in 40..=100 {
            let mut app = App::demo();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(true);
            let room = app.rooms[app.active].clone();
            let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
            info.space = true;
            info.details = Some(RoomDetails {
                space: Some(SpaceDetails {
                    children: vec![child(&room.id, false), child("!else:example.org", true)],
                    more: false,
                    can_edit: true,
                }),
                ..RoomDetails::default()
            });
            info.select(InfoRow::Child(row));
            info.reveal = true;
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            for _ in 0..2 {
                terminal
                    .draw(|frame| crate::ui::draw(frame, &mut app))
                    .unwrap();
            }
            let buffer = terminal.backend().buffer();
            for (click, words) in clicks.into_iter().zip(words) {
                let at = app.hits.rect_of(hit(click)).unwrap_or_default();
                let shown: String = at.positions().map(|at| buffer[at].symbol()).collect();
                assert_eq!(shown, words, "{width} columns");
            }
        }
    }
}

/// The window of a space with `children`, whose first room is the one that is picked, as it is
/// drawn in `columns`; with a phone's key bar or without.
fn a_drawn_space(
    children: impl FnOnce(&str) -> Vec<crate::matrix::SpaceChild>,
    columns: u16,
    phone: bool,
) -> String {
    let mut app = App::demo();
    if phone {
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
    }
    let room = app.rooms[app.active].clone();
    let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
    info.space = true;
    info.details = Some(RoomDetails {
        space: Some(crate::matrix::SpaceDetails {
            children: children(&room.id),
            more: false,
            can_edit: true,
        }),
        ..RoomDetails::default()
    });
    info.select(InfoRow::Child(0));
    info.reveal = true;
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    let mut terminal = Terminal::new(TestBackend::new(columns, 60)).unwrap();
    for _ in 0..2 {
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
    }
    format!("{}", terminal.backend())
}

fn child_of_a_space(room_id: &str, name: &str) -> crate::matrix::SpaceChild {
    crate::matrix::SpaceChild {
        room_id: room_id.into(),
        name: name.into(),
        via: vec!["example.org".into()],
        ..crate::matrix::SpaceChild::default()
    }
}

/// "Tap remove" in the last line read as if a tap on the room took it out of the space. The
/// button that does it stands with the room.
#[test]
fn the_last_line_of_a_space_names_the_key_that_removes_a_room_and_no_tap() {
    let one = |room: &str| vec![child_of_a_space(room, "Tea")];
    for columns in [41, 80] {
        let shown = a_drawn_space(one, columns, true);
        assert!(shown.contains(" Enter open · Esc close "), "{shown}");
        assert!(shown.contains(" remove "), "{shown}");
    }
    let shown = a_drawn_space(one, 80, false);
    assert!(
        shown.contains(" Enter open · Del remove · Esc close "),
        "{shown}"
    );
}

/// Where the words do not fit beside the name, none of them was shown.
#[test]
fn a_room_of_a_space_says_on_a_phone_that_we_are_not_in_it() {
    let children = |room: &str| {
        let suggested = |room_id: &str, name: &str, space| crate::matrix::SpaceChild {
            suggested: true,
            space,
            ..child_of_a_space(room_id, name)
        };
        vec![
            suggested("!picked:example.org", "Picked", false),
            suggested("!tea:example.org", "Tea", false),
            suggested("!club:example.org", "Club", true),
            suggested(room, "Ours", false),
        ]
    };
    for (columns, tea, club) in [
        (
            80,
            "suggested · not joined",
            "space · suggested · not joined",
        ),
        (41, "not joined", "space · not joined"),
        (36, "not joined", "not joined"),
    ] {
        for phone in [false, true] {
            let shown = a_drawn_space(children, columns, phone);
            for (name, words) in [("Tea", tea), ("Club", club), ("Ours", "suggested")] {
                let said = shown
                    .lines()
                    .find_map(|line| line.split_once(&format!("  {name} ")))
                    .and_then(|(_, after)| after.split('│').next())
                    .map(str::trim);
                assert_eq!(said, Some(words), "{columns} columns, {name}: {shown}");
            }
        }
    }
}
