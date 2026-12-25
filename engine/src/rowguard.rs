//! What a list whose keys and buttons act at once remembers of its rows having changed
//! under the user's hands.
//!
//! The rule it keeps: a key or a click never acts on another entry than the one the user saw
//! highlighted, or clicked on. The highlight follows its entry; where that is gone, nobody is
//! highlighted, and nothing acts until the user has chosen ([`RowGuard::nobody`]). A click
//! that comes before the change is on the screen is not taken ([`RowGuard::unseen`]), and for
//! a moment after ([`GUARD`]) one on a line where another entry stood is not either, nor is a
//! key after a step that was meant for the list as it was.

use std::ops::Range;

use ratatui::layout::Rect;

use crate::time::Instant;
use crate::verify::GUARD;

/// What the user is told where a key or a click was not taken because of it.
pub const JUST_CHANGED: &str = "The list just changed: please try again";

/// The way on where nobody is highlighted.
pub const CHOOSE_ANOTHER: &str = "↑↓ choose another";

/// An entry that is not in the list any more, or not to be told from others.
const GONE: usize = usize::MAX;

/// How far up from an entry that is gone the next one that is still there is looked for. Each
/// look goes through the whole list, and that may be all the members of a large room. Where
/// this many next to each other are gone, it is another list, and the place says nothing.
const NEAR: usize = 200;

/// A change of the list in the last moment.
#[derive(Debug, Clone)]
struct Change {
    /// The rows around the highlight that were its neighbours before: a step to one of them
    /// goes where it is meant to, and any other may go to a row that has just come there.
    near: Range<usize>,
    /// When it was drawn.
    seen_at: Option<Instant>,
}

/// Who stood on a line of the screen, by the number the row has now, until something else
/// was drawn there.
#[derive(Debug, Clone, Copy)]
struct Stood {
    line: u16,
    row: usize,
    until: Instant,
}

/// Whether what was drawn then has not been on the screen for a moment yet. Each change has
/// a moment of its own: however many come after it, what it moved can be used again.
fn fresh(seen_at: Option<Instant>) -> bool {
    seen_at.is_none_or(|at| at.elapsed() < GUARD)
}

#[derive(Debug, Clone, Default)]
pub struct RowGuard {
    /// Nobody is highlighted: what was is gone, and this is where it was. Before the row of
    /// this number, that is, so that a step down goes to it and a step up to the one above.
    gap: Option<usize>,
    /// The rows are other ones than on the screen.
    unseen: bool,
    /// The next drawing may show the rows on other lines, without the user having asked.
    moving: bool,
    /// Where the rows stand on the screen.
    places: Vec<(u16, usize)>,
    /// Where other ones stood a moment ago.
    were: Vec<Stood>,
    /// The latest one last, and one for each drawing at most.
    changes: Vec<Change>,
    /// The change that the step or the typing did not know of yet that brought the highlight
    /// to where it is.
    doubt: Option<Change>,
}

impl RowGuard {
    /// The list may have other rows now, without the user having asked for it: `before` and
    /// `after` name the entries of each. Gives back where the highlight is, which was at
    /// `at`: on the same entry, or on nobody.
    pub fn changed<T: PartialEq>(&mut self, before: &[T], after: &[T], at: usize) -> usize {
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
        let place = self.gap.unwrap_or(at).min(before.len());
        let entry = match self.gap {
            None => before.get(place),
            Some(_) => None,
        };
        let row_of = |entry: &T| after.iter().position(|other| other == entry);
        let now = entry.and_then(row_of);
        self.unseen = true;
        let places = self.places.iter_mut().map(|(_, row)| row);
        for row in places.chain(self.were.iter_mut().map(|stood| &mut stood.row)) {
            *row = before.get(*row).and_then(row_of).unwrap_or(GONE);
        }
        if now.is_none() {
            // Behind the nearest one above that is still there.
            let above = before[..place].iter().rev().take(NEAR).find_map(row_of);
            self.gap = Some(above.map_or(0, |row| row + 1));
        }
        let to = now.or(self.gap).unwrap_or(0);
        self.neighbours(
            place..place + usize::from(entry.is_some()),
            to..to + usize::from(now.is_some()),
            before,
            after,
        );
        to.min(last)
    }

