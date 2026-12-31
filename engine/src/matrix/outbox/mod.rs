//! Which rooms may send now what was written in them.
//!
//! What a user writes does not go to the server at once. The SDK puts it into the *send queue* of
//! its room, which is kept on disk, and a task of the SDK sends one message after the other from
//! there. Each queue has a switch. While it is off, what is written waits in the queue.
//!
//! # Who may switch a room on
//!
//! Only the owner of this module. Whoever has something to say about sending (the sync failed, the
//! page is frozen, the user tries a message again) tells the owner what happened ([`Input`]), and
//! never what is to be done about it. The owner keeps these facts, works out from them which rooms
//! may send, and turns the switches.
//!
//! It is one place because there are many reasons to wait, and they overlap. With a switch that
//! everybody can turn, whoever is done with waiting turns it on for all, and undoes the reasons of
//! the others without knowing of them: a page that was put to sleep would send again, because an
//! answer about somebody's devices came in. Facts add up instead. When one reason goes, the
//! others are still there.
//!
//! # What a hold is
//!
//! A [`Hold`] is a reason why a room may not send now. Some have no limit: the session is over,
//! another tab has taken over, the app is paused. A message that has just failed waits for a pause
//! and for a sign that the server is there again.
//!
//! The others see to it that a message can be read by everybody it is meant for. The keys of an
//! encrypted message go to the people and the devices that are known at the moment it is sent, and
//! to nobody else later. After an outage it is not known who joined and who logged in on a new
//! phone meanwhile. So the room waits for the sync, for the list of rooms, and then for an answer
//! about its members and their devices. All of these have a limit, and then the message goes: a
//! message that somebody may have to ask for again is better than one that is never sent.
//!
//! A room is on only while something waits in it that can go. An empty room that was left on would
//! send the next message before the owner heard of it.
//!
//! # What this does not cover
//!
//! - What is on its way to the server when a room is switched off arrives all the same. If the list
//!   of members is missing then, the SDK loads it for this message, and writes it into the store. (So it
//!   is loaded before the room is on. It is missing all the same if that took too long, or if somebody
//!   came just after it.)
//! - The SDK itself works in a room that is off. When a message is written there, when the room is
//!   opened, and after a new access token, it sends the deletion of a message that was on its way
//!   when the user deleted it, and makes an edit of such a message ready.
//! - An answer about devices that comes after its limit changes nothing for the message that waited
//!   for it.
//! - After a start the store names only the rooms where a message waits. One that has nothing but an
//!   edit or a reaction left, whose message was sent right before the app was killed, is not among
//!   them. It goes on with the next message there.
//! - While the sync is down, the members of a room are asked for once and not with every message, as
//!   that costs everybody new keys. Who joins after that can read only what is sent after the return.
//! - An answer of the sync that had come before a sleep and is read after it counts as one of now. The
//!   next answer puts that right, for the messages after it.
//! - What does not go through a send queue (forwarding, the end of a poll) has no switch. Before it
//!   goes out it asks here whether it may, and waits for the same things: see `direct`.
//!
//! # Where to find what
//!
//! - [`handle`]: what the rest of the worker has of the owner. Whoever wants to use this begins there.
//! - [`rules`]: the facts, and what follows from them. They have no clock, ask nobody and wait for
//!   nothing, so that every order of events can be tried in a test.
//! - [`owner`]: the task that hears what happens, asks the rules, and does what they say. What there
//!   is when it breaks down stands there, too.
//! - [`reasons`]: why something waits in a room, for whoever shows the room to the user.
//! - [`gate`]: the switches themselves, and how all of them go off at once.
//! - [`looks`]: how it is looked up what waits, and who the people are.
//!
//! What the rules count on in the SDK is tried in `sdk_tests`. `LateMembers` decides how the members
//! of a room are looked at, and what of it is remembered. The rules only say when a look is due.

use std::collections::BTreeMap;
use std::fmt;

use matrix_sdk::ruma::OwnedRoomId;

use crate::logsafe;
use crate::time::Instant;

mod gate;
mod handle;
mod looks;
mod owner;
mod reasons;
mod rules;
#[cfg(all(test, not(target_family = "wasm")))]
pub(super) mod sdk_tests;
mod seen;
#[cfg(all(test, not(target_family = "wasm")))]
mod stage;
#[cfg(all(test, not(target_family = "wasm")))]
mod testing;
#[cfg(all(test, not(target_family = "wasm")))]
mod worker_tests;

