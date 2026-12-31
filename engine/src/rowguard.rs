//! What a list whose keys and buttons act at once remembers of its rows having changed
//! under the user's hands.
//!
//! The rule it keeps: a key or a click never acts on another entry than the one the user saw
//! highlighted, or clicked on. The highlight follows its entry; where that is gone, nobody is
//! highlighted, and nothing acts until the user has chosen ([`RowGuard::nobody`]).
//!
//! For keys, the user's own view is the measure. For a moment ([`GUARD`]) after a change is on
//! the screen they may still go by the list as it was, so that is remembered ([`Seen`]), and
//! each step is made in it too. A key acts where the same keys have led to the same entry in
//! every list the user may have before their eyes ([`RowGuard::key_counts`]).
//!
//! A click that comes before the change is on the screen is not taken
//! ([`RowGuard::unseen`]), and for the same moment after it one on a line where another entry
//! stood is not either. Whom the user meant with it is not highlighted then, so that no key acts
//! for a moment after such a click ([`RowGuard::refused`]).

use std::hash::{BuildHasher, Hash, RandomState};

use ratatui::layout::Rect;

use crate::time::Instant;
use crate::verify::GUARD;

/// What the user is told where a key or a click was not taken because of it.
pub const JUST_CHANGED: &str = "The list just changed: please try again";

/// The way on where nobody is highlighted.
pub const CHOOSE_ANOTHER: &str = "↑↓ choose another";

/// All the way up or down, in a list of any length: also in one that was longer than it is.
pub const ALL_THE_WAY: isize = isize::MAX / 2;

/// An entry that is not in the list any more, or not to be told from others.
const GONE: usize = usize::MAX;

/// How many rows up and down from the highlight are looked at: for the next entry above that
/// is still there, each look for which goes through the whole list, and for what is remembered
/// of a list. That may be all the members of a large room, with a change for each who joins.
const NEAR: usize = 200;

/// How many lists as they were are remembered, one for each drawing, and how many entries that
/// stood on one line.
const MOST: usize = 16;

/// Where the highlight is in a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cursor {
    On(usize),
    /// Nobody is highlighted: who was is gone, and this is where that was. Before the row of
    /// this number, that is, so that a step down goes to it and a step up to the one above.
    Before(usize),
}

impl Cursor {
    /// `delta` rows on in a list of `len`, or as far as that goes.
    fn step(self, delta: isize, len: usize) -> Self {
        let Some(last) = len.checked_sub(1) else {
            return self;
        };
        let to = match self {
            Self::Before(at) if delta > 0 => at.saturating_add_signed(delta - 1),
            Self::On(at) | Self::Before(at) => at.saturating_add_signed(delta),
        };
        Self::On(to.min(last))
    }
}

/// The entries of a list around a row, each as a number that says nothing about it outside of
/// the guard that made it.
#[derive(Clone, Default)]
struct Rows {
    /// The number of the first one in `near`.
    first: usize,
    near: Vec<u64>,
    /// How many there are in the whole list. None: what is in it is not known.
    len: usize,
}

/// How many only.
impl std::fmt::Debug for Rows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Rows({} of {})", self.near.len(), self.len)
    }
}

impl Rows {
    fn around<T: Hash>(list: &[T], at: usize, hashes: &RandomState) -> Self {
        let first = at.saturating_sub(NEAR);
        let near = list.iter().skip(first).take(2 * NEAR + 1);
        Self {
            first,
            near: near.map(|entry| hashes.hash_one(entry)).collect(),
            len: list.len(),
        }
    }

    fn get(&self, row: usize) -> Option<u64> {
        self.near.get(row.checked_sub(self.first)?).copied()
    }

    fn row_of(&self, entry: u64) -> Option<usize> {
        let at = self.near.iter().position(|other| *other == entry)?;
        Some(self.first + at)
    }
}

