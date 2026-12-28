//! What the user is told while something waits in a lane. A message is in the chat as soon as the
//! send queue has it, and until then it is nowhere to be seen. So where something has waited for
//! longer than a moment ([`super::Limits::moment`]), the app is told how much waits, and for what
//! ([`MatrixEvent::SendsWait`]).

use std::time::Duration;

use matrix_sdk::ruma::RoomId;
use tokio::sync::Notify;

use super::{First, Lanes};
use crate::matrix::MatrixEvent;
use crate::rt;

/// What the first in a lane waits for. (`Debug` by hand: a file's name is the user's.)
#[derive(Clone, PartialEq, Eq)]
pub enum Step {
    /// The room, or the thread, is being opened.
    Opening,
    /// The server is asked for the message this belongs to: "the message you answer".
    Loading(&'static str),
    /// The server is asked how large a file may be.
    Limit,
    /// The metadata of all pictures is looked at before the first is sent.
    Metadata,
    /// The file of this name is read, and a picture made ready.
    Reading(String),
    /// This tab may not write now: another one does.
    Fence,
    /// Who is in the room.
    Members,
    /// Something else is being changed in the room's send queue.
    Earlier,
    /// It is being written.
    Writing,
}

impl std::fmt::Debug for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Opening => "Opening",
            Self::Loading(_) => "Loading",
            Self::Limit => "Limit",
            Self::Metadata => "Metadata",
            Self::Reading(_) => "Reading",
            Self::Fence => "Fence",
            Self::Members => "Members",
            Self::Earlier => "Earlier",
            Self::Writing => "Writing",
        })
    }
}

/// What has waited in a room for longer than a moment. (`Debug` by hand: no ids.)
#[derive(Clone, PartialEq, Eq)]
pub struct Waiting {
    /// How many messages, in the room itself (`None`) and in each thread (its first message).
    pub messages: Vec<(Option<String>, usize)>,
    /// Which of these the first one is in, for which the others wait.
    pub first: Option<String>,
    /// What that one waits for.
    pub step: Step,
}

impl std::fmt::Debug for Waiting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let all: usize = self.messages.iter().map(|(_, n)| n).sum();
        write!(f, "{all} for {:?}", self.step)
    }
}

impl Lanes {
    /// Changes what is known of the first in the lane of `room`.
    pub(super) fn first(&self, room: &RoomId, change: impl FnOnce(&mut First)) {
        let mut rooms = self.rooms();
        let Some(lane) = rooms.get_mut(room) else {
            return;
        };
        if let Some(first) = &mut lane.first {
            change(first);
            lane.changed.notify_one();
        }
    }

    pub(super) fn show(&self, room: &RoomId, waiting: Option<Waiting>) {
        let room_id = room.to_string();
        let _ = self
            .events
            .send(MatrixEvent::SendsWait { room_id, waiting });
    }

    /// Tells the app what waits in `room` while that takes longer than a moment, and keeps in
    /// `shown` what it told last. Goes on for as long as it is let.
    pub(super) async fn shows(&self, room: &RoomId, changed: &Notify, shown: &mut Option<Waiting>) {
        loop {
            let (left, waiting) = self.waits(room);
            if *shown != waiting {
                self.show(room, waiting.clone());
                *shown = waiting;
            }
            match left {
                Some(left) => {
                    let _ = rt::timeout(left, changed.notified()).await;
                }
                None => changed.notified().await,
            }
        }
    }

    /// What has waited in `room` for longer than a moment, or how long that is still to go. What is
    /// first came first, so nothing behind it has waited longer.
    fn waits(&self, room: &RoomId) -> (Option<Duration>, Option<Waiting>) {
        let rooms = self.rooms();
        let Some((first, waiting)) = rooms
            .get(room)
            .and_then(|lane| Some((lane.first.as_ref()?, &lane.waiting)))
        else {
            return (None, None);
        };
        let left = self.limits.moment.saturating_sub(first.since.elapsed());
        if !left.is_zero() {
            return (Some(left), None);
        }
        let mut messages: Vec<(Option<String>, usize)> = Vec::new();
        let behind = waiting.iter().map(|piece| (&piece.root, &piece.rest));
        for (root, rest) in std::iter::once((&first.root, &first.rest)).chain(behind) {
            match messages.iter_mut().find(|(other, _)| other == root) {
                Some((_, n)) => *n += rest.left(),
                None if rest.left() == 0 => {}
                None => messages.push((root.clone(), rest.left())),
            }
        }
        if messages.is_empty() {
            return (None, None);
        }
        let waiting = Waiting {
            messages,
            first: first.root.clone(),
            step: first.step.clone(),
        };
        (None, Some(waiting))
    }
}
