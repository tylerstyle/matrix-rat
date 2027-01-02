//! A click on a row is for the entry the user sees there.
//!
//! What can be clicked in a frame is known by its place in a list ([`crate::ui::hit`]), and an
//! answer of the server, another device or somebody in the room can change the list before the
//! click comes. So of every row it is noted, as it is drawn, which entry stands in it ([`names`]).
//! A click where another entry is by now is not taken. Nor is one where the row of another entry
//! stood until a moment ago ([`GUARD`]), whatever is there now: another row, a button that has come
//! up from below the list, or the same entry's button that signs it out. And none on a row that has
//! come to where a button or a field of the window stood. The user may still go by what they saw.
//! They are told to try again.
//!
//! What the user does to a list, by typing or with the wheel, they expect to see: there is no
//! such moment after it ([`App::acts`]). Only what still runs after a swipe they stop with a finger that
//! aims at nothing: the page asks for that ([`App::has_just_moved`]).
//!
//! This holds for the rows of every window, for the completions and the waiting files at the
//! message box, for the buttons of a call, and for the reactions, the answers of a poll, the links and
//! the blocks of code at a message. In a chat where many write that moment would never end, so there
//! it is as short as a hand on its way is late ([`JUST_MOVED`]), and only holds for what a click says
//! at once in the user's name: a reaction or an answer, where anything else stood, be it the words of
//! the same message, and whatever has come to where one of them stood. That does no harm, but the user
//! has missed what they aimed at, and would not know.
//! The lists whose keys act at once have a guard of their own, which holds the keys, too
//! ([`super::rowguard`]). The messages and the rooms themselves are followed to where they went
//! ([`super::drawn`]); they can be clicked at once where a window was that has gone.

mod names;
mod texts;

use std::hash::RandomState;
use std::time::Duration;

use names::Names;
use ratatui::layout::{Position, Rect};
use texts::Texts;

use super::App;
use super::calls::CALL_CHANGED;
use crate::action::Action;
use crate::rowguard::JUST_CHANGED;
use crate::time::Instant;
use crate::ui::hit::HitId;
use crate::verify::GUARD;

/// How many frames are remembered: more than are drawn within that moment.
const MOST: usize = 64;

/// So long a hand that is on its way cannot react any more to what it sees.
pub(super) const JUST_MOVED: Duration = Duration::from_millis(250);

/// What the user is told where a part of a message was not taken because of it.
pub(super) const CHAT_CHANGED: &str = "The chat just changed: try again";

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

    fn what(&self) -> Seen {
        Seen {
            id: self.id,
            entry: self.seen,
        }
    }

    /// Whether this is the same thing to click as `other`, wherever the two stand.
    fn is_same(&self, other: &Self) -> bool {
        self.what() == other.what()
    }
}

/// Something to click that was seen at a place: what it is, and for which entry of a list.
#[derive(Clone, Copy)]
pub struct Seen {
    id: HitId,
    entry: Option<u64>,
}

/// The same thing to click, wherever in its list that entry stands.
impl PartialEq for Seen {
    fn eq(&self, other: &Self) -> bool {
        self.entry == other.entry && (self.entry.is_some() || self.id == other.id)
    }
}

impl Eq for Seen {}

impl Seen {
    /// Whether it is a button of the call over the messages.
    pub(super) fn is_of_a_call(&self) -> bool {
        matches!(self.id, HitId::Do(Action::OpenCall | Action::DeclineCall))
    }

    /// What the user is told where another entry is behind it by now.
    pub(super) fn words_for_a_change(&self) -> &'static str {
        if self.is_of_a_call() {
            CALL_CHANGED
        } else if names::in_chat(self.id) {
            CHAT_CHANGED
        } else {
            JUST_CHANGED
        }
    }
}

/// What was on top of the others at a place.
#[derive(Clone, Copy)]
struct Top<'a> {
    row: &'a Row,
    /// It belongs to a window, or is what closes it: under a window all else is covered. (The keys
    /// of the bar on a phone have ground of their own under them, also where no window is open.)
    in_window: bool,
}

impl<'a> Top<'a> {
    fn at(rows: &'a [Row], place: Position) -> Option<Self> {
        let top = rows.iter().rposition(|row| row.at.contains(place))?;
        Some(Self::number(rows, top, place))
    }

    /// Of `rows` the one with this number, clicked at `place`.
    fn number(rows: &'a [Row], number: usize, place: Position) -> Self {
        let mut below = rows[..=number].iter();
        Self {
            row: &rows[number],
            in_window: below.any(|row| row.id == HitId::Backdrop && row.at.contains(place)),
        }
    }

    /// Whether a click that was meant for this must not be taken by `is`, which has come to its
    /// place.
    fn is_kept_from(self, is: Self) -> bool {
        self.row.is_in_list() || (is.row.is_in_list() && self.is_control())
    }

    /// The same where `is` belongs to the chat.
    fn is_kept_from_chat(self, is: Self) -> bool {
        names::is_said_at_once(self.row.id) || names::is_said_at_once(is.row.id)
    }

    /// Whether this is something in a window that a click does something with. Nobody aims at the
    /// ground of a window, or at what is around it.
    fn is_control(self) -> bool {
        self.in_window && !matches!(self.row.id, HitId::Overlay | HitId::Backdrop)
    }
}

/// A frame that was on the screen until another one was drawn, a moment ago.
struct Frame {
    rows: Vec<Row>,
    until: Instant,
    /// It went by what the user did.
    by_user: bool,
}

