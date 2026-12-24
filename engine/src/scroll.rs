//! What a window that scrolls keeps in sight, and what it keeps in place.
//!
//! The row or the field the keys act on is in sight ([`to_show`]).
//!
//! A row that asks to be pressed again stays on the line of the screen it was on when it
//! was pressed: a finger that has not moved presses it again. What the question has to say
//! stands on the last lines of the window, over what is listed there; where that would
//! cover the row itself, right above the row ([`Drawn::stay`], [`question_rows`]). Room
//! info, user info and the settings draw their questions by this.

use std::ops::Range;

use ratatui::layout::Rect;

/// The first of `total` lines to show on `rows` rows so that the lines `wanted` are in
/// sight: `first`, where they are already. Of more lines than rows, the first ones.
pub fn to_show(first: usize, wanted: Range<usize>, rows: usize, total: usize) -> usize {
    let lowest = wanted.end.saturating_sub(rows).min(wanted.start);
    first
        .clamp(lowest, wanted.start)
        .min(total.saturating_sub(rows))
}

/// How a window that scrolls was drawn last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Drawn {
    /// The inside of the window.
    pub inner: Rect,
    /// The first line that was listed, below this many blank rows, and the rows both took.
    pub first: usize,
    pub blank: u16,
    pub rows: usize,
    /// The row of the inside that a question is open about. `None` without one, and until
    /// the first draw after it was asked.
    pub asked: Option<u16>,
}

/// How the row a question is about keeps its place: it stays on this row of the inside
/// where the list goes from line `first` on, below `blank` rows (there are fewer lines above
/// it now than there were).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stay {
    pub row: u16,
    pub first: usize,
    pub blank: u16,
}

impl Drawn {
    /// Where the row that is line `line` of the list goes in a window drawn like `last`
    /// before, while it asks. `None` if it has no place to keep: it was out of sight, or the
    /// window has another size now. It is brought into view then as any selected row is.
    pub fn stay(last: Option<Self>, inner: Rect, line: Option<usize>) -> Option<Stay> {
        let last = last.filter(|last| last.inner == inner)?;
        let line = line?;
        let row = last.asked.or_else(|| last.row_of(line))?;
        let first = line.saturating_sub(usize::from(row));
        Some(Stay {
            row,
            first,
            blank: row - (line - first) as u16,
        })
    }

    /// The row on which line `line` of the list was drawn, if it was in sight.
    pub fn row_of(&self, line: usize) -> Option<u16> {
        let row = line.checked_sub(self.first)? + usize::from(self.blank);
        u16::try_from(row).ok().filter(|_| row < self.rows)
    }
}

/// The rows of a window of `height` rows on which `lines` lines of a question stand: the
/// last ones, or those right above the `pressed` rows where the last ones would cover them.
/// Fewer than `lines` where neither side has room for all.
pub fn question_rows(height: u16, pressed: Range<u16>, lines: usize) -> Range<u16> {
    let lines = u16::try_from(lines).unwrap_or(u16::MAX);
    let below = height.saturating_sub(pressed.end);
    let above = pressed.start.min(height);
    if lines <= below || below >= above {
        height - lines.min(below)..height
    } else {
        above - lines.min(above)..above
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INNER: Rect = Rect::new(2, 1, 40, 10);

    #[test]
    fn what_is_wanted_is_brought_into_sight_and_nothing_else_moves() {
        // In sight already, at either end.
        assert_eq!(to_show(3, 3..4, 5, 20), 3);
        assert_eq!(to_show(3, 7..8, 5, 20), 3);
        assert_eq!(to_show(3, 8..9, 5, 20), 4);
        assert_eq!(to_show(3, 2..3, 5, 20), 2);
        // Several lines; more of them than rows.
        assert_eq!(to_show(0, 6..9, 5, 20), 4);
        assert_eq!(to_show(0, 6..14, 5, 20), 6);
        // No further than the end, and not at all where all fit.
        assert_eq!(to_show(18, 18..19, 5, 20), 15);
        assert_eq!(to_show(2, 3..4, 9, 5), 0);
        assert_eq!(to_show(2, 3..4, 0, 5), 3);
    }

    #[test]
    fn the_last_rows_are_a_questions_unless_the_pressed_row_is_there() {
        assert_eq!(question_rows(10, 3..4, 2), 8..10);
        assert_eq!(question_rows(10, 7..8, 2), 8..10);
        assert_eq!(question_rows(10, 8..9, 2), 6..8);
        assert_eq!(question_rows(10, 9..10, 1), 8..9);
        // Of several lines, like a setting with its value below it.
        assert_eq!(question_rows(10, 6..8, 3), 3..6);
        assert_eq!(question_rows(10, 3..4, 0), 10..10);
    }

    #[test]
    fn a_question_too_long_for_the_window_leaves_the_pressed_row_free() {
        assert_eq!(question_rows(4, 1..2, 4), 2..4);
        assert_eq!(question_rows(4, 2..3, 4), 0..2);
        for height in 1..12 {
            for at in 0..height {
                for lines in 0..14 {
                    let rows = question_rows(height, at..at + 1, lines);
                    assert!(
                        !rows.contains(&at),
                        "{lines} lines over row {at} of {height}"
                    );
                    assert!(rows.end <= height);
                    assert!(lines == 0 || height < 2 || !rows.is_empty());
                }
            }
        }
    }

    #[test]
    fn a_row_that_asks_stays_where_it_was_drawn() {
        let last = Drawn {
            inner: INNER,
            first: 9,
            blank: 0,
            rows: 8,
            asked: None,
        };
        let on = |row, first, blank| Some(Stay { row, first, blank });
        assert_eq!(Drawn::stay(Some(last), INNER, Some(12)), on(3, 9, 0));
        // Two lines came in above it since: it is what was drawn there that counts.
        let asked = Drawn {
            asked: Some(3),
            ..last
        };
        assert_eq!(Drawn::stay(Some(asked), INNER, Some(14)), on(3, 11, 0));
        // Or some went, more than were out of sight above.
        assert_eq!(Drawn::stay(Some(asked), INNER, Some(2)), on(3, 0, 1));
        let below = Drawn {
            first: 0,
            blank: 1,
            ..last
        };
        assert_eq!(Drawn::stay(Some(below), INNER, Some(6)), on(7, 0, 1));
        assert_eq!(Drawn::stay(Some(below), INNER, Some(7)), None);
        // The phone was turned.
        let turned = Rect::new(2, 1, 60, 6);
        assert_eq!(Drawn::stay(Some(asked), turned, Some(12)), None);
        // Out of sight, above and below what was shown; and nothing drawn yet.
        assert_eq!(Drawn::stay(Some(last), INNER, Some(8)), None);
        assert_eq!(Drawn::stay(Some(last), INNER, Some(17)), None);
        assert_eq!(Drawn::stay(Some(last), INNER, None), None);
        assert_eq!(Drawn::stay(None, INNER, Some(12)), None);
    }
}
