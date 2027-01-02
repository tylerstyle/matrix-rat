//! What a window that scrolls keeps in sight, and what it keeps in place.
//!
//! The row or the field the keys act on is in sight ([`to_show`]), in a list also when the
//! window gets another height ([`keep_in_sight`]).
//!
//! A row that asks to be pressed again stays on the line of the screen it was on when it
//! was pressed: a finger that has not moved presses it again. What the question has to say
//! stands on the last lines of the window, over what is listed there; where that would
//! cover the row itself, right above the row ([`Drawn::stay`], [`question_rows`]). Room
//! info, user info and the settings draw their questions by this.
//!
//! Of the fields and buttons of a low window those are in sight that the focus or a swipe brought
//! there: [`controls`].

pub mod controls;

use std::ops::Range;

use ratatui::layout::Rect;

use crate::input::{KeyCode, KeyModifiers};

/// The text of a window that only scrolls: message details, the doctor's report, a crash
/// note, a summary, a notice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Text {
    /// The first line on the screen; the drawing keeps it within what there is.
    pub scroll: usize,
    /// Lines on the screen, as of the last draw.
    pub page: usize,
}

impl Text {
    /// Scrolls by a key, and says whether it is one that scrolls. What another key does in the
    /// window, or one of these, the window asks before.
    pub fn key(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        // The last line of one page is the first of the next.
        let page = self.page.saturating_sub(1).max(1) as isize;
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Up => self.wheel(-1),
            KeyCode::Char('k') if plain => self.wheel(-1),
            KeyCode::Down => self.wheel(1),
            KeyCode::Char('j') if plain => self.wheel(1),
            KeyCode::PageUp => self.wheel(-page),
            KeyCode::PageDown => self.wheel(page),
            KeyCode::Char(' ') if plain => self.wheel(page),
            KeyCode::Home => self.scroll = 0,
            // Brought back to the last page when drawn.
            KeyCode::End => self.scroll = usize::MAX,
            _ => return false,
        }
        true
    }

    /// Scrolls by this many lines, down with `lines` above 0.
    pub fn wheel(&mut self, lines: isize) {
        self.scroll = self.scroll.saturating_add_signed(lines);
    }

    /// The text is about to be drawn, `page` of its `total` lines. The window's title, with
    /// which lines these are where there are more.
    pub fn drawn(&mut self, page: usize, total: usize, title: &str) -> String {
        #[cfg(test)]
        DRAWN.set(true);
        self.page = page;
        self.scroll = self.scroll.min(total.saturating_sub(page));
        if total <= page {
            return title.to_owned();
        }
        let (first, last) = (self.scroll + 1, (self.scroll + page).min(total));
        format!("{title} · {first}–{last} of {total}")
    }
}

