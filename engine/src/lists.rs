//! What every list has in common: the keys that move in it ([`Keys::to`]), how far each goes
//! ([`Move`]), and where the user is in it ([`Place`]). Which list has which keys is told in
//! one place, for the keys and for the browser's question which of them mean something here
//! (`App::list_move`).

use crate::input::{KeyCode, KeyModifiers};
use crate::rowguard::{ALL_THE_WAY, RowGuard};
use crate::scroll::keep_in_sight;

/// Where a key goes in a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    Up,
    Down,
    PageUp,
    PageDown,
    First,
    Last,
}

impl Move {
    /// How many rows that is, down above 0, in a list with `page` of them on the screen.
    pub fn rows(self, page: usize) -> isize {
        let page = page.max(1) as isize;
        match self {
            Self::Up => -1,
            Self::Down => 1,
            Self::PageUp => -page,
            Self::PageDown => page,
            Self::First => -ALL_THE_WAY,
            Self::Last => ALL_THE_WAY,
        }
    }

    /// The row it leads to from row `at` of `len`.
    pub fn row_from(self, at: usize, page: usize, len: usize) -> usize {
        at.saturating_add_signed(self.rows(page))
            .min(len.saturating_sub(1))
    }

    /// The same where a step goes round at the ends. A page does not.
    pub fn round_from(self, at: usize, page: usize, len: usize) -> usize {
        match self {
            Self::Up if at == 0 => len.saturating_sub(1),
            Self::Down if at + 1 >= len => 0,
            Self::Up | Self::Down | Self::PageUp | Self::PageDown | Self::First | Self::Last => {
                self.row_from(at, page, len)
            }
        }
    }

    pub fn is_page(self) -> bool {
        matches!(self, Self::PageUp | Self::PageDown)
    }
}

/// What the letters are for in the window of a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Letters {
    /// Some may do something with the highlighted row. `j` and `k` move.
    Free,
    /// Each may mean something. Home and End are the list's still.
    Taken,
    /// They are typed into a field, and Home and End move in that.
    Typed,
}

/// Which keys move in a list, besides the arrows, a page up and down, and Ctrl-N down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Keys {
    pub letters: Letters,
    /// Tab and Shift-Tab step: there is nothing else to go to.
    pub tab: bool,
    /// Ctrl-P goes up. In the palette it is the key that opened it.
    pub ctrl_p: bool,
    /// Alt-P goes up: instead of it, or because it was the only one once.
    pub alt_p: bool,
}

impl Keys {
    pub const FREE: Self = Self::with(Letters::Free);
    pub const TAKEN: Self = Self::with(Letters::Taken);
    pub const TYPED: Self = Self::with(Letters::Typed);

    const fn with(letters: Letters) -> Self {
        Self {
            letters,
            tab: false,
            ctrl_p: true,
            alt_p: false,
        }
    }

    pub const fn and_tab(self) -> Self {
        Self { tab: true, ..self }
    }

    /// Where this key goes, if it moves in such a list.
    pub fn to(self, code: KeyCode, mods: KeyModifiers) -> Option<Move> {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let letters = plain && self.letters == Letters::Free;
        let ends = self.letters != Letters::Typed;
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        let to = match code {
            KeyCode::Up if plain => Move::Up,
            KeyCode::Down if plain => Move::Down,
            KeyCode::PageUp if plain => Move::PageUp,
            KeyCode::PageDown if plain => Move::PageDown,
            KeyCode::Home if plain && ends => Move::First,
            KeyCode::End if plain && ends => Move::Last,
            KeyCode::BackTab if plain && self.tab => Move::Up,
            KeyCode::Tab if plain && self.tab => Move::Down,
            KeyCode::Char('k') if letters => Move::Up,
            KeyCode::Char('j') if letters => Move::Down,
            KeyCode::Char('p') if self.ctrl_p && mods == KeyModifiers::CONTROL => Move::Up,
            KeyCode::Char('p') if self.alt_p && mods == KeyModifiers::ALT => Move::Up,
            KeyCode::Char('n') if mods == KeyModifiers::CONTROL => Move::Down,
            _ => return None,
        };
        Some(to)
    }
}

/// Where the user is in a list of entries that take a number of lines each, all the same.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    /// The highlighted entry, which the keys act on.
    pub selected: usize,
    /// The first entry on the screen.
    pub scroll: usize,
    /// How many entries were on the screen as of the last draw: a page.
    pub page: usize,
    /// The next draw brings the highlighted entry into sight.
    pub reveal: bool,
    /// How many lines an entry took then.
    lines: usize,
    /// Lines swiped that did not come to an entry yet.
    rest: isize,
}

impl Place {
    /// A key: another one of the `len` entries is highlighted, and comes into sight. `guard`:
    /// of a list whose keys act at once and whose entries may change under the user's hands.
    pub fn go(&mut self, to: Move, len: usize, guard: Option<&mut RowGuard>) {
        self.selected = match guard {
            Some(guard) => {
                if to.is_page() {
                    guard.paging();
                }
                guard.step(self.selected, to.rows(self.page), len)
            }
            None => to.row_from(self.selected, self.page, len),
        };
        self.reveal = true;
    }

    /// This entry is highlighted, and comes into sight.
    pub fn select(&mut self, entry: usize) {
        self.selected = entry;
        self.reveal = true;
    }

    /// Whether the highlighted entry is on the screen, or will be with the next draw.
    pub fn in_sight(&self) -> bool {
        let shown = self.scroll..self.scroll + self.page;
        self.reveal || self.lines == 0 || shown.contains(&self.selected)
    }

    /// Another list, or the same one searched for something else: from the top.
    pub fn restart(&mut self) {
        self.select(0);
        self.scroll = 0;
    }

