//! When the list of rooms is next made for the app ([`RoomsDue`]): not for each change, but once
//! for all that come within a short time, and less often while many rooms come in. How the list
//! is made is in `room_list.rs`.
//!
//! The list is made of every room, and so is the look at what else is to be read of them
//! (`read_for_the_list`). While an account's rooms come in, there are a hundred changes a second,
//! and either for each of them is rooms times rooms: with thousands of rooms the first login
//! spent most of its time there. So the pause between two lists grows while many rooms come in,
//! up to [`LONGEST`], and the look waits for the list. What counts is how much changes, not how
//! many rooms there are: a big account in which now and then a message comes has each in the
//! list as soon as a small one.

use std::collections::HashSet;
use std::time::Duration;

use matrix_sdk::Room;
use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
use matrix_sdk_ui::room_list_service::RoomListItem;

use crate::time::Instant;

/// How long after a change of the room list (its rooms, their counts, members, who is
/// ignored) its summary is made: once for all the changes in that time. A sync brings
/// several at once, and each summary reads every room: made per change, a phone's page
/// had them back to back. The first list after a start goes at once.
const ROOMS_SETTLE: Duration = Duration::from_millis(30);

/// The longest pause between two lists, and so the most that the list is behind.
const LONGEST: Duration = Duration::from_secs(1);

/// So many rooms change before the pause grows. An account with fewer never gets there.
const MANY: usize = 100;

/// With fewer changes than this since the last list, the next one does not wait for the pause:
/// a message is no more than a few (its room, its place in the list, its preview).
const FEW: usize = 8;

/// What is to be done after changes of the rooms.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::matrix) enum Came {
    /// The first list is made at once (then [`RoomsDue::made`]), and the rooms are looked at.
    First,
    /// The rooms are looked at now. The list waits for a moment.
    Look,
    /// Nothing: the rooms are looked at when the list is made.
    Later,
}

/// When the room list's summary is next made: once for the changes that come within
/// [`ROOMS_SETTLE`] of each other or, while many rooms come in, within the pause; the first
/// list after a start at once.
#[derive(Default)]
pub(in crate::matrix) struct RoomsDue {
    /// When it is due, if a change waits for it.
    pub(in crate::matrix) at: Option<Instant>,
    /// Whether rooms came since the start: the summary of the first ones goes at once.
    /// A summary made before them (of no rooms yet) does not count.
    listed: bool,
    /// When the first of the changes that wait came.
    since: Option<Instant>,
    /// How many wait.
    changes: usize,
    /// When the last list was made.
    made: Option<Instant>,
    /// The least time between that and the next one, if more than [`FEW`] changes wait.
    pause: Duration,
    /// The rooms that changed since there were last few changes from one list to the next: with
    /// [`MANY`] of them the pause grows from list to list. (No more are kept: which ones they
    /// are tells nothing.)
    rush: HashSet<OwnedRoomId>,
    /// Whether the rooms are to be looked at when the list is made.
    look: bool,
}

impl RoomsDue {
    /// The list changed at `now`: its summary is due [`ROOMS_SETTLE`] later, or when the pause
    /// is over, unless it is due already. Changes that come meanwhile wait for the same one, and
    /// none puts it off for longer than the pause.
    pub(in crate::matrix) fn soon(&mut self, now: Instant) {
        self.after_a_quiet_while(now);
        self.changes += 1;
        self.wait(now);
    }

    fn wait(&mut self, now: Instant) {
        let soon = *self.since.get_or_insert(now) + ROOMS_SETTLE;
        let paused = self.made.filter(|_| self.changes >= FEW);
        self.at = Some(paused.map_or(soon, |made| soon.max(made + self.pause)));
    }