/// The list as the user saw it until a change, and where the same keys have led in it since.
#[derive(Debug, Clone)]
struct Seen {
    /// None are known where that cannot be told: no step leads to the same entry then.
    rows: Rows,
    cursor: Cursor,
    /// Whether that is the entry which is highlighted now.
    agrees: bool,
    /// When the change was drawn: a moment later nobody goes by this list any more.
    until: Option<Instant>,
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
fn fresh(drawn_at: Option<Instant>) -> bool {
    drawn_at.is_none_or(|at| at.elapsed() < GUARD)
}

#[derive(Debug, Clone, Default)]
pub struct RowGuard {
    /// The list has been on the screen. Until then nobody goes by what was in it.
    shown: bool,
    /// Nobody is highlighted, and this is where: see [`Cursor::Before`].
    gap: Option<usize>,
    /// The rows are other ones than on the screen.
    unseen: bool,
    /// The next drawing may show the rows on other lines, without the user having asked.
    moving: bool,
    /// Until when the list was on the screen as it was before the last change.
    moved_at: Option<Instant>,
    /// Since when something else is on the screen in the list's place.
    hidden_at: Option<Instant>,
    /// Where the rows stand on the screen, each once for a line.
    places: Vec<(u16, usize)>,
    /// Where other ones stood a moment ago.
    were: Vec<Stood>,
    /// The lists the user may still go by, the latest one last. The one that is on the screen
    /// is among them only if it is not the list any more.
    views: Vec<Seen>,
    /// For a moment from then on no key acts, wherever the highlight is: a click was not taken,
    /// or a page led over rows that had just been moved.
    held: Option<Instant>,
    /// The list as it is, while there are such views.
    rows: Rows,
    hashes: RandomState,
}

impl RowGuard {
    /// The list may have other rows now, without the user having asked for it: `before` and
    /// `after` name the entries of each. Gives back where the highlight is, which was at
    /// `at`: on the same entry, or on nobody.
    pub fn changed<T: Eq + Hash>(&mut self, before: &[T], after: &[T], at: usize) -> usize {
        // Also where the rows are the same ones: what stands above them can have grown.
        self.moving = true;
        if before == after {
            return at;
        }
        self.unseen = true;
        let last = after.len().saturating_sub(1);
        let cursor = self.cursor(at);
        let (Cursor::On(place) | Cursor::Before(place)) = cursor;
        let place = place.min(before.len());
        let row_of = |entry: &T| after.iter().position(|other| other == entry);
        let places = self.places.iter_mut().map(|(_, row)| row);
        for row in places.chain(self.were.iter_mut().map(|stood| &mut stood.row)) {
            *row = before.get(*row).and_then(row_of).unwrap_or(GONE);
        }
        let now = match cursor {
            // There was nobody to go, and the first one is highlighted.
            Cursor::On(_) if before.is_empty() => Some(at.min(last)),
            Cursor::On(_) => before.get(place).and_then(row_of),
            Cursor::Before(_) => None,
        };
        if now.is_none() {
            // Behind the nearest one above that is still there.
            let above = before[..place].iter().rev().take(NEAR).find_map(row_of);
            self.gap = Some(above.map_or(0, |row| row + 1));
        }
        let to = now.or(self.gap).unwrap_or(0);
        if self.shown {
            self.remember(before, cursor, place);
        }
        self.rows = Rows::around(after, to, &self.hashes);
        to.min(last)
    }

    /// Until now the list was `before`, with the highlight at `cursor`.
    fn remember<T: Hash>(&mut self, before: &[T], cursor: Cursor, place: usize) {
        self.views.retain(|seen| fresh(seen.until));
        let full = self.views.len() >= MOST;
        match self.views.last_mut() {
            // The user has seen the list of the change before this one, but not this one.
            Some(last) if last.until.is_none() => {}
            // One that is not remembered cannot be stepped in. What the highlight is on has
            // stayed the same, and that is all that is known until this change is seen.
            Some(last) if full => {
                last.rows = Rows::default();
                last.agrees &= !before.is_empty();
                last.until = None;
            }
            _ => self.views.push(Seen {
                rows: Rows::around(before, place, &self.hashes),
                cursor,
                agrees: !before.is_empty(),
                until: None,
            }),
        }
    }

