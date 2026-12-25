//! What a list whose keys and buttons act at once remembers of its rows having changed
//! under the user's hands.
//!
//! The rule it keeps: a key or a click never acts on another entry than the one the user saw
//! highlighted, or clicked on. The highlight follows its entry; where that is gone, nobody is
//! highlighted, and nothing acts until the user has chosen ([`RowGuard::nobody`]). A click
//! that comes before the change is on the screen is not taken ([`RowGuard::unseen`]), and for
//! a moment after ([`GUARD`]) one on a line where another entry stood is not either, nor is a
//! key after a step that was meant for the list as it was.

use ratatui::layout::Rect;

use crate::time::Instant;
use crate::verify::GUARD;

/// What the user is told where a key or a click was not taken because of it.
pub const JUST_CHANGED: &str = "The list just changed: please try again";

/// The way on where nobody is highlighted.
pub const CHOOSE_ANOTHER: &str = "↑↓ choose another";

/// The row from which on nothing has changed: there is none.
const NONE_MOVED: usize = usize::MAX;

/// An entry that is not in the list any more, or not to be told from others.
const GONE: usize = usize::MAX;

/// Who stands on which line of the screen, by the number of the row.
type Places = Vec<(u16, usize)>;

#[derive(Debug, Clone)]
pub struct RowGuard {
    /// Nobody is highlighted: what was is gone, and this is where it was. Before the row of
    /// this number, that is, so that a step down goes to it and a step up to the one above.
    gap: Option<usize>,
    /// The rows are other ones than on the screen.
    unseen: bool,
    /// The next drawing may show the rows on other lines, without the user having asked.
    moving: bool,
    /// When the last change was drawn.
    seen_at: Option<Instant>,
    /// Other rows have come or gone in the last moment.
    changed: bool,
    /// Where the rows stand on the screen.
    places: Places,
    /// Where they stood before the changes of the last moment, under the numbers they have
    /// now.
    were: Places,
    /// The first row that a step can have gone to by mistake since.
    missed_from: usize,
    /// The user has gone to another row since.
    stepped: bool,
}

impl Default for RowGuard {
    fn default() -> Self {
        Self {
            gap: None,
            unseen: false,
            moving: false,
            seen_at: None,
            changed: false,
            places: Places::new(),
            were: Places::new(),
            missed_from: NONE_MOVED,
            stepped: false,
        }
    }
}

impl RowGuard {
    /// The list may have other rows now, without the user having asked for it: `before` and
    /// `after` name the entries of each. Gives back where the highlight is, which was at
    /// `at`: on the same entry, or on nobody.
    pub fn changed<T: PartialEq>(&mut self, before: &[T], after: &[T], at: usize) -> usize {
        if self.settled() {
            self.changed = false;
            self.were.clear();
            self.missed_from = NONE_MOVED;
            self.stepped = false;
        }
        // Also where the rows are the same ones: what stands above them can have grown.
        self.moving = true;
        if before == after {
            return at;
        }
        let last = after.len().saturating_sub(1);
        if before.is_empty() && self.gap.is_none() {
            // The list has just been filled: there was nothing to see, or to click on.
            return at.min(last);
        }
        let same = before.iter().zip(after).take_while(|(a, b)| a == b).count();
        let place = self.gap.unwrap_or(at).min(before.len());
        let entry = match self.gap {
            None => before.get(place),
            Some(_) => None,
        };
        let row_of = |entry: &T| after.iter().position(|other| other == entry);
        let now = entry.and_then(row_of);
        self.unseen = true;
        self.changed = true;
        for (_, row) in self.places.iter_mut().chain(&mut self.were) {
            *row = before.get(*row).and_then(row_of).unwrap_or(GONE);
        }
        // Where nothing but the highlighted entry has gone, a step goes where it is meant to.
        let only_it_went = entry.is_some()
            && now.is_none()
            && same == place
            && before.get(place + 1..) == after.get(place..);
        if !only_it_went {
            // The rows that are as they were can still be counted on, if the user was there.
            let missed = if place < same { same } else { 0 };
            self.missed_from = self.missed_from.min(missed);
        }
        if let Some(row) = now {
            return row;
        }
        // Behind the nearest one above that is still there.
        let above = before[..place].iter().rev().find_map(row_of);
        let gap = above.map_or(0, |row| row + 1);
        self.gap = Some(gap);
        gap.min(last)
    }