#[cfg(test)]
thread_local! {
    static DRAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a text was drawn since this was asked last: for the test that every window that is one
/// is scrolled by the wheel.
#[cfg(test)]
pub(crate) fn text_was_drawn() -> bool {
    DRAWN.take()
}

/// The first of `total` lines to show on `rows` rows so that the lines `wanted` are in
/// sight: `first`, where they are already. Of more lines than rows, the first ones.
pub fn to_show(first: usize, wanted: Range<usize>, rows: usize, total: usize) -> usize {
    let lowest = wanted.end.saturating_sub(rows).min(wanted.start);
    first
        .clamp(lowest, wanted.start)
        .min(total.saturating_sub(rows))
}

/// Whether line `at` was on the screen when a list of `total` lines was drawn last: from line
/// `first` on, on `page` rows.
pub fn was_in_sight(at: usize, first: usize, page: usize, total: usize) -> bool {
    // As it was drawn: the wheel may have gone past the end since.
    let first = first.min(total.saturating_sub(page));
    (first..first + page).contains(&at)
}

/// The last line that is to be in sight with the selected row, whose own lines end at `end`: what
/// stands below the last row of all comes into sight with it, as the keys go no further. `more_rows`:
/// whether another row comes after it.
pub fn with_the_rest(end: usize, more_rows: bool, total: usize) -> usize {
    if more_rows {
        end
    } else {
        end.max(total.saturating_sub(1))
    }
}

/// Scrolls a list of `total` entries that is about to be drawn on `rows` rows. `scroll` is
/// its first entry on the screen and `page` the number of rows it was drawn on last, which
/// this sets to `rows`. An entry may take several lines: a row is the place of one.
///
/// The `selected` entry is brought into sight where the list was asked to (`reveal`), and
/// where the number of rows is another one and the entry was in sight before. One the user
/// has scrolled away from stays away. On no rows at all, the list is left at the selected
/// entry if that was in sight, so it is there again with the next row.
pub fn keep_in_sight(
    scroll: &mut usize,
    page: &mut usize,
    reveal: &mut bool,
    selected: usize,
    rows: usize,
    total: usize,
) {
    let before = std::mem::replace(page, rows);
    let seen = was_in_sight(selected, *scroll, before, total);
    *scroll = if std::mem::take(reveal) || (before != rows && seen) {
        to_show(*scroll, selected..selected + 1, rows, total)
    } else {
        (*scroll).min(total.saturating_sub(rows))
    };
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
    fn a_text_scrolls_by_its_keys_and_stays_within_its_lines() {
        let mut text = Text::default();
        assert_eq!(text.drawn(10, 30, "Notice"), "Notice · 1–10 of 30");
        let mut press = |code, mods, title: &str| {
            assert!(text.key(code, mods), "{code:?}");
            assert_eq!(text.drawn(10, 30, "Notice"), title, "{code:?}");
        };
        let (none, ctrl) = (KeyModifiers::NONE, KeyModifiers::CONTROL);
        press(KeyCode::Down, none, "Notice · 2–11 of 30");
        press(KeyCode::Char('j'), none, "Notice · 3–12 of 30");
        press(KeyCode::Char('k'), none, "Notice · 2–11 of 30");
        press(KeyCode::Up, ctrl, "Notice · 1–10 of 30");
        press(KeyCode::Up, none, "Notice · 1–10 of 30");
        // One line of the page before stays in sight.
        press(KeyCode::PageDown, none, "Notice · 10–19 of 30");
        press(KeyCode::Char(' '), none, "Notice · 19–28 of 30");
        press(KeyCode::PageUp, none, "Notice · 10–19 of 30");
        press(KeyCode::End, none, "Notice · 21–30 of 30");
        press(KeyCode::Down, none, "Notice · 21–30 of 30");
        press(KeyCode::Home, none, "Notice · 1–10 of 30");
        for (code, mods) in [
            (KeyCode::Char('j'), ctrl),
            (KeyCode::Char('k'), KeyModifiers::ALT),
            (KeyCode::Char(' '), ctrl),
            (KeyCode::Char(' '), KeyModifiers::ALT),
            (KeyCode::Char('c'), none),
            (KeyCode::Enter, none),
            (KeyCode::Tab, none),
        ] {
            assert!(!text.key(code, mods), "{code:?}");
        }
        // Before the first draw, and where all of it fits.
        let mut text = Text::default();
        assert!(text.key(KeyCode::PageDown, none));
        assert_eq!(text.scroll, 1);
        assert_eq!(text.drawn(10, 9, "Notice"), "Notice");
        assert_eq!(text.scroll, 0);
    }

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

    /// Where a list of 20 entries goes on that was drawn on `page` rows from `scroll` on.
    fn goes_on(scroll: usize, page: usize, reveal: bool, selected: usize, rows: usize) -> usize {
        let (mut scroll, mut page, mut reveal) = (scroll, page, reveal);
        keep_in_sight(&mut scroll, &mut page, &mut reveal, selected, rows, 20);
        assert_eq!((page, reveal), (rows, false));
        scroll
    }

    #[test]
    fn a_selected_row_in_sight_stays_there_on_another_number_of_rows() {
        // Fewer rows: no further than it takes, and not at all where it is still in sight.
        assert_eq!(goes_on(3, 10, false, 12, 4), 9);
        assert_eq!(goes_on(3, 10, false, 3, 4), 3);
        assert_eq!(goes_on(3, 10, false, 6, 4), 3);
        // More rows, also up to the end of the list.
        assert_eq!(goes_on(9, 4, false, 12, 10), 9);
        assert_eq!(goes_on(16, 4, false, 19, 10), 10);
        // No room for any row, and then room again.
        assert_eq!(goes_on(3, 10, false, 12, 0), 12);
        assert_eq!(goes_on(12, 0, false, 12, 4), 12);
        assert_eq!(goes_on(19, 0, false, 19, 4), 16);
    }

    #[test]
    fn a_selected_row_out_of_sight_comes_back_only_where_the_list_is_asked_to_show_it() {
        for rows in [0, 4, 10, 12] {
            assert_eq!(goes_on(3, 10, false, 2, rows), 3);
            assert_eq!(goes_on(3, 10, false, 13, rows), 3);
        }
        assert_eq!(goes_on(3, 10, true, 2, 10), 2);
        assert_eq!(goes_on(3, 10, true, 13, 4), 10);
        // The same number of rows: only the list's end holds the wheel.
        assert_eq!(goes_on(99, 10, false, 0, 10), 10);
        assert_eq!(goes_on(3, 10, false, 0, 10), 3);
        // The wheel went past the end since the list was drawn, over the selected entry.
        assert_eq!(goes_on(99, 10, false, 12, 4), 12);
        assert_eq!(goes_on(99, 10, false, 3, 4), 16);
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
