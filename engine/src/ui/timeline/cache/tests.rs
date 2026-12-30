//! Kept rows are compared with fresh ones by what the random runs rely on.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::super::row::{Free, ImageRow};
use super::super::samples::message;
use super::*;
use crate::ui::hit::HitId;

fn draw(app: &mut App) {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
}

fn row(app: &mut App, at: usize) -> &mut Row {
    &mut app.row_cache.as_mut().unwrap().rows[at]
}

/// A change of a row that is not of its colours.
type Change = fn(&mut Row);

#[test]
fn code_that_waits_for_its_colours_hides_nothing_else_that_is_of_before() {
    // No other test's code: what one of them coloured is remembered.
    let code = "fn hides_nothing_else() {}";
    let mut app = App::demo();
    let open = app.open_index().unwrap();
    let mut message = message("code", "kim", code);
    message.html = Some(format!(
        "<pre><code class=\"language-rust\">{code}\n</code></pre>"
    ));
    app.rooms[open].messages.push(message);
    app.timeline_rev += 1;
    let late = crate::highlight::OutOfTime::start();
    draw(&mut app);
    drop(late);

    let rows = &app.row_cache.as_ref().unwrap().rows;
    let says_code = |row: &Row| row.line.to_string().contains(code);
    let at = rows.iter().position(says_code).unwrap();
    let plain = rows[at].clone();
    assert_eq!(outdated_row(&app), None, "its colours are all that differs");
    let changes: [(&str, Change); 5] = [
        ("what it says", |row| {
            row.line.spans.push(Span::raw("(edited)"));
        }),
        ("what a click does", |row| {
            row.hits.push((0, 1, HitId::Overlay));
        }),
        ("which message it selects", |row| row.msg = None),
        ("a picture's place", |row| {
            row.image = Some(ImageRow {
                row: 0,
                cols: 1,
                rows: 1,
            });
        }),
        ("where buttons may go", |row| row.free = Free::Nowhere),
    ];
    for (what, change) in changes {
        change(row(&mut app, at));
        assert_eq!(outdated_row(&app), Some(at), "{what}");
        *row(&mut app, at) = plain.clone();
    }

    app.timeline_rev += 1;
    draw(&mut app);
    let coloured = row(&mut app, at).clone();
    assert!(coloured != plain && without_colours(&coloured) == without_colours(&plain));
}
