//! The rows of image packs, and that `Debug` tells neither the name nor the key of one; and that
//! both arrows of the notifications can be seen and clicked, on five screens of 27 to 80 columns.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::action::Action;
use crate::matrix::RoomDetails;
use crate::modal::Modal;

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
