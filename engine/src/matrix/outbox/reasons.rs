//! Why something waits in a room, for whoever shows the room.
//!
//! [`Rules::waits_for`] works it out. The owner says it here for all rooms at the end of each turn. An
//! open chat looks up its own room, and hears when the answer for that one changes. Who tells the app
//! ([`crate::matrix::held_up`]) looks at all of them.

use std::collections::BTreeMap;

use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use tokio::sync::watch;

use super::Why;
use super::handle::Outbox;
use super::owner::moves;
use super::rules::Rules;
use crate::time::Instant;

/// Why something waits in a room.
#[derive(Clone, Copy, PartialEq)]
pub(in crate::matrix) struct WhyNow {
    pub(in crate::matrix) why: Why,
    /// Rises where something was refused ([`Why::Earlier`]) with whatever happens to what waits there:
    /// it may be something else by now that was refused.
    pub(super) news: u64,
}

/// For each room where something waits that the user is told of.
///
/// It has no `Debug` on purpose, like [`Rules`]: it names the rooms.
#[derive(Default, PartialEq)]
pub(super) struct Reasons(BTreeMap<OwnedRoomId, WhyNow>);

/// Has everybody see what the `rules` tell of the rooms at `now`, if that is new.
pub(super) fn tell_of_the_rooms(
    all: &watch::Sender<Reasons>,
    rules: &Rules,
    now: Instant,
    fenced: bool,
) {
    let reasons = Reasons(rules.reasons(now, fenced));
    all.send_if_modified(|told| {
        let is_new = *told != reasons;
        if is_new {
            *told = reasons;
        }
        is_new
    });
}

/// Why something waits in one room.
pub(in crate::matrix) struct ReasonHere {
    room: OwnedRoomId,
    all: watch::Receiver<Reasons>,
    /// What this has said last.
    said: Option<Why>,
}

impl Outbox {
    /// Why something waits in `room`, now and from now on.
    pub(in crate::matrix) fn reason_in(&self, room: &RoomId) -> ReasonHere {
        ReasonHere {
            room: room.to_owned(),
            all: self.0.reasons.clone(),
            said: None,
        }
    }
}

/// Why something waits, in every room.
pub(in crate::matrix) struct AllReasons(watch::Receiver<Reasons>);

impl Outbox {
    pub(in crate::matrix) fn all_reasons(&self) -> AllReasons {
        AllReasons(self.0.reasons.clone())
    }
}

impl AllReasons {
    pub(in crate::matrix) fn now(&mut self) -> BTreeMap<OwnedRoomId, WhyNow> {
        self.0.borrow_and_update().0.clone()
    }

    /// Ends when [`Self::now`] says something else than it did last, maybe at once.
    pub(in crate::matrix) async fn changed(&mut self) {
        moves(&mut self.0).await;
    }
}

impl ReasonHere {
    pub(in crate::matrix) fn now(&mut self) -> Option<Why> {
        let all = self.all.borrow_and_update();
        self.said = all.0.get(&self.room).map(|reason| reason.why);
        self.said
    }

    /// Ends when [`Self::now`] says something else than it did last, maybe at once.
    pub(in crate::matrix) async fn changed(&mut self) {
        loop {
            let before = self.said;
            if self.now() != before {
                return;
            }
            moves(&mut self.all).await;
        }
    }
}