pub(super) use gate::Shut;
pub(super) use handle::{BROKEN, Keeper, Manner, Outbox, is_up_to_date};
pub(super) use looks::People;
pub(super) use reasons::{ReasonHere, WhyNow};
pub(super) use rules::PAUSES;
pub(super) use seen::SyncSeen;
#[cfg(all(test, not(target_family = "wasm")))]
pub(super) use testing::ByHand;

/// Why a room may not send now. Of several reasons it is the first in this order.
///
/// The order matters for the last three, which have limits: their time runs only while nothing
/// else is in the way. A room that waits a minute after a failure would otherwise use up the few
/// seconds it has for the devices, and send without them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hold {
    /// The session has ended.
    Over,
    /// Nothing may be written to the store: another tab has taken over, or is about to.
    Fenced,
    /// The app is paused (a tab in the background, a computer that goes to sleep).
    Paused,
    /// The last message failed for a reason that may pass. It is tried again after `until`, once
    /// the server has answered a sync.
    Failed { until: Instant },
    /// There is no connection, or a sync has just been started and has not answered yet.
    Down { until: Instant },
    /// The room list is not up to date, and with it who is in which room.
    List { until: Instant },
    /// The devices of the people in the room are asked for, or its members are looked at.
    People { until: Instant },
}

/// What the user is told of a message that waits. Fewer reasons than there are holds: only what
/// somebody can do something about, or will wonder about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Why {
    /// There is no connection to the server.
    NoConnection,
    /// It failed, and is tried again at this moment.
    Again { at: Instant },
    /// A message before it was refused. The user has to try that again or throw it away.
    Earlier,
    /// It is being looked up who is to be able to read it.
    Checking,
}

/// What lies in the send queue of a room.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Queue {
    /// Nothing that could be sent.
    #[default]
    Empty,
    /// Something that can go.
    Ready,
    /// The first message was refused for good. The SDK sends nothing behind it until the user has
    /// tried it again or thrown it away.
    Blocked,
}

/// What became of the question for the devices of the people in a room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Devices {
    Known,
    /// There were too many people to ask for all of them at once, and this room was left out.
    LeftOut,
    /// The question did not get out: there is no network.
    NoNetwork,
    /// The server did not answer in time.
    Silent,
    /// The write fence went up before the answer was there, or was up already. It has to be asked for
    /// again once it is down.
    Fenced,
}

/// Something the owner has to have looked up. That takes a moment, so it is done beside the owner,
/// and what comes of it is an [`Input`] with the same number.
#[cfg_attr(test, derive(Clone))]
#[derive(PartialEq, Eq)]
pub(super) enum Question {
    /// What lies in the queues of `rooms`? Answered with [`Input::Waiting`].
    Waiting {
        number: u64,
        rooms: Vec<OwnedRoomId>,
        /// Those of them that are switched on here. The SDK switches a room off by itself when a
        /// message fails, and does not always say so.
        on: Vec<OwnedRoomId>,
        /// Any other room where something waits is asked for, too.
        everywhere: bool,
    },
    /// Which devices do the people in `rooms` have? Answered with [`Input::Devices`].
    Devices {
        number: u64,
        rooms: Vec<OwnedRoomId>,
    },
    /// Who is in `rooms`? Answered with [`Input::Members`], or, if the write fence has cut the look
    /// short, with [`Input::MembersUnsure`].
    Members {
        number: u64,
        rooms: Vec<OwnedRoomId>,
        /// Nobody tells who comes at the moment. So the numbers of members that are known here prove
        /// nothing, and the server has to be asked for the lists.
        blind: bool,
    },
}

impl Question {
    fn number(&self) -> u64 {
        match self {
            Self::Waiting { number, .. }
            | Self::Devices { number, .. }
            | Self::Members { number, .. } => *number,
        }
    }

    /// What can be looked up apart. The list of a big room takes long, and no other room is to wait for
    /// it.
    fn apart(self) -> Vec<Self> {
        let Self::Members {
            number,
            rooms,
            blind,
        } = self
        else {
            return vec![self];
        };
        let of = |room| Self::Members {
            number,
            rooms: vec![room],
            blind,
        };
        rooms.into_iter().map(of).collect()
    }
}

/// Something that happened. It says what is so, and nothing of what should follow from it.
#[cfg_attr(test, derive(Clone))]
pub(super) enum Input {
    // The session
    /// The session has ended. Nothing takes this back.
    Over,
    Paused,
    Resumed,