    /// The change of before was the list being loaded, into one that was open already: what
    /// is there may be used at once.
    pub fn loaded(&mut self) {
        self.changed = false;
        self.places.clear();
        self.were.clear();
        self.missed_from = NONE_MOVED;
    }

    /// The user goes `delta` rows on from the highlight, which was at `at`. Gives back where
    /// it is now, in a list of `len`.
    pub fn step(&mut self, at: usize, delta: isize, len: usize) -> usize {
        let Some(last) = len.checked_sub(1) else {
            return 0;
        };
        self.stepped = true;
        let to = match self.gap.take() {
            Some(gap) if delta > 0 => gap.saturating_add_signed(delta - 1),
            Some(gap) => gap.saturating_add_signed(delta),
            None => at.saturating_add_signed(delta),
        };
        to.min(last)
    }

    /// The user has pointed at a row, or a row was highlighted for them.
    pub fn chosen(&mut self) {
        self.gap = None;
        self.stepped = false;
    }

    /// The user has narrowed the list by typing: the rows have other numbers.
    pub fn narrowed(&mut self) {
        self.gap = None;
        for (_, row) in self.places.iter_mut().chain(&mut self.were) {
            *row = GONE;
        }
        if self.changed && !self.settled() {
            self.stepped = true;
            self.missed_from = 0;
        }
    }

    /// The list is drawn as it is. Where, [`Self::row_at`] is told for each of its rows.
    pub fn drawn(&mut self) {
        let before = std::mem::take(&mut self.places);
        let unseen = std::mem::take(&mut self.unseen);
        if !std::mem::take(&mut self.moving) && !unseen {
            return;
        }
        self.seen_at = Some(Instant::now());
        for place in before {
            // Two on a line are enough to tell that nobody has been there all the time.
            let there = self.were.iter().filter(|were| were.0 == place.0);
            if there.count() < 2 && !self.were.contains(&place) {
                self.were.push(place);
            }
        }
    }

    /// The row of this number is drawn here, or a button that acts on it.
    pub fn row_at(&mut self, at: Rect, row: usize) {
        self.places
            .extend((at.top()..at.bottom()).map(|y| (y, row)));
    }

    /// Nobody is highlighted: what was is gone, and the user has not chosen since.
    pub fn nobody(&self) -> bool {
        self.gap.is_some()
    }

    /// The highlighted row, which is `at` unless nobody is highlighted.
    pub fn highlighted(&self, at: usize) -> Option<usize> {
        self.gap.is_none().then_some(at)
    }

    /// The screen shows the list as it was: a click on it is not one on what is there now.
    pub fn unseen(&self) -> bool {
        self.unseen
    }

    /// Whether a key may act at once on the highlighted row, `at`.
    pub fn key_counts(&self, at: usize) -> bool {
        !self.nobody() && (!self.stepped || at < self.missed_from || self.settled())
    }

    /// Whether a click may act at once on `row`: not where another one stood a moment ago.
    pub fn click_counts(&self, row: usize) -> bool {
        let other_on = |line: u16| (self.were.iter()).any(|were| were.0 == line && were.1 != row);
        let mut lines = self.places.iter().filter(|place| place.1 == row);
        self.settled() || (!self.unseen && !lines.any(|place| other_on(place.0)))
    }

    /// The last change has been on the screen for a moment.
    fn settled(&self) -> bool {
        !self.unseen && self.seen_at.is_none_or(|at| at.elapsed() >= GUARD)
    }

