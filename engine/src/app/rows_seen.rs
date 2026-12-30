//! A click on a row is for the entry the user sees there.
//!
//! What can be clicked in a frame is known by its place in a list ([`crate::ui::hit`]), and an
//! answer of the server, another device or somebody in the room can change the list before the
//! click comes. So of every row it is noted, as it is drawn, which entry stands in it ([`names`]).
//! A click where another entry is by now is not taken; nor is one, for the moment ([`GUARD`]) in
//! which the user may still go by the frame of before, where another entry stood in that. The user
//! is told to try again.
//!
//! What the user does to a list, by typing or with the wheel, they expect to see: there is no
//! such moment after it.
//!
//! This holds for the rows of every window, for the completions and the waiting files at the
//! message box, and (without that moment) for the reactions and the answers of a poll at a message.
//! The lists whose keys act at once have a guard of their own, which holds the keys, too
//! ([`super::rowguard`]). The messages and the rooms themselves are followed to where they went
//! ([`super::drawn`]).

mod names;

use std::hash::RandomState;

use names::Names;
use ratatui::layout::{Position, Rect};

use super::App;
use crate::rowguard::JUST_CHANGED;
use crate::time::Instant;
use crate::ui::hit::HitId;
use crate::verify::GUARD;

/// How many rows that stood somewhere a moment ago are remembered: more than a list that changes
/// all the time brings within that moment.
const MOST: usize = 1024;

/// A row of the last frame.
struct Row {
    at: Rect,
    id: HitId,
    /// The entry that is seen there.
    seen: u64,
    /// The entry it was when the user had done something for the last time: until then what
    /// changed in the list may be their own doing.
    known: Option<u64>,
}

/// An entry that stood here until something else was drawn, a moment ago.
struct Stood {
    at: Rect,
    entry: u64,
    until: Instant,
}

impl Stood {
    fn may_be_meant(&self) -> bool {
        self.until.elapsed() < GUARD
    }
}

/// Which entries the user has before their eyes, or had a moment ago.
#[derive(Default)]
pub(super) struct RowsSeen {
    rows: Vec<Row>,
    stood: Vec<Stood>,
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
        let before = std::mem::replace(&mut self.rows, rows);
        // Where the user did nothing, nothing should have moved: also not by a line that has
        // come above the list.
        let by_others = std::mem::take(&mut self.by_others) || !std::mem::take(&mut self.acted);
        self.stood.retain(Stood::may_be_meant);
        if !by_others {
            // What the user brings to the screen they look at anew: a list that they have just
            // opened is not taken for the one that was there.
            for row in &self.rows {
                let as_before = |was: &Row| was.at == row.at && was.seen == row.seen;
                if !before.iter().any(as_before) {
                    self.stood.retain(|stood| !stood.at.intersects(row.at));
                }
            }
            return;
        }
        let until = Instant::now();
        for was in before {
            let now_there = |row: &&Row| row.at.intersects(was.at) && !names::in_message(row.id);
            let mut others = self.rows.iter().filter(now_there);
            if names::in_message(was.id) || others.all(|row| row.seen == was.seen) {
                continue;
            }
            self.stood
                .retain(|stood| stood.at != was.at || stood.entry != was.seen);
            self.stood.push(Stood {
                at: was.at,
                entry: was.seen,
                until,
            });
        }
        let too_many = self.stood.len().saturating_sub(MOST);
        self.stood.drain(..too_many);
    }

    /// Whether a click on what was drawn at `at` as `id` is for the entry `now`, which that is
    /// by now.
    fn is_meant(&self, click: Position, (at, id): (Rect, HitId), now: Option<u64>) -> bool {
        // (A message, and with it what is part of it, has another number once it was followed.)
        let same = |row: &&Row| row.at == at && (row.id == id || names::in_message(id));
        let Some(row) = self.rows.iter().rev().find(same) else {
            return true;
        };
        let mut before = self
            .stood
            .iter()
            .filter(|stood| stood.at.contains(click) && stood.may_be_meant());
        now == Some(row.seen)
            && (names::in_message(id) || before.all(|stood| stood.entry == row.seen))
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

    /// The user has done something: what the lists are like now they know, or did themselves.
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
        let meant = self.with_rows(|seen, names| {
            seen.is_meant(Position::new(column, row), hit, names.of(hit.1))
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
    stood,
    acted,
    by_others,
    hashes
});

#[cfg(test)]
mod tests;