impl Frame {
    /// Whether it was on the screen within this time.
    fn was_there(&self, within: Duration) -> bool {
        self.until.elapsed() < within
    }
}

/// What the user has before their eyes, or had a moment ago.
#[derive(Default)]
pub(super) struct RowsSeen {
    rows: Vec<Row>,
    /// The frames before, the last one at the end, as far as they showed something else.
    before: Vec<Frame>,
    /// The user has done something since the last frame.
    acted: bool,
    /// A list has changed since the last frame, and not by what the user did.
    by_others: bool,
    /// The click that is handled now was not taken.
    refused: bool,
    texts: Texts,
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
        self.before.retain(|frame| frame.was_there(GUARD));
        let is_as_before = |(was, is): (&Row, &Row)| was.at == is.at && was.is_same(is);
        if last.len() == self.rows.len() && last.iter().zip(&self.rows).all(is_as_before) {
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

    /// Whether something else was at this place a moment ago, or the same thing stood elsewhere. (A
    /// picture or a long message has many rows, and may lie there still.)
    fn has_just_moved(&self, place: Position) -> bool {
        let stands = |rows: &[Row]| {
            let what = Top::at(rows, place)?.row.what();
            let all = rows.iter().filter(|row| row.what() == what);
            let whole = all.map(|row| row.at).reduce(Rect::union)?;
            Some((what, whole))
        };
        let is = stands(&self.rows);
        let mut before = self.before.iter().rev();
        before.any(|frame| frame.was_there(JUST_MOVED) && stands(&frame.rows) != is)
    }

    /// Whether a click on what was drawn at `at` as `id` is for the entry `now`, which that is
    /// by now.
    fn is_meant(&self, click: Position, (at, id): (Rect, HitId), now: Option<u64>) -> bool {
        // (A message, and with it what is part of it, has another number once it was followed.)
        let same = |row: &Row| row.at == at && row.id.on_message(0) == id.on_message(0);
        let Some(number) = self.rows.iter().rposition(same) else {
            return true;
        };
        let is = Top::number(&self.rows, number, click);
        if now != is.row.seen {
            return false;
        }
        let in_chat = names::in_chat(id);
        if !in_chat && now.is_none() && !is.in_window {
            return true;
        }
        let moment = if in_chat { JUST_MOVED } else { GUARD };
        let is_kept = |was: Top<'_>| match in_chat {
            true => was.is_kept_from_chat(is),
            false => was.is_kept_from(is),
        };
        // Back from frame to frame: what was on top here?
        let mut later = Some(is);
        for frame in self
            .before
            .iter()
            .rev()
            .filter(|frame| frame.was_there(moment))
        {
            let was = Top::at(&frame.rows, click);
            let has_changed = match (was, later) {
                (Some(was), Some(later)) => !was.row.is_same(later.row),
                (None, None) => false,
                (Some(_), None) | (None, Some(_)) => true,
            };
            if frame.by_user && has_changed {
                // The user has brought here what came next, and goes by nothing older.
                return true;
            }
            if let Some(was) = was
                && !was.row.is_same(is.row)
                && is_kept(was)
            {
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
        let names = Names::new(self, &hashes, std::mem::take(&mut rows.texts));
        let done = what(&mut rows, &names);
        rows.texts = names.into_texts();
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

    /// An event of the user's comes: what has changed in the lists until now was not by that, nor is it
    /// the click that was refused before.
    pub(super) fn rows_before_input(&mut self) {
        self.rows_seen.refused = false;
        self.with_rows(RowsSeen::look_for_changes);
    }

    /// The user has done something ([`App::acts`]): what the lists are like now they know, or did
    /// themselves.
    pub(super) fn rows_after_input(&mut self) {
        self.with_rows(|seen, names| {
            if seen.refused {
                return;
            }
            seen.acted = true;
            // (What is part of a message has no such moment: nobody asks for it there.)
            for row in &mut seen.rows {
                if !names::in_message(row.id) {
                    row.known = names.of(row.id);
                }
            }
        });
    }

    /// What the user sees at this place to click on: what the last frame has there.
    pub(super) fn seen_at(&self, column: u16, row: u16) -> Option<Seen> {
        let top = Top::at(&self.rows_seen.rows, Position::new(column, row))?;
        Some(top.row.what())
    }

    /// Whether what this place stands for now is what the user sees there.
    pub(super) fn is_what_is_seen(&self, column: u16, row: u16) -> bool {
        let Some(hit) = self.hits.at_rect(column, row) else {
            return true;
        };
        let seen = &self.rows_seen;
        let now = Names::new(self, &seen.hashes, Texts::default()).of(hit.1);
        seen.is_meant(Position::new(column, row), hit, now)
    }

    /// Whether what the user sees at this place has come or moved there only now, whoever did that.
    pub fn has_just_moved(&self, (column, row): (u16, u16)) -> bool {
        self.rows_seen.has_just_moved(Position::new(column, row))
    }

    /// The click that is handled now is not taken: it changes nothing, and what others change
    /// meanwhile stays theirs.
    pub(super) fn click_is_refused(&mut self) {
        self.rows_seen.refused = true;
    }

    /// Whether the event that is handled now, or the last one, was a click that is not taken.
    pub(super) fn has_refused(&self) -> bool {
        self.rows_seen.refused
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(RowsSeen {
    rows,
    before,
    acted,
    by_others,
    refused,
    texts,
    hashes
});

/// How many there are.
#[cfg(all(test, not(target_family = "wasm")))]
impl crate::app::fresh::Holds for Texts {
    fn count(&self) -> usize {
        self.len()
    }
}

#[cfg(test)]
mod tests;