    /// The change of before was the list being loaded. What was on the screen until then was
    /// no list yet, and what is there now may be used at once.
    ///
    /// Only for that: it forgets all that the user has seen. A list that has not been on the
    /// screen does not need it.
    pub fn loaded(&mut self) {
        self.places.clear();
        self.were.clear();
        self.views.clear();
        self.held = None;
        self.moved_at = None;
    }

    fn cursor(&self, at: usize) -> Cursor {
        self.gap.map_or(Cursor::On(at), Cursor::Before)
    }

    /// The user goes `delta` rows on from the highlight, which was at `at`. Gives back where
    /// it is now, in a list of `len`.
    ///
    /// Every key that means a step has to come here, also where there is no row to go to: in
    /// the list the user saw there may have been one.
    pub fn step(&mut self, at: usize, delta: isize, len: usize) -> usize {
        let to = self.cursor(at).step(delta, len);
        let now = match to {
            Cursor::On(row) => {
                self.gap = None;
                self.rows.get(row)
            }
            Cursor::Before(_) => None,
        };
        self.views.retain(|seen| fresh(seen.until));
        for seen in &mut self.views {
            seen.cursor = seen.cursor.step(delta, seen.rows.len);
            let there = match seen.cursor {
                Cursor::On(row) => seen.rows.get(row),
                Cursor::Before(_) => None,
            };
            seen.agrees = there.is_some() && there == now;
        }
        match to {
            Cursor::On(row) if len > 0 => row,
            Cursor::On(_) | Cursor::Before(_) => 0,
        }
    }

    /// The next step is by a page. That is as long as the list was high on the screen when it
    /// was drawn last: how far it goes in one that was there before is not known. Nor where the
    /// rows are the same ones, and what stands above or below them takes a line more now.
    pub fn paging(&mut self) {
        self.forget_rows();
        self.held = self.held.max(self.moved_at);
    }

    /// A click was not taken. The user has pointed at somebody, and somebody else is still
    /// highlighted: a key that comes right after it is not meant for them. Nor is one after a
    /// step, which goes on from there.
    pub fn refused(&mut self) {
        self.held = Some(Instant::now());
    }

    /// The user has pointed at this row, or it was highlighted for them. For a click,
    /// [`Self::click_counts`] was asked before: it is on the same entry in every list the user
    /// may go by, and the next step goes on from there in each.
    pub fn chosen(&mut self, row: usize) {
        self.gap = None;
        self.held = None;
        let entry = self.rows.get(row);
        for seen in &mut self.views {
            match entry.and_then(|entry| seen.rows.row_of(entry)) {
                Some(row) => seen.cursor = Cursor::On(row),
                None => seen.rows = Rows::default(),
            }
            seen.agrees = true;
        }
    }

    /// The user has narrowed the list by typing, and somebody else may be highlighted.
    pub fn narrowed(&mut self) {
        self.gap = None;
        self.renumbered(0);
        for seen in &mut self.views {
            seen.agrees = false;
        }
    }

    /// The rows from this one on have other numbers by something the user did, and the one
    /// that is highlighted stays.
    pub fn renumbered(&mut self, from: usize) {
        self.unseen = true;
        let places = self.places.iter_mut().map(|(_, row)| row);
        for row in places.chain(self.were.iter_mut().map(|stood| &mut stood.row)) {
            if *row >= from {
                *row = GONE;
            }
        }
        self.forget_rows();
    }

    /// Where a step would lead in the lists of before cannot be told any more: none leads to
    /// the same entry until the user has seen the last one of the changes.
    fn forget_rows(&mut self) {
        self.rows = Rows::default();
        for seen in &mut self.views {
            seen.rows = Rows::default();
        }
    }

    /// Something else is drawn in the list's place: what stands over it, or nothing where the
    /// window is too low for it.
    pub fn hidden(&mut self) {
        self.hidden_at.get_or_insert_with(Instant::now);
    }

