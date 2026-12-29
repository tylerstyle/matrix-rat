//! When the list of rooms is next made for the app ([`RoomsDue`]): not for each change, but once
//! for all that come within a short time. How the list is made is in `room_list.rs`.

/// How long after a change of the room list (its rooms, their counts, members, who is
/// ignored) its summary is made: once for all the changes in that time. A sync brings
/// several at once, and each summary reads every room: made per change, a phone's page
/// had them back to back. The first list after a start goes at once.
const ROOMS_SETTLE: std::time::Duration = std::time::Duration::from_millis(30);

/// When the room list's summary is next made: once for the changes that come within
/// [`ROOMS_SETTLE`] of each other, the first list after a start at once.
#[derive(Default)]
pub(in crate::matrix) struct RoomsDue {
    /// When it is due, if a change waits for it.
    pub(in crate::matrix) at: Option<crate::time::Instant>,
    /// Whether rooms came since the start: the summary of the first ones goes at once.
    /// A summary made before them (of no rooms yet) does not count.
    listed: bool,
}

impl RoomsDue {
    /// The list changed at `now`: its summary is due [`ROOMS_SETTLE`] later, unless it
    /// is due already. Changes that come meanwhile wait for the same one; none puts it
    /// off.
    pub(in crate::matrix) fn soon(&mut self, now: crate::time::Instant) {
        self.at.get_or_insert(now + ROOMS_SETTLE);
    }

    /// Rooms came at `now`: whether the summary is to be made at once, as the first after
    /// a start is (then [`Self::made`]); else as [`Self::soon`].
    pub(in crate::matrix) fn rooms_came(&mut self, now: crate::time::Instant) -> bool {
        if self.listed {
            self.soon(now);
            return false;
        }
        self.listed = true;
        true
    }

    /// The summary is made now: nothing waits for it.
    pub(in crate::matrix) fn made(&mut self) {
        self.at = None;
    }
}

#[cfg(test)]
mod tests;
