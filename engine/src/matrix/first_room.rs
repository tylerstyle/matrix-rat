//! What waits, at the start of a session, until the user has a room on the screen.
//!
//! Opening a room reads the store many times, one read after the other, and each of them queues
//! behind whatever else wants the store at that moment. At the start that is a lot: the names of the
//! rooms, their preview lines, their latest messages and the user's own membership in each of them.
//! All of these are for the list of rooms, which is shown without them first and gets them as they
//! come. So they wait for the room that the app opens with: until its messages are there, and the
//! page of older ones that fills a tall screen.
//!
//! They wait only for that one room (`app/first_room.rs` says which it is), and never for long
//! ([`FirstRoom::is_over`]): if the app opens none, or it takes its time, the list gets what it
//! needs all the same.

use std::time::Duration;

use crate::time::Instant;

/// How long after the first list the app may take to ask for a room, and how long after the room is
/// open to ask for older messages. (It does both as soon as it has drawn what came.)
const ASKS_WITHIN: Duration = Duration::from_millis(150);

/// How long the older messages may take, from when the room is open.
const OLDER_TAKE: Duration = Duration::from_millis(800);

/// How long everything together may take, from the first list.
const AT_MOST: Duration = Duration::from_secs(2);

/// How often to look whether the room is there.
const LOOKS_EVERY: Duration = Duration::from_millis(20);

/// How far the room is that the user is to see.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum View {
    /// No room is open, and none is being opened.
    Nothing,
    /// A room is being opened.
    Opening,
    /// A room is open.
    Open,
    /// A room is open, and older messages of it are being loaded.
    Older,
    /// A room is open, and older messages of it were loaded, or could not be.
    Filled,
}

/// Whether the reads for the list of rooms still wait for the first room.
#[derive(Debug, Default)]
pub(super) struct FirstRoom {
    /// When the first list went to the app.
    listed: Option<Instant>,
    /// When the room was first seen open.
    open: Option<Instant>,
    /// When to look next whether the room is there.
    looks_at: Option<Instant>,
    over: bool,
}

impl FirstRoom {
    /// The first list of rooms went to the app at `now`: from then on it may open one.
    pub(super) fn listed(&mut self, now: Instant) {
        if self.listed.is_none() {
            self.listed = Some(now);
            self.looks_at = Some(now + LOOKS_EVERY);
        }
    }

    /// Whether the reads for the list wait.
    pub(super) fn holds(&self) -> bool {
        !self.over
    }

    /// When to ask [`Self::is_over`] next, if anything waits.
    pub(super) fn next_look(&self) -> Option<Instant> {
        self.looks_at
    }

    /// Whether the wait ends at `now`, with the room as far as `view`. True once: then the reads for
    /// the list are to be started.
    pub(super) fn is_over(&mut self, view: View, now: Instant) -> bool {
        let Some(listed) = self.listed.filter(|_| !self.over) else {
            return false;
        };
        let since = |then: Instant| now.saturating_duration_since(then);
        if matches!(view, View::Open | View::Older) {
            self.open.get_or_insert(now);
        }
        self.over = since(listed) >= AT_MOST
            || match (view, self.open) {
                (View::Opening, _) => false,
                (View::Filled, _) => true,
                (View::Older, Some(open)) => since(open) >= OLDER_TAKE,
                (_, Some(open)) => since(open) >= ASKS_WITHIN,
                (_, None) => since(listed) >= ASKS_WITHIN,
            };
        self.looks_at = (!self.over).then(|| now + LOOKS_EVERY);
        self.over
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// When the wait ends (in ms after the first list) if the view is `views[n].1` from
    /// `views[n].0` ms on, looked at as often as the loop does.
    fn ends_at(views: &[(u64, View)]) -> u64 {
        let start = Instant::now();
        let mut first = FirstRoom::default();
        assert!(first.holds());
        assert_eq!(first.next_look(), None, "nothing to wait for yet");
        assert!(!first.is_over(View::Nothing, start));
        first.listed(start);
        let looks = first.next_look();
        first.listed(start + Duration::from_secs(1));
        assert_eq!(first.next_look(), looks, "put off");
        let mut now = start;
        loop {
            let ms = u64::try_from((now - start).as_millis()).expect("short");
            let view = views.iter().rev().find(|(from, _)| *from <= ms);
            if first.is_over(view.map_or(View::Nothing, |(_, view)| *view), now) {
                assert!(!first.holds());
                assert_eq!(first.next_look(), None);
                assert!(!first.is_over(View::Open, now), "only once");
                first.listed(now);
                assert_eq!(first.next_look(), None, "it does not begin anew");
                return ms;
            }
            assert!(first.holds());
            now = first.next_look().expect("it goes on");
        }
    }

    #[test]
    fn the_list_waits_for_the_room_and_the_older_messages_that_fill_the_screen() {
        let views = [(20, View::Opening), (300, View::Open), (340, View::Older)];
        assert_eq!(ends_at(&[&views[..], &[(500, View::Filled)]].concat()), 500);
        // They came between two looks.
        assert_eq!(ends_at(&[views[0], views[1], (310, View::Filled)]), 320);
        // (The screen is full without them.)
        assert_eq!(ends_at(&views[..2]), 460);
    }

    #[test]
    fn the_list_does_not_wait_where_no_room_is_opened() {
        assert_eq!(ends_at(&[]), 160);
        // It was closed again, or could not be opened.
        assert_eq!(ends_at(&[(20, View::Opening), (400, View::Nothing)]), 400);
    }

    #[test]
    fn a_slow_room_does_not_keep_the_list_waiting() {
        assert_eq!(ends_at(&[(20, View::Opening)]), 2000);
        assert_eq!(ends_at(&[(20, View::Opening), (300, View::Older)]), 1100);
        let slow = [(20, View::Opening), (1900, View::Older)];
        assert_eq!(ends_at(&slow), 2000);
    }
}