    /// The list is drawn as it is. Where, [`Self::row_at`] is told for each of its rows.
    pub fn drawn(&mut self) {
        self.shown = true;
        let others = std::mem::take(&mut self.unseen);
        let hidden_at = self.hidden_at.take();
        let before = std::mem::take(&mut self.places);
        if !std::mem::take(&mut self.moving) {
            return;
        }
        let now = Instant::now();
        for seen in &mut self.views {
            seen.until.get_or_insert(now);
        }
        self.were.retain(|stood| fresh(Some(stood.until)));
        // The same rows have to be looked for again after something else was there: where they
        // stood counts as of when they went. Of other ones the user learns only now.
        let until = hidden_at.filter(|_| !others).unwrap_or(now);
        self.moved_at = self.moved_at.max(Some(until));
        if !fresh(Some(until)) {
            return;
        }
        for (line, row) in before {
            // Each once for a line, as of when it was last there.
            self.were
                .retain(|stood| stood.line != line || stood.row != row);
            let on_it = self.were.iter().filter(|stood| stood.line == line);
            if on_it.count() >= MOST
                && let Some(first) = self.were.iter().position(|stood| stood.line == line)
            {
                self.were.remove(first);
            }
            self.were.push(Stood { line, row, until });
        }
    }

    /// The row of this number is drawn here, or a button that acts on it.
    pub fn row_at(&mut self, at: Rect, row: usize) {
        for line in at.top()..at.bottom() {
            if !self.places.contains(&(line, row)) {
                self.places.push((line, row));
            }
            // It has not gone from here, or is back.
            self.were
                .retain(|stood| stood.line != line || stood.row != row);
        }
    }

    /// Nobody is highlighted until the user chooses, or [`Self::chosen`] does it for them. A step
    /// down goes to the row `at`.
    pub fn let_go(&mut self, at: usize) {
        self.gap = Some(at);
    }

    /// Nobody is highlighted: what was is gone, or [`Self::let_go`] of, and the user has not
    /// chosen since.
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

    /// Whether a key may act at once on the highlighted row: in every list the user may still
    /// go by, the same keys have led to the same entry, and they have not just clicked on
    /// another one in vain.
    pub fn key_counts(&self) -> bool {
        let agrees = |seen: &Seen| seen.agrees || !fresh(seen.until);
        let held = self.held.is_some_and(|at| fresh(Some(at)));
        !self.nobody() && !held && self.views.iter().all(agrees)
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
        self.moved_at = None;
        self.hidden_at = None;
        self.were.clear();
        self.views.clear();
        self.held = None;
    }
}

#[cfg(test)]
mod model;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::given::GivenClock;