    /// Makes the changes `diffs`, which came at `now`, in the list `rooms`, and calls `of` with
    /// each room that they bring or take away. [`Self::rooms_came`] is to follow.
    pub(in crate::matrix) fn apply(
        &mut self,
        now: Instant,
        diffs: Vec<VectorDiff<RoomListItem>>,
        rooms: &mut Vector<RoomListItem>,
        mut of: impl FnMut(&Room),
    ) {
        self.after_a_quiet_while(now);
        for diff in diffs {
            taken_by(&diff, rooms).for_each(|room| of(room));
            for room in brought_by(&diff) {
                self.changed(room.room_id());
                of(room);
            }
            diff.apply(rooms);
        }
    }

    fn changed(&mut self, room_id: &RoomId) {
        self.changes += 1;
        if !self.is_rush() && !self.rush.contains(room_id) {
            self.rush.insert(room_id.to_owned());
        }
    }

    /// Rooms came at `now` ([`Self::apply`]): what is to be done.
    pub(in crate::matrix) fn rooms_came(&mut self, now: Instant) -> Came {
        if !self.listed {
            self.listed = true;
            return Came::First;
        }
        self.wait(now);
        if self.is_rush() {
            self.look = true;
            return Came::Later;
        }
        Came::Look
    }

    fn is_rush(&self) -> bool {
        self.rush.len() >= MANY
    }

    /// To be called before a change at `now` is taken note of: if nothing has changed for a while,
    /// then whatever came in before is over.
    fn after_a_quiet_while(&mut self, now: Instant) {
        if self.at.is_none() && self.made.is_some_and(|made| now >= made + LONGEST) {
            self.is_over();
        }
    }

    fn is_over(&mut self) {
        self.rush.clear();
        self.pause = Duration::ZERO;
    }

    /// The summary is made at `now`: nothing waits for it. Whether the rooms are to be looked at
    /// before that.
    #[must_use = "nothing else has the rooms looked at that came in a rush"]
    pub(in crate::matrix) fn made(&mut self, now: Instant) -> bool {
        if self.changes < FEW {
            self.is_over();
        } else if self.is_rush() {
            self.pause = (self.pause * 2).clamp(2 * ROOMS_SETTLE, LONGEST);
        }
        self.made = Some(now);
        self.at = None;
        self.since = None;
        self.changes = 0;
        std::mem::take(&mut self.look)
    }
}

/// The rooms that `diff` puts into the list, new there or changed.
fn brought_by(diff: &VectorDiff<RoomListItem>) -> impl Iterator<Item = &RoomListItem> {
    let (one, more) = match diff {
        VectorDiff::Append { values } | VectorDiff::Reset { values } => (None, Some(values)),
        VectorDiff::PushFront { value }
        | VectorDiff::PushBack { value }
        | VectorDiff::Insert { value, .. }
        | VectorDiff::Set { value, .. } => (Some(value), None),
        VectorDiff::Clear
        | VectorDiff::PopFront
        | VectorDiff::PopBack
        | VectorDiff::Remove { .. }
        | VectorDiff::Truncate { .. } => (None, None),
    };
    one.into_iter().chain(more.into_iter().flatten())
}

/// The rooms that `diff` takes out of the list `rooms`; they can come back in another place.
fn taken_by<'a>(
    diff: &VectorDiff<RoomListItem>,
    rooms: &'a Vector<RoomListItem>,
) -> impl Iterator<Item = &'a RoomListItem> {
    let all = rooms.len();
    let places = match diff {
        VectorDiff::Clear | VectorDiff::Reset { .. } => 0..all,
        VectorDiff::Truncate { length } => (*length).min(all)..all,
        VectorDiff::Remove { index } | VectorDiff::Set { index, .. } => *index..index + 1,
        VectorDiff::PopFront => 0..1,
        VectorDiff::PopBack => all.saturating_sub(1)..all,
        VectorDiff::Append { .. }
        | VectorDiff::PushFront { .. }
        | VectorDiff::PushBack { .. }
        | VectorDiff::Insert { .. } => 0..0,
    };
    places.filter_map(|place| rooms.get(place))
}

#[cfg(test)]
mod tests;
