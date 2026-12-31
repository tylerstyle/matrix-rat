//! How long messages are kept, in words; and that neither this nor the spaces that a room is in are
//! cut on a narrow screen.

use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::app::App;
use crate::manage::InfoPopup;
use crate::matrix::RoomDetails;
use crate::modal::Modal;
use crate::text::width;
use crate::ui::hit::HitId;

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
