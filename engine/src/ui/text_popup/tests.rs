use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::text::Line;

use super::{TextPopup, text_popup};
use crate::app::App;
use crate::scroll;
use crate::ui::hit::HitId;
use crate::ui::pills::Pill;

/// The inside of the window on a screen of this size, with a head and 12 lines, of which
/// `scrolled` are above it. Its first row is the title's.
fn drawn(width: u16, height: u16, scrolled: usize, buttons: bool) -> (Vec<String>, App) {
    drawn_under(vec![Line::from("head")], width, height, scrolled, buttons)
}

/// The same under another head.
fn drawn_under(
    head: Vec<Line<'static>>,
    width: u16,
    height: u16,
    scrolled: usize,
    buttons: bool,
) -> (Vec<String>, App) {
    let mut app = App::demo();
    let mut lines = scroll::Text {
        scroll: scrolled,
        ..scroll::Text::default()
    };
    let pills = if buttons {
        vec![
            Pill::new(" Copy ", HitId::CrashNoteCopy),
            Pill::new(" Hide ", HitId::CrashNoteHide),
            Pill::new(" Clear ", HitId::CrashNoteClear),
        ]
    } else {
        Vec::new()
    };
    let show = TextPopup {
        width: 40,
        title: "Text",
        footer: "Esc close",
        head,
        text: (1..=12).map(|n| Line::from(format!("line {n}"))).collect(),
        pills,
    };
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            let area = frame.area();
            text_popup(frame, &mut app, area, &mut lines, show);
        })
        .unwrap();
    let Some(at) = app.hits.rect_of(HitId::Overlay) else {
        return (Vec::new(), app);
    };
    let buffer = terminal.backend().buffer();
    let rows = (at.y..at.bottom() - 1)
        .map(|y| {
            let row: String = (at.x + 1..at.right() - 1)
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            row.trim_matches([' ', '─']).to_owned()
        })
        .collect();
    (rows, app)
}

const BUTTONS: &str = "Copy    Hide    Clear";

#[test]
fn the_text_scrolls_between_what_stays_above_and_below_it() {
    let (rows, _) = drawn(60, 12, 3, true);
    let title = "Text · 4–8 of 12";
    assert_eq!(
        rows,
        [
            title, "head", "line 4", "line 5", "line 6", "line 7", "line 8", "", BUTTONS
        ]
    );
    // As far as there are lines.
    let (rows, _) = drawn(60, 12, usize::MAX, true);
    assert_eq!(rows[0], "Text · 8–12 of 12");
    assert_eq!(rows[6..], ["line 12", "", BUTTONS]);
}

#[test]
fn the_window_is_as_high_as_what_it_shows() {
    let (rows, _) = drawn(60, 40, 0, true);
    assert_eq!(rows.len(), 1 + 1 + 12 + 1 + 1);
    assert_eq!((rows[0].as_str(), rows[15].as_str()), ("Text", BUTTONS));
    let (rows, _) = drawn(60, 40, 0, false);
    assert_eq!(rows.len(), 1 + 1 + 12);
    assert_eq!(rows[13], "line 12");
}

/// On a screen too narrow for one row of them the buttons take a second one, and none is cut
/// or left out.
#[test]
fn the_buttons_get_a_second_row_where_one_is_too_narrow() {
    let (rows, _) = drawn(26, 24, 0, true);
    assert_eq!(rows[rows.len() - 3..], ["", "Copy    Hide", "Clear"]);
}

#[test]
fn a_low_window_keeps_its_buttons_and_a_line() {
    for width in [22, 26, 40, 80] {
        for height in 6..=12 {
            let (rows, app) = drawn(width, height, 0, true);
            assert!(rows.len() >= 4, "{width}x{height}: {rows:?}");
            assert_eq!(rows[1], "head", "{width}x{height}: {rows:?}");
            for hit in [
                HitId::CrashNoteCopy,
                HitId::CrashNoteHide,
                HitId::CrashNoteClear,
            ] {
                assert!(
                    app.hits.rect_of(hit).is_some(),
                    "{width}x{height}: {rows:?}"
                );
            }
        }
    }
    let (rows, _) = drawn(18, 24, 0, true);
    assert!(rows.is_empty(), "no room for a window: {rows:?}");
}

/// How many lines there are, "4–8 of 12", is said of those that are drawn.
#[test]
fn a_window_shows_the_lines_that_its_title_names() {
    for head in 0..=4 {
        for width in [22, 26, 40, 80] {
            for height in 6..=16 {
                let above = vec![Line::from("head"); head];
                let (rows, _) = drawn_under(above, width, height, 0, true);
                let lines = rows.iter().filter(|row| row.starts_with("line ")).count();
                assert!(lines > 0, "{head}, {width}x{height}: {rows:?}");
                let named = format!("Text · 1–{lines} of 12");
                assert!(
                    lines == 12 || rows[0] == named,
                    "{head}, {width}x{height}: {rows:?}"
                );
            }
        }
    }
}

/// A window that has nothing but its head keeps all of its rows for it.
#[test]
fn a_head_alone_gives_no_row_away() {
    let mut app = App::demo();
    let mut terminal = Terminal::new(TestBackend::new(30, 6)).unwrap();
    let show = TextPopup {
        width: 30,
        title: "Text",
        head: vec![Line::from("one"), Line::from("two")],
        pills: vec![Pill::new(" Cancel ", HitId::CrashNoteHide)],
        ..TextPopup::default()
    };
    terminal
        .draw(|frame| {
            let area = frame.area();
            text_popup(frame, &mut app, area, &mut scroll::Text::default(), show);
        })
        .unwrap();
    let drawn = terminal.backend().to_string();
    assert!(drawn.contains("one") && drawn.contains("two"), "{drawn}");
    assert!(app.hits.rect_of(HitId::CrashNoteHide).is_some());
}
