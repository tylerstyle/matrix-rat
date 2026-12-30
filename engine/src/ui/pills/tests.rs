use std::collections::BTreeMap;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::{Pill, close_rows_of, in_one_row, pill_row, places, rows_of};
use crate::theme::{Role, Theme};
use crate::ui::hit::{HitId, HitMap};

/// What stands on the rows of a screen that have these buttons, from the first of them in a row to
/// the last: one row where all of them stand beside each other.
pub(in crate::ui) fn rows_with(screen: &Buffer, hits: &HitMap, buttons: &[HitId]) -> Vec<String> {
    let mut rows = BTreeMap::new();
    for button in buttons {
        let at = hits.rect_of(*button).expect("a button to click");
        let (from, to) = rows.entry(at.y).or_insert((at.x, at.right()));
        (*from, *to) = ((*from).min(at.x), (*to).max(at.right()));
    }
    let row = |(y, (from, to))| (from..to).map(|x| screen[(x, y)].symbol()).collect();
    rows.into_iter().map(row).collect()
}

const LABELS: [&str; 3] = [" Copy ", " Hide ", " Clear "];
const HITS: [HitId; 3] = [
    HitId::CrashNoteCopy,
    HitId::CrashNoteHide,
    HitId::CrashNoteClear,
];

/// The rows of a window of this size with the three buttons, and what is clicked.
fn drawn(width: u16, height: u16) -> (Vec<String>, HitMap) {
    let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
    let mut hits = HitMap::default();
    let pills = [0, 1, 2].map(|at| Pill::new(LABELS[at], HITS[at]));
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            let area = frame.area();
            pill_row(frame, &mut hits, &theme, area, &pills);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let rows = (0..height)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect();
    (rows, hits)
}

#[test]
fn buttons_stand_apart_then_closer_then_are_cut() {
    for (width, row) in [
        (30, " Copy    Hide    Clear        "),
        (23, " Copy    Hide    Clear "),
        (22, " Copy   Hide   Clear  "),
        (21, " Copy   Hide   Clear "),
        // The blanks around its words go before a letter of them does.
        (20, " Copy   Hide   Clear"),
        (19, " Copy   Hide  Clear"),
        (17, " Copy  Hide Clear"),
        (14, "Copy Hide Cle…"),
        (11, "Co… Hi… Cl…"),
    ] {
        assert_eq!(drawn(width, 1).0, [row], "{width} columns");
    }
}

#[test]
fn buttons_take_the_rows_there_are_before_one_is_cut() {
    assert_eq!(rows_of(&LABELS, 23), 1);
    assert_eq!(rows_of(&LABELS, 22), 2);
    assert_eq!(rows_of(&LABELS, 13), 3);
    assert_eq!(close_rows_of(&LABELS, 21), 1);
    assert_eq!(close_rows_of(&LABELS, 20), 2);
    assert_eq!(
        drawn(22, 2).0,
        [" Copy    Hide         ", " Clear                "]
    );
    assert_eq!(
        drawn(13, 3).0,
        [" Copy        ", " Hide        ", " Clear       "]
    );
}

#[test]
fn buttons_have_the_longest_words_that_stand_in_one_row() {
    let ways = || {
        [
            vec![(1, "[Remove it]"), (2, "[Back]")],
            vec![(1, "[Remove]"), (2, "[Back]")],
        ]
    };
    // Two columns apart: they are drawn like that where the window has a row more to give.
    assert_eq!(in_one_row(ways(), 19), ways()[0]);
    assert_eq!(in_one_row(ways(), 18), ways()[1]);
    assert_eq!(in_one_row(ways(), 16), ways()[1]);
    // Nothing shorter is left to say: they stand closer, and then they are cut.
    assert_eq!(in_one_row(ways(), 15), ways()[1]);
    assert_eq!(in_one_row(ways(), 5), ways()[1]);
}

/// A button that is not there leaves a phone without the way to what it does.
#[test]
fn every_button_can_be_clicked_however_tight_it_is() {
    for height in 1..=3 {
        for width in 5..=60 {
            let (rows, hits) = drawn(width, height);
            for hit in HITS {
                let at = hits.rect_of(hit);
                assert!(
                    at.is_some_and(|at| !at.is_empty() && at.right() <= width),
                    "{width}x{height}: {hit:?} at {at:?} of {rows:?}"
                );
            }
        }
    }
}

#[test]
fn a_button_that_does_nothing_now_is_not_clicked() {
    let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
    let mut hits = HitMap::default();
    let pill = Pill {
        label: "[Save]",
        role: Role::StatusKey,
        focused: false,
        hit: None,
    };
    let mut terminal = Terminal::new(TestBackend::new(20, 1)).unwrap();
    let mut rest = Rect::default();
    terminal
        .draw(|frame| {
            let area = frame.area();
            rest = pill_row(frame, &mut hits, &theme, area, &[pill]);
        })
        .unwrap();
    assert!(hits.entries().is_empty());
    assert_eq!(rest, Rect::new(8, 0, 12, 1));
}

#[test]
fn without_a_column_for_each_the_first_buttons_stay() {
    let area = Rect::new(3, 0, 4, 1);
    let columns: Vec<u16> = places(&[6, 6, 7], area).iter().map(|at| at.x).collect();
    assert_eq!(columns, [3, 5]);
    assert!(
        places(&[6], Rect::new(0, 0, 0, 1))
            .iter()
            .all(|at| at.is_empty())
    );
    assert!(
        places(&[6, 6], Rect::new(0, 0, 0, 1))
            .iter()
            .all(|at| at.is_empty())
    );
}

#[test]
fn a_shorter_button_is_whole_where_the_row_has_room_for_it() {
    for (widths, room, cut) in [
        ([15, 8], 16, [7, 8]),
        ([11, 9], 18, [8, 9]),
        ([9, 11], 18, [9, 8]),
        // One column less, and both are cut.
        ([15, 8], 15, [7, 7]),
    ] {
        let placed = places(&widths, Rect::new(0, 0, room, 1));
        let drawn: Vec<u16> = placed.iter().map(|at| at.width).collect();
        assert_eq!(drawn, cut, "{widths:?} in {room} columns");
        assert!(placed[1].x > placed[0].right() && placed[1].right() <= room);
    }
}

#[test]
fn a_button_as_wide_as_can_be_is_placed() {
    let area = Rect::new(0, 0, u16::MAX, 1);
    assert_eq!(places(&[u16::MAX], area), [area]);
}
