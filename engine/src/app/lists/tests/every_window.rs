//! Every window of the inventory that lists something is in the tables of the tests, which look at
//! its keys and at what stays in sight; and where the keys scroll a text, the wheel does too.

use std::collections::BTreeSet;

use ratatui::buffer::Cell;

use super::super::super::inventory::Fixture;
use super::*;
use crate::scroll::text_was_drawn;
use crate::ui::hit::HitId;

/// So few lines that most texts do not fit: what a phone's keyboard leaves, and more.
const LOW: [u16; 2] = [9, 14];

fn windows() -> impl Iterator<Item = Fixture> {
    fixtures().into_iter().chain(extra_sweep_fixtures())
}

fn window(fixture: &Fixture) -> Seat {
    let (_, commands) = MatrixHandle::for_test();
    let seat = Seat::before(App::demo(), commands, 80);
    opened(seat, fixture.setup)
}

#[test]
fn every_window_that_lists_something_is_in_the_tables_of_the_tests() {
    let pages = |names: Vec<&'static str>| {
        let open = |name| opened_by_name(name).app.window_open();
        names.into_iter().filter_map(open).collect::<Vec<_>>()
    };
    let in_table = pages(TABLE.iter().map(|table| table.list).collect());
    let in_lists = pages(LISTS.iter().map(|list| list.name).collect());
    let mut wrong = Vec::new();
    for fixture in windows() {
        let mut seat = window(&fixture);
        let (Some(page), Some(_)) = (seat.app.window_open(), seat.app.list_keys()) else {
            continue;
        };
        let name = fixture.name;
        if !in_table.iter().any(|other| other.same_page(page)) {
            wrong.push(format!(
                "the window `{name}` lists something, as `list_keys` in engine/src/app/lists.rs \
                 says. Add a line to TABLE in engine/src/app/lists/tests.rs, by the name of a \
                 window in engine/src/app/inventory/windows.rs or filled_windows.rs that has some \
                 rows in it"
            ));
        }
        let steady = seat.app.open_place().is_some();
        if steady && !in_lists.iter().any(|other| other.same_page(page)) {
            wrong.push(format!(
                "the list of the window `{name}` is in `open_place` in engine/src/app/lists.rs. \
                 Add it to LISTS in engine/src/ui/rows_in_view.rs, filled with rows"
            ));
        }
    }
    none(&wrong);
}

/// The rows within the frame of the window, without the column of a scroll bar. Those of the whole
/// screen where it has no frame.
fn rows(seat: &mut Seat) -> Vec<Vec<Cell>> {
    let screen = seat.screen();
    let window = seat.app.hits.last_rect_of(HitId::Overlay);
    let window = window.unwrap_or(screen.area);
    let within = Rect::new(
        window.x + 1,
        window.y + 1,
        window.width.saturating_sub(3),
        window.height.saturating_sub(2),
    );
    let row = |row: Rect| row.positions().map(|at| screen[at].clone()).collect();
    within.rows().map(row).collect()
}

/// Whether Down and Up scroll a text here: all that changes with Down goes up by one row, and Up
/// brings back what was there. (In a list the highlight goes along, and a line that made way for
/// others does not come back.)
fn keys_scroll(seat: &mut Seat) -> bool {
    let before = rows(seat);
    press(seat, &[DOWN]);
    let after = rows(seat);
    press(seat, &[UP]);
    let changed: Vec<usize> = (0..before.len().min(after.len()))
        .filter(|at| before[*at] != after[*at])
        .collect();
    let up = changed.split_last().is_some_and(|(_, others)| {
        !others.is_empty() && others.iter().all(|at| after[*at] == before[*at + 1])
    });
    up && rows(seat) == before
}

/// Also one that has only a few lines in the inventory, where nothing scrolls.
#[test]
fn every_window_that_is_a_text_is_one_to_the_wheel() {
    let mut wrong = Vec::new();
    let mut texts = 0;
    for fixture in windows() {
        let mut seat = window(&fixture);
        text_was_drawn();
        seat.screen();
        if !text_was_drawn() || seat.app.modal.is_none() {
            continue;
        }
        texts += 1;
        if seat.app.modal_text().is_none() {
            wrong.push(format!(
                "the window `{}` draws a `scroll::Text`, and the wheel does not scroll it. Name \
                 the text in `modal_text` in engine/src/app/popups.rs",
                fixture.name
            ));
        }
    }
    none(&wrong);
    assert!(texts >= 6, "{texts}");
}

#[test]
fn the_wheel_scrolls_every_text_that_the_keys_scroll() {
    let mut wrong = Vec::new();
    let mut scrolled = BTreeSet::new();
    for fixture in windows() {
        for height in LOW {
            let open = || {
                let mut seat = window(&fixture);
                seat.resize(height);
                seat
            };
            if !keys_scroll(&mut open()) {
                continue;
            }
            scrolled.insert(fixture.name);
            let mut seat = open();
            let before = rows(&mut seat);
            let at = seat.app.hits.last_rect_of(HitId::Overlay);
            let at = at.unwrap_or(seat.screen().area);
            seat.app.on_event(InputEvent::Scroll {
                column: at.x + at.width / 2,
                row: at.y + at.height / 2,
                lines: 1,
            });
            if rows(&mut seat) == before {
                wrong.push(format!(
                    "Down scrolls the text of the window `{}`, and the wheel does not. Name the \
                     text in `modal_text` in engine/src/app/popups.rs",
                    fixture.name
                ));
            }
        }
    }
    none(&wrong);
    assert!(scrolled.len() >= 5, "{scrolled:?}");
}