    /// The guard of a list that the user has seen.
    fn on_screen() -> RowGuard {
        let mut guard = RowGuard::default();
        guard.drawn();
        guard
    }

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
            let mut guard = on_screen();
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
                let mut guard = on_screen();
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
        let mut guard = on_screen();
        assert_eq!(change(&mut guard, "ab", "", 1), 0);
        assert_eq!(guard.step(0, 1, 0), 0);
        assert!(guard.nobody());
        assert_eq!(change(&mut guard, "", "ab", 0), 0);
        assert!(guard.nobody());
        assert_eq!(change(&mut guard, "ab", "cab", 0), 0);
        assert!(guard.nobody());
        guard.chosen(0);
        assert!(!guard.nobody() && guard.key_counts());
    }

    #[test]
    fn a_list_that_is_filled_for_the_first_time_can_be_used_at_once() {
        let mut guard = on_screen();
        assert_eq!(change(&mut guard, "", "abc", 0), 0);
        guard.loaded();
        draw(&mut guard, 0, 3);
        assert!(!guard.nobody() && guard.key_counts());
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
        draw(&mut guard, 0, 2);
        assert!(guard.key_counts() && guard.click_counts(0));
    }

    /// The filter has found nobody so far, say.
    #[test]
    fn the_first_one_in_a_list_that_was_empty_waits_for_the_user_to_see_it() {
        let clock = GivenClock::start();
        let mut guard = on_screen();
        assert_eq!(change(&mut guard, "", "ab", 0), 0);
        assert!(!guard.nobody());
        waits_a_moment(&clock, &mut guard, "the first one");
    }

    #[test]
    fn a_line_where_another_one_stood_takes_a_click_again_a_moment_after() {
        let clock = GivenClock::start();
        let mut guard = on_screen();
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
            let mut guard = on_screen();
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
        let mut guard = on_screen();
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
        let mut guard = on_screen();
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

    /// "b" and "c" are back on the line, "c" because the user scrolls, and "a" was there first.
    #[test]
    fn a_line_forgets_nobody_because_others_who_stood_there_are_back() {
        let clock = GivenClock::start();
        let mut guard = on_screen();
        let on_the_line = |guard: &mut RowGuard, row: usize| {
            guard.drawn();
            guard.row_at(Rect::new(3, 5, 20, 1), row);
        };
        on_the_line(&mut guard, 0);
        for (before, after) in [("abc", "bca"), ("bca", "cba"), ("cba", "bca")] {
            change(&mut guard, before, after, 0);
            on_the_line(&mut guard, 0);
        }
        on_the_line(&mut guard, 1);
        assert!(!guard.click_counts(1));
        clock.pass(GUARD);
        assert!(guard.click_counts(1));
    }

    #[test]
    fn a_click_after_scrolling_counts_where_an_update_has_moved_nothing() {
        let _clock = GivenClock::start();
        let mut guard = on_screen();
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
        let mut guard = on_screen();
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
            let mut guard = on_screen();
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
            let mut guard = on_screen();
            let now = change(&mut guard, "abc", after, at);
            guard.step(now, delta, after.len());
            assert!(guard.key_counts(), "{after}");
        }
        let mut guard = on_screen();
        change(&mut guard, "abcd", "abdx", 0);
        assert_eq!(guard.step(0, 1, 4), 1);
        assert!(guard.key_counts());
        // And not where the user has pointed at the row since.
        guard.step(1, 2, 4);
        assert!(!guard.key_counts());
        guard.chosen(3);
        assert!(guard.key_counts());
        // From there a step goes on in the list as it was too: "x" was not above "d".
        let mut guard = on_screen();
        change(&mut guard, "abcd", "abcxd", 0);
        guard.chosen(4);
        assert!(guard.key_counts());
        assert_eq!(guard.step(4, -1, 5), 3);
        assert!(!guard.key_counts());
        assert_eq!(guard.step(3, -1, 5), 2);
        assert!(!guard.key_counts());
        guard.chosen(2);
        assert_eq!(guard.step(2, -1, 5), 1);
        assert!(guard.key_counts());
        // Nobody went by a list in which nothing stood where they clicked.
        guard.chosen(3);
        assert!(guard.key_counts());
        guard.step(3, -1, 5);
        assert!(!guard.key_counts());
    }

    #[test]
    fn a_step_after_only_the_highlighted_entry_went_is_taken_at_its_word() {
        for (after, at) in [("bc", 0), ("ac", 1)] {
            let mut guard = on_screen();
            let place = change(&mut guard, "abc", after, at);
            guard.step(place, 1, 2);
            assert!(guard.key_counts(), "{after}");
        }
        // Not where another one went with it.
        let mut guard = on_screen();
        let place = change(&mut guard, "abcd", "ad", 1);
        guard.step(place, 1, 2);
        assert!(!guard.key_counts());
        // Nor into a row that came just before it went, further down.
        let mut guard = on_screen();
        assert_eq!(change(&mut guard, "abcd", "abxcd", 0), 0);
        let place = change(&mut guard, "abxcd", "bxcd", 0);
        assert_eq!(guard.step(place, 1, 4), 0);
        assert!(guard.key_counts());
        assert_eq!(guard.step(0, 1, 4), 1);
        assert!(!guard.key_counts());
    }

    /// The change, and then these steps, before anything is drawn. Gives back who is
    /// highlighted.
    fn change_and_go(
        guard: &mut RowGuard,
        (before, after): (&str, &str),
        highlighted: char,
        steps: &[isize],
    ) -> char {
        let at = before.find(highlighted).unwrap();
        let mut at = change(guard, before, after, at);
        for delta in steps {
            at = guard.step(at, *delta, after.len());
        }
        after.chars().nth(at).unwrap()
    }

    /// Each is held back until the user has had a moment to see where they are.
    fn waits_a_moment(clock: &GivenClock, guard: &mut RowGuard, what: &str) {
        assert!(!guard.key_counts(), "{what}");
        guard.drawn();
        clock.pass(GUARD - std::time::Duration::from_millis(1));
        assert!(!guard.key_counts(), "{what}");
        clock.pass(std::time::Duration::from_millis(1));
        assert!(guard.key_counts(), "{what}");
    }

    #[test]
    fn a_step_to_the_first_or_last_one_that_has_just_gone_means_nobody_else() {
        let clock = GivenClock::start();
        for (before, after, at, delta) in [
            // Up from Bob to Alice, who is gone: it stays with Bob.
            ("abc", "bc", 'b', -1),
            ("ab", "a", 'a', 1),
            ("ab", "ba", 'b', -1),
        ] {
            let mut guard = on_screen();
            let there = change_and_go(&mut guard, (before, after), at, &[delta]);
            assert_eq!(there, at);
            waits_a_moment(&clock, &mut guard, after);
        }
    }

    #[test]
    fn a_step_there_and_back_around_what_has_just_come_means_nobody_else() {
        let clock = GivenClock::start();
        for (before, after, at, steps, there) in [
            // Down to the last one, down again where there was none, and up.
            ("abcd", "abcdx", 'c', &[1, 1, -1][..], 'd'),
            ("ab", "ba", 'a', &[1, -1], 'b'),
        ] {
            let mut guard = on_screen();
            let now = change_and_go(&mut guard, (before, after), at, steps);
            assert_eq!(now, there);
            waits_a_moment(&clock, &mut guard, after);
        }
    }

    #[test]
    fn a_step_back_over_the_place_of_the_one_that_is_gone_means_nobody_else() {
        let clock = GivenClock::start();
        let mut guard = on_screen();
        let now = change_and_go(&mut guard, ("abcd", "abd"), 'c', &[1, -1]);
        assert_eq!(now, 'b');
        waits_a_moment(&clock, &mut guard, "back over it");
    }

    #[test]
    fn a_step_down_after_the_last_one_went_does_not_mean_the_one_above() {
        let clock = GivenClock::start();
        let mut guard = on_screen();
        assert_eq!(change_and_go(&mut guard, ("abc", "ab"), 'c', &[1]), 'b');
        waits_a_moment(&clock, &mut guard, "down");
        // Up does.
        let mut guard = on_screen();
        assert_eq!(change_and_go(&mut guard, ("abc", "ab"), 'c', &[-1]), 'b');
        assert!(guard.key_counts());
    }

    #[test]
    fn a_step_in_the_filtered_list_goes_to_nobody_who_has_just_come() {
        let clock = GivenClock::start();
        let mut guard = on_screen();
        assert_eq!(change(&mut guard, "abcde", "abcdex", 0), 0);
        // What is typed leaves "ax".
        guard.narrowed();
        assert_eq!(guard.step(0, 1, 2), 1);
        waits_a_moment(&clock, &mut guard, "typed");
    }

    /// `T` opens and closes what stands below it, here `1` and `2`.
    #[test]
    fn a_step_below_the_settings_that_were_closed_goes_to_nobody_who_has_just_come() {
        let clock = GivenClock::start();
        let mut guard = on_screen();
        assert_eq!(change(&mut guard, "aT12bcd", "aT12bxcd", 1), 1);
        guard.renumbered(2);
        // "aTbxcd"
        assert_eq!(guard.step(1, 1, 6), 2);
        assert_eq!(guard.step(2, 1, 6), 3);
        waits_a_moment(&clock, &mut guard, "closed");
    }

    /// The room info opens, and the spaces and the details come before its first drawing.
    #[test]
    fn a_list_that_nobody_has_seen_yet_holds_back_no_key() {
        let mut guard = RowGuard::default();
        change(&mut guard, "ab", "axb", 0);
        change(&mut guard, "axb", "ayb", 0);
        assert_eq!(guard.step(0, 1, 3), 1);
        assert!(guard.key_counts());
        draw(&mut guard, 0, 3);
        assert!(guard.key_counts() && guard.click_counts(2));
        // From now on somebody has.
        change(&mut guard, "ayb", "azb", 0);
        guard.step(0, 1, 3);
        assert!(!guard.key_counts());
    }

    #[test]
    fn a_list_that_was_there_between_two_drawings_holds_back_no_key() {
        let mut guard = on_screen();
        change(&mut guard, "ab", "axb", 0);
        change(&mut guard, "axb", "ab", 0);
        assert_eq!(guard.step(0, 1, 2), 1);
        assert!(guard.key_counts());
    }

    #[test]
    fn a_step_from_the_place_of_the_one_that_is_gone_is_taken_at_its_word_later_too() {
        let clock = GivenClock::start();
        let mut guard = on_screen();
        let place = change(&mut guard, "abcd", "acd", 1);
        guard.drawn();
        clock.pass(GUARD);
        let place = change(&mut guard, "acd", "acdx", place);
        assert!(guard.nobody());
        assert_eq!(guard.step(place, 1, 4), 1);
        assert!(guard.key_counts());
    }

    /// A row and its button on one line, say.
    #[test]
    fn a_row_that_is_noted_twice_on_a_line_forgets_nobody_who_stood_there() {
        let _clock = GivenClock::start();
        let mut guard = on_screen();
        let twice = |guard: &mut RowGuard| {
            guard.drawn();
            guard.row_at(Rect::new(3, 5, 20, 1), 0);
            guard.row_at(Rect::new(15, 5, 8, 1), 0);
        };
        twice(&mut guard);
        for (before, after) in [("ab", "b"), ("b", "bc"), ("bc", "bcd")] {
            change(&mut guard, before, after, 0);
            twice(&mut guard);
            assert!(!guard.click_counts(0), "{after}");
        }
    }

    #[test]
    fn what_is_typed_narrows_the_list_and_highlights_somebody_again() {
        let clock = GivenClock::start();
        let mut guard = on_screen();
        draw(&mut guard, 5, 3);
        change(&mut guard, "abc", "ac", 1);
        guard.narrowed();
        assert!(!guard.nobody() && guard.unseen());
        draw(&mut guard, 5, 2);
        assert!(!guard.key_counts() && !guard.click_counts(0));
        clock.pass(GUARD);
        assert!(guard.key_counts() && guard.click_counts(0));
        // The rows have other numbers than on the screen, until that is drawn.
        guard.narrowed();
        assert!(guard.key_counts() && !guard.click_counts(0));
        draw(&mut guard, 5, 2);
        assert!(guard.click_counts(0));
    }

    /// Changes come faster than lists are remembered. The highlight that follows its entry can
    /// be used all the time, and no step until the last change has been seen.
    #[test]
    fn a_step_waits_and_a_highlight_does_not_where_more_changes_come_than_are_remembered() {
        let clock = GivenClock::start();
        let mut guard = on_screen();
        let tick = std::time::Duration::from_millis(10);
        let mut list = "ab".to_owned();
        for n in 0..3 * MOST {
            let after = if n % 2 == 0 { "axb" } else { "ab" };
            assert_eq!(change(&mut guard, &list, after, 0), 0);
            after.clone_into(&mut list);
            draw(&mut guard, 5, after.len());
            assert!(guard.key_counts() && guard.views.len() <= MOST);
            clock.pass(tick);
        }
        assert_eq!(list, "ab");
        // The one before had "x" there. That is not remembered, and so nothing is taken.
        assert_eq!(guard.step(0, 1, 2), 1);
        assert!(!guard.key_counts());
        clock.pass(GUARD - tick * 2);
        assert!(!guard.key_counts());
        clock.pass(tick);
        assert!(guard.key_counts());
    }

    /// All the members of a large room, with somebody joining for each drawing: of each list
    /// only what is near the highlight is looked at.
    #[test]
    fn of_a_long_list_what_is_near_the_highlight_is_remembered() {
        let clock = GivenClock::start();
        let mut guard = on_screen();
        let mut list: Vec<usize> = (0..100_000).collect();
        let at = 50_000;
        let mut guard_took = std::time::Duration::ZERO;
        for joined in 0..MOST {
            let before = list.clone();
            list.push(1_000_000 + joined);
            let begun = std::time::Instant::now();
            assert_eq!(guard.changed(&before, &list, at), at);
            guard.drawn();
            guard_took += begun.elapsed();
            clock.pass(std::time::Duration::from_millis(1));
        }
        println!("{MOST} changes in a list of 100,000: {guard_took:?}");
        assert_eq!(guard.views.len(), MOST);
        assert!(
            guard
                .views
                .iter()
                .all(|seen| seen.rows.near.len() <= 2 * NEAR + 1)
        );
        // There a step is taken at its word, and further away it waits.
        assert_eq!(guard.step(at, NEAR as isize, list.len()), at + NEAR);
        assert!(guard.key_counts());
        guard.step(at + NEAR, 1, list.len());
        assert!(!guard.key_counts());
        // And back.
        guard.step(at + NEAR + 1, -1, list.len());
        assert!(guard.key_counts());
    }

    /// The list is a line lower on the screen now, and a page of it a row shorter.
    #[test]
    fn a_page_waits_where_the_same_rows_have_just_been_moved() {
        let clock = GivenClock::start();
        let mut guard = on_screen();
        draw(&mut guard, 5, 5);
        change(&mut guard, "abcde", "abcde", 0);
        draw(&mut guard, 6, 4);
        assert_eq!(guard.step(0, 1, 5), 1);
        assert!(guard.key_counts());
        guard.paging();
        assert_eq!(guard.step(1, 3, 5), 4);
        assert!(!guard.key_counts());
        clock.pass(GUARD);
        assert!(guard.key_counts());
    }

    /// The list has a line more after the update, and was scrolled by a row with it.
    #[test]
    fn a_page_waits_where_it_has_just_become_longer_with_no_row_on_another_line() {
        let clock = GivenClock::start();
        let mut guard = on_screen();
        for row in 1..4 {
            guard.row_at(Rect::new(3, row, 20, 1), row.into());
        }
        change(&mut guard, "abcdef", "abcdef", 0);
        draw(&mut guard, 0, 4);
        assert_eq!(taking(&guard, 4), [0, 1, 2, 3]);
        guard.paging();
        assert_eq!(guard.step(0, 4, 6), 4);
        assert!(!guard.key_counts());
        clock.pass(GUARD);
        assert!(guard.key_counts());
    }

    #[test]
    fn a_click_that_was_not_taken_holds_the_keys_for_a_moment_or_until_one_is() {
        let clock = GivenClock::start();
        let mut guard = on_screen();
        draw(&mut guard, 5, 3);
        assert!(guard.key_counts());
        guard.refused();
        // Neither a step nor a page nor a drawing makes it shorter.
        assert_eq!(guard.step(0, 1, 3), 1);
        assert!(!guard.key_counts());
        guard.paging();
        guard.step(1, 1, 3);
        draw(&mut guard, 5, 3);
        assert!(!guard.key_counts());
        clock.pass(GUARD);
        assert!(guard.key_counts());
        guard.refused();
        guard.chosen(1);
        assert!(guard.key_counts());
    }

    #[test]
    fn the_debug_output_of_a_guard_tells_nothing_of_the_entries() {
        let mut guard = on_screen();
        change(&mut guard, "abc", "abxc", 1);
        let said = format!("{guard:?}");
        assert!(said.contains("Rows(3 of 3)"), "{said}");
        let entry = guard.rows.get(1).unwrap();
        assert!(!said.contains(&entry.to_string()), "{said}");
    }
}