    /// Any time has passed since the last change was drawn.
    #[cfg(test)]
    pub fn settle(&mut self) {
        self.unseen = false;
        self.moving = false;
        self.seen_at = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::given::GivenClock;

    /// The change from `before` to `after` with the highlight at `at`, and where it is then.
    fn change(guard: &mut RowGuard, before: &str, after: &str, at: usize) -> usize {
        let rows = |names: &str| names.chars().collect::<Vec<_>>();
        guard.changed(&rows(before), &rows(after), at)
    }

    /// The list is drawn from this line on, a line for each row.
    fn draw(guard: &mut RowGuard, top: u16, len: usize) {
        guard.drawn();
        for (row, y) in (0..len).zip(top..) {
            guard.row_at(Rect::new(3, y, 20, 1), row);
        }
    }

    /// The rows that take a click.
    fn taking(guard: &RowGuard, len: usize) -> Vec<usize> {
        (0..len).filter(|row| guard.click_counts(*row)).collect()
    }

    #[test]
    fn the_highlight_follows_its_entry() {
        for (before, after, at, now) in [
            ("abc", "abc", 1, 1),
            ("abc", "bc", 1, 0),
            ("abc", "xabc", 1, 2),
            ("abc", "cba", 0, 2),
            ("abc", "b", 1, 0),
        ] {
            let mut guard = RowGuard::default();
            assert_eq!(change(&mut guard, before, after, at), now, "{after}");
            assert!(!guard.nobody(), "{after}");
            assert_eq!(guard.highlighted(now), Some(now), "{after}");
            assert!(guard.key_counts(now), "{after}");
        }
    }

    #[test]
    fn nobody_is_highlighted_where_the_entry_is_gone_and_a_step_goes_on_from_its_place() {
        for (before, after, at, down, up) in [
            ("abc", "bc", 0, 0, 0),
            ("abc", "ac", 1, 1, 0),
            ("abc", "ab", 2, 1, 1),
            // Others above and below went too, or came.
            ("abcde", "ae", 2, 1, 0),
            ("abcde", "axe", 2, 1, 0),
            ("abc", "x", 1, 0, 0),
        ] {
            for (delta, there) in [(1, down), (-1, up)] {
                let mut guard = RowGuard::default();
                let place = change(&mut guard, before, after, at);
                assert!(place < after.len(), "{after}");
                assert!(guard.nobody() && !guard.key_counts(place), "{after}");
                assert_eq!(guard.highlighted(place), None);
                let to = guard.step(place, delta, after.len());
                assert_eq!(to, there, "{before} to {after}, by {delta}");
                assert!(!guard.nobody());
            }
        }
    }

    #[test]
    fn nobody_stays_highlighted_as_the_list_empties_and_fills() {
        let mut guard = RowGuard::default();
        assert_eq!(change(&mut guard, "ab", "", 1), 0);
        assert_eq!(guard.step(0, 1, 0), 0);
        assert!(guard.nobody());
        assert_eq!(change(&mut guard, "", "ab", 0), 0);
        assert!(guard.nobody());
        assert_eq!(change(&mut guard, "ab", "cab", 0), 0);
        assert!(guard.nobody());
        guard.chosen();
        assert!(!guard.nobody() && guard.key_counts(2));
    }

    #[test]
    fn a_list_that_is_filled_for_the_first_time_can_be_used_at_once() {
        let mut guard = RowGuard::default();
        assert_eq!(change(&mut guard, "", "abc", 0), 0);
        assert!(!guard.nobody() && !guard.unseen());
        assert!(guard.click_counts(2));
        assert_eq!(guard.step(0, 2, 3), 2);
        assert!(guard.key_counts(2));
        // One that was open with a few rows can be too, once it is drawn.
        assert_eq!(change(&mut guard, "ab", "axyb", 1), 3);
        guard.loaded();
        draw(&mut guard, 0, 4);
        assert!(guard.click_counts(3));
        assert_eq!(guard.step(3, -1, 4), 2);
        assert!(guard.key_counts(2));
        // Also what the user finds by typing.
        guard.narrowed();
        assert!(guard.key_counts(0) && guard.click_counts(0));
    }

    #[test]
    fn a_line_where_another_one_stood_takes_a_click_again_a_moment_after() {
        let clock = GivenClock::start();
        let mut guard = RowGuard::default();
        draw(&mut guard, 5, 4);
        change(&mut guard, "abcd", "abd", 0);
        // However late it is drawn.
        clock.pass(GUARD * 10);
        assert!(guard.unseen());
        assert!(taking(&guard, 3).is_empty());
        draw(&mut guard, 5, 3);
        assert!(!guard.unseen());
        // What is above the change is where it was.
        assert_eq!(taking(&guard, 3), [0, 1]);
        clock.pass(GUARD / 2);
        draw(&mut guard, 5, 3);
        assert_eq!(taking(&guard, 3), [0, 1]);
        // Another change meanwhile, further down: the first one still counts. Where nobody
        // stood, a click cannot have been meant for somebody else.
        change(&mut guard, "abd", "abdxy", 0);
        draw(&mut guard, 5, 5);
        assert_eq!(taking(&guard, 5), [0, 1, 4]);
        clock.pass(GUARD / 2);
        assert_eq!(taking(&guard, 5), [0, 1, 4]);
        clock.pass(GUARD / 2);
        assert_eq!(taking(&guard, 5), [0, 1, 2, 3, 4]);
        // And is forgotten later.
        change(&mut guard, "abdxy", "abdyx", 0);
        draw(&mut guard, 5, 5);
        assert_eq!(taking(&guard, 5), [0, 1, 2]);
    }

    #[test]
    fn a_list_that_has_moved_as_a_whole_takes_no_click_for_a_moment() {
        let clock = GivenClock::start();
        // The last one goes, or nobody does, and what is there stands a line further down.
        for after in ["abc", "abcd"] {
            let mut guard = RowGuard::default();
            draw(&mut guard, 5, 4);
            change(&mut guard, "abcd", after, 0);
            draw(&mut guard, 6, after.len());
            let still = if after.len() == 4 { vec![3] } else { vec![] };
            assert_eq!(taking(&guard, after.len()), still, "{after}");
            clock.pass(GUARD);
            assert_eq!(taking(&guard, after.len()).len(), after.len(), "{after}");
            // The user scrolls: they see where things go.
            draw(&mut guard, 4, after.len());
            assert_eq!(taking(&guard, after.len()).len(), after.len(), "{after}");
        }
        // Nor one that has come back to its line, where another one stood meanwhile.
        let mut guard = RowGuard::default();
        draw(&mut guard, 5, 2);
        for (before, after) in [("ab", "ba"), ("ba", "ab"), ("ab", "ba"), ("ba", "ab")] {
            change(&mut guard, before, after, 0);
            draw(&mut guard, 5, 2);
            assert!(taking(&guard, 2).is_empty());
            assert!(guard.were.len() <= 4);
        }
        // An update that changes nothing makes no key wait that has waited already.
        clock.pass(GUARD);
        assert_eq!(guard.step(0, 1, 2), 1);
        change(&mut guard, "ab", "ab", 1);
        draw(&mut guard, 5, 2);
        assert!(guard.key_counts(1));
        assert_eq!(taking(&guard, 2), [0, 1]);
    }

    #[test]
    fn a_step_into_rows_that_have_just_changed_waits_for_the_user_to_see_them() {
        let clock = GivenClock::start();
        // Into what has changed; or from there, wherever it goes.
        for (after, at, delta) in [
            ("axbc", 0, 1),
            ("xabc", 0, 1),
            ("xabc", 2, -1),
            ("xbc", 1, -1),
        ] {
            let mut guard = RowGuard::default();
            let now = change(&mut guard, "abc", after, at);
            assert!(guard.key_counts(now), "{after}");
            let to = guard.step(now, delta, after.len());
            assert!(!guard.key_counts(to), "{after}: {to}");
            guard.drawn();
            assert!(!guard.key_counts(to), "{after}: {to}");
            clock.pass(GUARD);
            assert!(guard.key_counts(to), "{after}: {to}");
        }
        // Not where nothing has changed between the two rows.
        let mut guard = RowGuard::default();
        change(&mut guard, "abcd", "abdx", 0);
        assert_eq!(guard.step(0, 1, 4), 1);
        assert!(guard.key_counts(1));
        // And not where the user has pointed at the row since.
        guard.step(1, 2, 4);
        assert!(!guard.key_counts(3));
        guard.chosen();
        assert!(guard.key_counts(3));
    }

    #[test]
    fn a_step_after_only_the_highlighted_entry_went_is_taken_at_its_word() {
        for (after, at) in [("bc", 0), ("ac", 1), ("ab", 2)] {
            let mut guard = RowGuard::default();
            let place = change(&mut guard, "abc", after, at);
            let to = guard.step(place, 1, 2);
            assert!(guard.key_counts(to), "{after}");
        }
        // Not where another one went with it.
        let mut guard = RowGuard::default();
        let place = change(&mut guard, "abcd", "ad", 1);
        let to = guard.step(place, 1, 2);
        assert!(!guard.key_counts(to));
    }

    #[test]
    fn what_is_typed_narrows_the_list_and_highlights_somebody_again() {
        let clock = GivenClock::start();
        let mut guard = RowGuard::default();
        draw(&mut guard, 5, 3);
        change(&mut guard, "abc", "ac", 1);
        guard.narrowed();
        assert!(!guard.nobody());
        draw(&mut guard, 5, 2);
        assert!(!guard.key_counts(0) && !guard.click_counts(0));
        clock.pass(GUARD);
        assert!(guard.key_counts(0) && guard.click_counts(0));
        guard.narrowed();
        assert!(guard.key_counts(0) && guard.click_counts(0));
    }
}