    /// Notes which rows around the highlight have stayed next to it. It was at `was` and is at
    /// `is`: the one row, or, where nobody is highlighted, none, at its place.
    fn neighbours<T: PartialEq>(
        &mut self,
        was: Range<usize>,
        is: Range<usize>,
        before: &[T],
        after: &[T],
    ) {
        let above = before[..was.start].iter().rev();
        let above = above.zip(after[..is.start].iter().rev());
        let above = above.take_while(|(a, b)| a == b).count();
        let below = before[was.end..].iter().zip(&after[is.end..]);
        let below = below.take_while(|(a, b)| a == b).count();
        self.changes.retain(|change| fresh(change.seen_at));
        for Change { near, .. } in &mut self.changes {
            // What came before holds for its own moment, under the numbers of now. Further
            // out than this the later change says enough.
            *near = if near.start <= was.start && was.end <= near.end {
                let above = above.min(was.start - near.start);
                is.start - above..is.end + below.min(near.end - was.end)
            } else {
                0..0
            };
        }
        // Of two that are drawn together, the first one has the last word by now.
        if (self.changes.last()).is_none_or(|change| change.seen_at.is_some()) {
            self.changes.push(Change {
                near: is.start - above..is.end + below,
                seen_at: None,
            });
        }
    }

    /// The change of before was the list being loaded, into one that was open already: what
    /// is there may be used at once.
    pub fn loaded(&mut self) {
        self.places.clear();
        self.were.clear();
        self.changes.clear();
        self.doubt = None;
    }

    /// The user goes `delta` rows on from the highlight, which was at `at`. Gives back where
    /// it is now, in a list of `len`.
    pub fn step(&mut self, at: usize, delta: isize, len: usize) -> usize {
        let Some(last) = len.checked_sub(1) else {
            return 0;
        };
        let to = match self.gap.take() {
            Some(gap) if delta > 0 => gap.saturating_add_signed(delta - 1),
            Some(gap) => gap.saturating_add_signed(delta),
            None => at.saturating_add_signed(delta),
        };
        let to = to.min(last);
        let missed = (self.changes.iter().rev()).find(|change| !change.near.contains(&to));
        self.doubt = missed.cloned();
        to
    }

    /// The user has pointed at a row, or a row was highlighted for them.
    pub fn chosen(&mut self) {
        self.gap = None;
        self.doubt = None;
    }

    /// The user has narrowed the list by typing, and somebody else may be highlighted.
    pub fn narrowed(&mut self) {
        self.gap = None;
        self.doubt = self.changes.last().cloned();
        self.renumbered(0);
    }

    /// The rows from this one on have other numbers by something the user did.
    pub fn renumbered(&mut self, from: usize) {
        let places = self.places.iter_mut().map(|(_, row)| row);
        for row in places.chain(self.were.iter_mut().map(|stood| &mut stood.row)) {
            if *row >= from {
                *row = GONE;
            }
        }
    }

    /// The list is drawn as it is. Where, [`Self::row_at`] is told for each of its rows.
    pub fn drawn(&mut self) {
        self.unseen = false;
        let before = std::mem::take(&mut self.places);
        if !std::mem::take(&mut self.moving) {
            return;
        }
        let now = Instant::now();
        for change in self.changes.iter_mut().chain(&mut self.doubt) {
            change.seen_at.get_or_insert(now);
        }
        self.were.retain(|stood| fresh(Some(stood.until)));
        for (line, row) in before {
            // The last two on a line are enough: one of them is not who is there now.
            let mut there = (0..self.were.len()).filter(|at| self.were[*at].line == line);
            if let (Some(first), Some(_)) = (there.next(), there.next()) {
                self.were.remove(first);
            }
            self.were.push(Stood {
                line,
                row,
                until: now,
            });
        }
    }