    // The sync
    /// The sync is about to be started, or to be stopped and started anew. An answer that comes before
    /// [`Self::Began`] is one of the sync before. So only who knows that a sync begins after this may
    /// say it.
    Restarts,
    /// The new sync has begun.
    Began,
    /// The system says that the network is gone, or the sync has failed or stopped. An answer that
    /// comes after this counts, whichever sync it is of.
    NetworkGone,
    /// The sync runs, and has had no answer for longer than one takes.
    NoAnswer,
    /// The computer was asleep.
    Slept,
    /// The sync got an answer.
    Answered,
    /// Whether the room list is up to date.
    List(bool),
    /// News about who is in the rooms were missed.
    MembersUnsure,

    // A room
    /// Something was put into its send queue.
    Wrote(OwnedRoomId),
    /// Something in its queue was sent, changed or taken out, or the user is in it again: what lies
    /// there has to be looked up.
    Changed(OwnedRoomId),
    /// News of the queues were missed, of any room, or in which rooms the user is again.
    NewsLost,
    /// A message was not sent, for a reason that may pass.
    Failed(OwnedRoomId),
    /// A message was refused for good.
    Refused(OwnedRoomId),
    /// The user tries a message again, or throws one away.
    TryAgain(OwnedRoomId),
    /// The user is no longer in it.
    Left(OwnedRoomId),

    // Answers to questions
    /// What lies in the queues. A room that the user is not in is left out, and that is to be looked
    /// at last: [`Self::Left`] says nothing of a room that is not known here yet.
    ///
    /// Only one such question is under way at a time, for as long as it takes. So it always has to be
    /// answered, also when whoever looks breaks down: with `found: None`.
    Waiting {
        number: u64,
        /// `None`: the store could not be read.
        found: Option<BTreeMap<OwnedRoomId, Queue>>,
        /// The rooms that are on here and off in the SDK.
        still: Vec<OwnedRoomId>,
    },
    /// The people in `rooms` were asked for. The rooms of one question may have different answers.
    Devices {
        number: u64,
        rooms: Vec<OwnedRoomId>,
        answer: Devices,
    },
    /// The members of `rooms` were looked at.
    Members {
        number: u64,
        rooms: Vec<OwnedRoomId>,
    },
}

/// Without the rooms: which rooms somebody writes in is nobody's business.
impl fmt::Debug for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let many = |rooms: usize| Some(format!("{rooms} rooms"));
        let (name, parts) = match self {
            Self::Over => ("Over", vec![]),
            Self::Paused => ("Paused", vec![]),
            Self::Resumed => ("Resumed", vec![]),
            Self::Restarts => ("Restarts", vec![]),
            Self::Began => ("Began", vec![]),
            Self::NetworkGone => ("NetworkGone", vec![]),
            Self::NoAnswer => ("NoAnswer", vec![]),
            Self::Slept => ("Slept", vec![]),
            Self::Answered => ("Answered", vec![]),
            Self::List(fresh) => ("List", vec![Some(fresh.to_string())]),
            Self::MembersUnsure => ("MembersUnsure", vec![]),
            Self::Wrote(_) => ("Wrote", vec![]),
            Self::Changed(_) => ("Changed", vec![]),
            Self::NewsLost => ("NewsLost", vec![]),
            Self::Failed(_) => ("Failed", vec![]),
            Self::Refused(_) => ("Refused", vec![]),
            Self::TryAgain(_) => ("TryAgain", vec![]),
            Self::Left(_) => ("Left", vec![]),
            Self::Waiting {
                number,
                found,
                still,
            } => (
                "Waiting",
                vec![
                    Some(number.to_string()),
                    found.as_ref().and_then(|found| many(found.len())),
                    Some(format!("{} still", still.len())),
                ],
            ),
            Self::Devices {
                number,
                rooms,
                answer,
            } => (
                "Devices",
                vec![
                    Some(number.to_string()),
                    many(rooms.len()),
                    Some(format!("{answer:?}")),
                ],
            ),
            Self::Members { number, rooms } => {
                ("Members", vec![Some(number.to_string()), many(rooms.len())])
            }
        };
        f.write_str(&logsafe::shape(name, parts))
    }
}

/// Without the rooms, as [`Input`].
impl fmt::Debug for Question {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, number, rooms) = match self {
            Self::Waiting { number, rooms, .. } => ("Waiting", number, rooms),
            Self::Devices { number, rooms } => ("Devices", number, rooms),
            Self::Members { number, rooms, .. } => ("Members", number, rooms),
        };
        let parts = [number.to_string(), format!("{} rooms", rooms.len())];
        f.write_str(&logsafe::shape(name, parts.map(Some)))
    }
}