    /// Lines of the screen the notch of a wheel goes on: an entry at least.
    pub fn notch(&self) -> isize {
        self.lines.max(2) as isize
    }

    /// The wheel or a swipe goes this many lines of the screen on, down above 0, through `len`
    /// entries. What is highlighted stays.
    pub fn wheel(&mut self, lines: isize, len: usize) {
        // The other way: what is left of the way before does not count against it.
        if self.rest.signum() == -lines.signum() {
            self.rest = 0;
        }
        let entry = self.lines.max(1) as isize;
        self.rest += lines;
        let last = len.saturating_sub(self.page.max(1));
        self.scroll = self
            .scroll
            .saturating_add_signed(self.rest / entry)
            .min(last);
        self.rest %= entry;
        self.reveal = false;
    }

    /// The list is about to be drawn: `page` of its `len` entries, each on this many lines.
    pub fn show(&mut self, page: usize, lines: usize, len: usize) {
        // For the first time: whatever it opened on.
        self.reveal |= self.lines == 0;
        self.lines = lines;
        self.selected = self.selected.min(len.saturating_sub(1));
        keep_in_sight(
            &mut self.scroll,
            &mut self.page,
            &mut self.reveal,
            self.selected,
            page,
            len,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_drawn_on_no_rows_has_nothing_in_sight() {
        let mut place = Place::default();
        assert!(place.in_sight(), "before the first draw");
        place.show(0, 1, 5);
        assert!(!place.in_sight());
    }

    #[test]
    fn a_move_ends_at_the_ends_and_a_step_may_go_round() {
        let all = |at, from: fn(Move, usize, usize, usize) -> usize| {
            [
                Move::Up,
                Move::Down,
                Move::PageUp,
                Move::PageDown,
                Move::First,
                Move::Last,
            ]
            .map(|to| from(to, at, 4, 10))
        };
        assert_eq!(all(5, Move::row_from), [4, 6, 1, 9, 0, 9]);
        assert_eq!(all(0, Move::row_from), [0, 1, 0, 4, 0, 9]);
        assert_eq!(all(9, Move::row_from), [8, 9, 5, 9, 0, 9]);
        assert_eq!(all(5, Move::round_from), [4, 6, 1, 9, 0, 9]);
        assert_eq!(all(0, Move::round_from), [9, 1, 0, 4, 0, 9]);
        assert_eq!(all(9, Move::round_from), [8, 0, 5, 9, 0, 9]);
        for to in [Move::Up, Move::Down, Move::PageDown, Move::Last] {
            assert_eq!(to.row_from(0, 0, 0), 0, "{to:?}");
            assert_eq!(to.round_from(0, 0, 0), 0, "{to:?}");
        }
        // Before the first draw a page is a row.
        assert_eq!(Move::PageDown.row_from(3, 0, 10), 4);
    }

    /// A list of 20 entries drawn five at a time, each on this many lines, from the third on.
    fn drawn(lines: usize) -> Place {
        let mut place = Place::default();
        place.show(5, lines, 20);
        place.scroll = 3;
        place
    }

    #[test]
    fn the_highlighted_entry_stays_in_the_list_and_what_is_moved_to_comes_into_sight() {
        let mut place = Place::default();
        place.go(Move::Down, 0, None);
        assert_eq!(place.selected, 0);
        place.show(3, 1, 10);
        for _ in 0..3 {
            place.go(Move::PageDown, 10, None);
        }
        place.show(3, 1, 10);
        assert_eq!((place.selected, place.scroll), (9, 7));
        place.go(Move::PageUp, 10, None);
        place.show(3, 1, 10);
        assert_eq!((place.selected, place.scroll), (6, 6));
        // Scrolled by hand: the highlight is not followed.
        place.wheel(-99, 10);
        assert!(!place.in_sight());
        place.show(3, 1, 10);
        assert_eq!((place.selected, place.scroll), (6, 0));
        // The list got shorter.
        place.show(3, 1, 2);
        assert_eq!((place.selected, place.scroll), (1, 0));
        place.restart();
        assert!(place.in_sight());
        assert_eq!((place.selected, place.scroll), (0, 0));
    }

    #[test]
    fn a_swipe_goes_as_many_lines_as_the_finger_and_no_further_than_the_list() {
        let mut place = drawn(1);
        place.wheel(7, 20);
        assert_eq!(place.scroll, 10);
        place.wheel(-4, 20);
        assert_eq!(place.scroll, 6);
        place.wheel(99, 20);
        assert_eq!(place.scroll, 15);
        // Back at once, not only once the way past the end is made up for.
        place.wheel(-1, 20);
        assert_eq!(place.scroll, 14);
        place.wheel(-99, 20);
        assert_eq!(place.scroll, 0);
        assert_eq!(place.selected, 0);
    }

    #[test]
    fn a_slow_swipe_over_entries_of_two_lines_goes_as_far_as_a_fast_one() {
        let mut slow = drawn(2);
        for _ in 0..7 {
            slow.wheel(1, 20);
        }
        let mut fast = drawn(2);
        fast.wheel(7, 20);
        assert_eq!((slow.scroll, fast.scroll), (6, 6));
        // Turned round: the line left over is not made up for first.
        slow.wheel(-2, 20);
        assert_eq!(slow.scroll, 5);
        // The notch of a wheel is an entry, of however many lines, and never nothing.
        for (lines, entries) in [(1, 2), (2, 1), (3, 1), (4, 1)] {
            let mut place = drawn(lines);
            place.wheel(place.notch(), 20);
            assert_eq!(place.scroll, 3 + entries, "{lines}");
        }
    }
}
