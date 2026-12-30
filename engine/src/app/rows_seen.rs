//! A click on a row is for the entry the user sees there.
//!
//! What can be clicked in a frame is known by its place in a list ([`crate::ui::hit`]), and an
//! answer of the server, another device or somebody in the room can change the list before the
//! click comes. So of every row it is noted, as it is drawn, which entry stands in it ([`names`]).
//! A click where another entry is by now is not taken. Nor is one where the row of another entry
//! stood until a moment ago ([`GUARD`]), whatever is there now: another row, a button that has come
//! up from below the list, or the same entry's button that signs it out. The user may still go by
//! what they saw. They are told to try again.
//!
//! What the user does to a list, by typing or with the wheel, they expect to see: there is no
//! such moment after it ([`App::acts`]).
//!
//! This holds for the rows of every window, for the completions and the waiting files at the
//! message box, and (without that moment) for the reactions and the answers of a poll at a message.
//! The lists whose keys act at once have a guard of their own, which holds the keys, too
//! ([`super::rowguard`]). The messages and the rooms themselves are followed to where they went
//! ([`super::drawn`]); they can be clicked at once where a window was that has gone.

mod names;

use std::hash::RandomState;

use names::Names;
use ratatui::layout::{Position, Rect};

use super::App;
use crate::rowguard::JUST_CHANGED;
use crate::time::Instant;
use crate::ui::hit::HitId;
use crate::verify::GUARD;

/// How many frames are remembered: more than are drawn within that moment.
const MOST: usize = 64;

/// Something of a frame that can be clicked.
struct Row {
    at: Rect,
    id: HitId,
    /// The entry that is seen there, if it is one of a list.
    seen: Option<u64>,
    /// The entry it was when the user had done something for the last time: until then what
    /// changed in the list may be their own doing.
    known: Option<u64>,
}

impl Row {
    /// Whether an entry of a list is seen here. (The messages move all the time, and what is part
    /// of them.)
    fn is_in_list(&self) -> bool {
        self.seen.is_some() && !names::in_message(self.id)
    }

    /// Whether this is the same thing to click as `other`, wherever the two stand.
    fn is_same(&self, other: &Self) -> bool {
        self.seen == other.seen && (self.seen.is_some() || self.id == other.id)
    }
}

/// What is on top of the others here.
fn top(rows: &[Row], place: Position) -> Option<&Row> {
    rows.iter().rev().find(|row| row.at.contains(place))
}

/// A frame that was on the screen until another one was drawn, a moment ago.
struct Frame {
    rows: Vec<Row>,
    until: Instant,
    /// It went by what the user did.
    by_user: bool,
}

impl Frame {
    fn may_be_meant(&self) -> bool {
        self.until.elapsed() < GUARD
    }
}

/// What the user has before their eyes, or had a moment ago.
#[derive(Default)]
pub(super) struct RowsSeen {
    rows: Vec<Row>,
    /// The frames before, the last one at the end. The first of them went by what others did.
    before: Vec<Frame>,
    /// The user has done something since the last frame.
    acted: bool,
    /// A list has changed since the last frame, and not by what the user did.
    by_others: bool,
    hashes: RandomState,
}

impl RowsSeen {
    /// Every row was looked at again: is it still the entry it was when the user had done
    /// something for the last time?
    fn look_for_changes(&mut self, names: &Names<'_>) {
        let changed = |row: &Row| !names::in_message(row.id) && names.of(row.id) != row.known;
        self.by_others |= self.rows.iter().any(changed);
    }