    /// The row of this number is drawn here, or a button that acts on it.
    pub fn row_at(&mut self, at: Rect, row: usize) {
        for line in at.top()..at.bottom() {
            self.places.push((line, row));
            // It has not gone from here, or is back.
            self.were
                .retain(|stood| stood.line != line || stood.row != row);
        }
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

    /// Whether a key may act at once on the highlighted row.
    pub fn key_counts(&self) -> bool {
        !self.nobody() && (self.doubt.as_ref()).is_none_or(|change| !fresh(change.seen_at))
    }

    /// Whether a click may act at once on `row`: not where another one stood a moment ago.
    pub fn click_counts(&self, row: usize) -> bool {
        let other_on = |line: u16| {
            let mut there = self.were.iter().filter(|stood| stood.line == line);
            there.any(|stood| stood.row != row && fresh(Some(stood.until)))
        };
        let mut lines = self.places.iter().filter(|place| place.1 == row);
        !self.unseen && !lines.any(|place| other_on(place.0))
    }

    /// Any time has passed since the last change was drawn.
    #[cfg(test)]
    pub fn settle(&mut self) {
        self.unseen = false;
        self.moving = false;
        self.were.clear();
        self.changes.clear();
        self.doubt = None;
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
            assert!(guard.key_counts(), "{after}");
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
                assert!(guard.nobody() && !guard.key_counts(), "{after}");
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
        assert!(!guard.nobody() && guard.key_counts());
    }

    #[test]
    fn a_list_that_is_filled_for_the_first_time_can_be_used_at_once() {
        let mut guard = RowGuard::default();
        assert_eq!(change(&mut guard, "", "abc", 0), 0);
        assert!(!guard.nobody() && !guard.unseen());
        assert!(guard.click_counts(2));
        assert_eq!(guard.step(0, 2, 3), 2);
        assert!(guard.key_counts());
        // One that was open with a few rows can be too, once it is drawn.
        assert_eq!(change(&mut guard, "ab", "axyb", 1), 3);
        guard.loaded();
        draw(&mut guard, 0, 4);
        assert!(guard.click_counts(3));
        assert_eq!(guard.step(3, -1, 4), 2);
        assert!(guard.key_counts());
        // Also what the user finds by typing.
        guard.narrowed();
        assert!(guard.key_counts() && guard.click_counts(0));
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
        // Another one meanwhile comes where nobody stands any more, but somebody did a moment
        // ago; and one where nobody was: that click cannot have been meant for somebody else.
        change(&mut guard, "abd", "abdxy", 0);
        draw(&mut guard, 5, 5);
        assert_eq!(taking(&guard, 5), [0, 1, 4]);
        // The moment is that of the first change.
        clock.pass(GUARD / 2);
        assert_eq!(taking(&guard, 5), [0, 1, 2, 3, 4]);
        // The next one has its own.
        change(&mut guard, "abdxy", "abdyx", 0);
        draw(&mut guard, 5, 5);
        assert_eq!(taking(&guard, 5), [0, 1, 2]);
        clock.pass(GUARD / 2);
        assert_eq!(taking(&guard, 5), [0, 1, 2]);
        clock.pass(GUARD / 2);
        assert_eq!(taking(&guard, 5), [0, 1, 2, 3, 4]);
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
        assert!(guard.key_counts());
        assert_eq!(taking(&guard, 2), [0, 1]);
    }

    /// People join one after the other, say: each change has a moment of its own.
    #[test]
    fn a_line_and_a_step_wait_a_moment_however_many_changes_come_elsewhere() {
        let clock = GivenClock::start();
        let mut guard = RowGuard::default();
        draw(&mut guard, 5, 5);
        // The highlighted one goes and somebody comes.
        change(&mut guard, "abcxy", "dbcxy", 0);
        assert_eq!(guard.step(0, 1, 5), 0);
        draw(&mut guard, 5, 5);
        assert!(!guard.key_counts());
        assert_eq!(taking(&guard, 5), [1, 2, 3, 4]);
        for (before, after) in [("dbcxy", "dbcxyz"), ("dbcxyz", "dbcxyzw")] {
            clock.pass(GUARD / 4);
            change(&mut guard, before, before, 0);
            draw(&mut guard, 5, before.len());
            clock.pass(GUARD / 4);
            change(&mut guard, before, after, 0);
            draw(&mut guard, 5, after.len());
        }
        assert!(guard.key_counts());
        assert_eq!(taking(&guard, 7), [0, 1, 2, 3, 4, 5, 6]);
        // Into the rows that were there all the time a step goes at once, and into the last
        // ones not yet.
        assert_eq!(guard.step(0, 4, 7), 4);
        assert!(guard.key_counts());
        assert_eq!(guard.step(4, 2, 7), 6);
        assert!(!guard.key_counts());
        // The highlight that follows its entry is the user's own, whatever comes now.
        clock.pass(GUARD);
        assert!(guard.key_counts());
        let at = change(&mut guard, "dbcxyzw", "adbcxyzw", 6);
        assert_eq!(at, 7);
        assert!(guard.key_counts());
    }

    #[test]
    fn a_click_after_scrolling_counts_where_an_update_has_moved_nothing() {
        let _clock = GivenClock::start();
        let mut guard = RowGuard::default();
        draw(&mut guard, 5, 6);
        change(&mut guard, "abcdef", "abcdef", 0);
        draw(&mut guard, 5, 6);
        draw(&mut guard, 3, 6);
        assert_eq!(taking(&guard, 6), [0, 1, 2, 3, 4, 5]);
    }

    /// Nobody above is left, in a list as long as the largest rooms have members.
    #[test]
    fn a_long_list_that_is_another_one_now_is_gone_through_in_no_time() {
        let rows = |from: usize| (from..from + 100_000).collect::<Vec<_>>();
        let (before, after) = (rows(0), rows(1_000_000));
        let begun = std::time::Instant::now();
        let mut guard = RowGuard::default();
        assert_eq!(guard.changed(&before, &after, 99_999), 0);
        assert!(guard.nobody());
        assert!(begun.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn a_step_into_rows_that_have_just_changed_waits_for_the_user_to_see_them() {
        let clock = GivenClock::start();
        // To one that was no neighbour, or further on, behind it.
        for (after, at, delta) in [
            ("axbc", 0, 1),
            ("axbc", 0, 2),
            ("axbc", 2, -2),
            ("xbc", 1, -1),
        ] {
            let mut guard = RowGuard::default();
            let now = change(&mut guard, "abc", after, at);
            assert!(guard.key_counts(), "{after}");
            let to = guard.step(now, delta, after.len());
            assert!(!guard.key_counts(), "{after}: {to}");
            guard.drawn();
            assert!(!guard.key_counts(), "{after}: {to}");
            clock.pass(GUARD);
            assert!(guard.key_counts(), "{after}: {to}");
        }
        // Not to one that is next to it as before, wherever the two are now.
        for (after, at, delta) in [
            ("xabc", 0, 1),
            ("xabc", 2, -2),
            ("bc", 1, 1),
            ("bca", 2, -1),
        ] {
            let mut guard = RowGuard::default();
            let now = change(&mut guard, "abc", after, at);
            guard.step(now, delta, after.len());
            assert!(guard.key_counts(), "{after}");
        }
        let mut guard = RowGuard::default();
        change(&mut guard, "abcd", "abdx", 0);
        assert_eq!(guard.step(0, 1, 4), 1);
        assert!(guard.key_counts());
        // And not where the user has pointed at the row since.
        guard.step(1, 2, 4);
        assert!(!guard.key_counts());
        guard.chosen();
        assert!(guard.key_counts());
    }

    #[test]
    fn a_step_after_only_the_highlighted_entry_went_is_taken_at_its_word() {
        for (after, at) in [("bc", 0), ("ac", 1), ("ab", 2)] {
            let mut guard = RowGuard::default();
            let place = change(&mut guard, "abc", after, at);
            guard.step(place, 1, 2);
            assert!(guard.key_counts(), "{after}");
        }
        // Not where another one went with it.
        let mut guard = RowGuard::default();
        let place = change(&mut guard, "abcd", "ad", 1);
        guard.step(place, 1, 2);
        assert!(!guard.key_counts());
        // Nor into a row that came just before it went, further down.
        let mut guard = RowGuard::default();
        assert_eq!(change(&mut guard, "abcd", "abxcd", 0), 0);
        let place = change(&mut guard, "abxcd", "bxcd", 0);
        assert_eq!(guard.step(place, 1, 4), 0);
        assert!(guard.key_counts());
        assert_eq!(guard.step(0, 1, 4), 1);
        assert!(!guard.key_counts());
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
        assert!(!guard.key_counts() && !guard.click_counts(0));
        clock.pass(GUARD);
        assert!(guard.key_counts() && guard.click_counts(0));
        guard.narrowed();
        assert!(guard.key_counts() && guard.click_counts(0));
    }
}