    /// `rows` are on the screen now.
    fn drawn(&mut self, rows: Vec<Row>) {
        let last = std::mem::replace(&mut self.rows, rows);
        // Where the user did nothing, nothing should have moved: also not by a line that has
        // come above the list.
        let (acted, by_others) = (self.acted, self.by_others);
        (self.acted, self.by_others) = (false, false);
        let by_user = acted && !by_others;
        self.before.retain(Frame::may_be_meant);
        let is_as_before = |(was, is): (&Row, &Row)| was.at == is.at && was.is_same(is);
        if last.len() == self.rows.len() && last.iter().zip(&self.rows).all(is_as_before) {
            return;
        }
        if self.before.is_empty() && (by_user || !last.iter().any(Row::is_in_list)) {
            return;
        }
        self.before.push(Frame {
            rows: last,
            until: Instant::now(),
            by_user,
        });
        let too_many = self.before.len().saturating_sub(MOST);
        self.before.drain(..too_many);
    }

    /// Whether a click on what was drawn at `at` as `id` is for the entry `now`, which that is
    /// by now. `in_window`: a window is open.
    fn is_meant(
        &self,
        click: Position,
        (at, id): (Rect, HitId),
        now: Option<u64>,
        in_window: bool,
    ) -> bool {
        // (A message, and with it what is part of it, has another number once it was followed.)
        let same = |row: &&Row| row.at == at && (row.id == id || names::in_message(id));
        let Some(row) = self.rows.iter().rev().find(same) else {
            return true;
        };
        if now != row.seen {
            return false;
        }
        if names::in_message(id) || (now.is_none() && !in_window) {
            return true;
        }
        // Back from frame to frame: what was on top here?
        let mut later = Some(row);
        for frame in self
            .before
            .iter()
            .rev()
            .filter(|frame| frame.may_be_meant())
        {
            let was = top(&frame.rows, click);
            let is_same_as = |other: Option<&Row>| match (was, other) {
                (Some(was), Some(other)) => was.is_same(other),
                (None, None) => true,
                (Some(_), None) | (None, Some(_)) => false,
            };
            if frame.by_user && !is_same_as(later) {
                // The user has brought here what came next, and goes by nothing older.
                return true;
            }
            if was.is_some_and(Row::is_in_list) && !is_same_as(Some(row)) {
                return false;
            }
            later = was;
        }
        true
    }
}

impl App {
    /// Does `what` with the rows of the last frame and the names their entries have now.
    fn with_rows<T>(&mut self, what: impl FnOnce(&mut RowsSeen, &Names<'_>) -> T) -> T {
        let mut rows = std::mem::take(&mut self.rows_seen);
        let hashes = rows.hashes.clone();
        let done = what(&mut rows, &Names::new(self, &hashes));
        self.rows_seen = rows;
        done
    }

    /// A frame was drawn: called at its end.
    pub(crate) fn rows_are_drawn(&mut self) {
        self.with_rows(|seen, names| {
            seen.look_for_changes(names);
            seen.drawn(names.drawn());
        });
    }

    /// An event of the user's comes: what has changed in the lists until now was not by that.
    pub(super) fn rows_before_input(&mut self) {
        self.with_rows(RowsSeen::look_for_changes);
    }

    /// The user has done something ([`App::acts`]): what the lists are like now they know, or did
    /// themselves.
    pub(super) fn rows_after_input(&mut self) {
        self.with_rows(|seen, names| {
            seen.acted = true;
            for row in &mut seen.rows {
                row.known = names.of(row.id);
            }
        });
    }

    /// Whether a click at this place is for what the user sees there. Where not, they are told.
    pub(super) fn click_is_on_what_is_seen(&mut self, column: u16, row: u16) -> bool {
        let Some(hit) = self.hits.at_rect(column, row) else {
            return true;
        };
        let in_window = self.modal.is_some();
        let meant = self.with_rows(|seen, names| {
            let click = Position::new(column, row);
            seen.is_meant(click, hit, names.of(hit.1), in_window)
        });
        if !meant {
            self.dirty = true;
            self.show_toast(JUST_CHANGED);
        }
        meant
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(RowsSeen {
    rows,
    before,
    acted,
    by_others,
    hashes
});

#[cfg(test)]
mod tests;
