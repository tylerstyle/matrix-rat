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
//! - What is on its way to the server when a room is switched off arrives all the same.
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
//! - What does not go through a send queue (forwarding, the end of a poll) is not switched here.
//!
//! # Where to find what
//!
//! [`rules`] has the facts and what follows from them. It has no clock, asks nobody and waits for
//! nothing, so that every order of events can be tried in a test. `LateMembers` still decides how
//! the members of a room are looked at, and what of it is remembered. The rules only say when a
//! look is due.
#![cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the rules come first, with their tests; the owner that turns the switches by them is next"
    )
)]

use std::collections::BTreeMap;
use std::fmt;

use matrix_sdk::ruma::OwnedRoomId;

use crate::logsafe;
use crate::time::Instant;

mod rules;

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
    /// The server did not answer in time.
    Silent,
}

/// Something that happened. It says what is so, and nothing of what should follow from it.
pub(super) enum Input {
    // The session
    /// The session has ended. Nothing takes this back.
    Over,
    Paused,
    Resumed,

    // The sync
    /// The sync failed, or is stopped and started anew. An answer that comes before [`Self::Began`]
    /// is one of the sync before.
    Restarts,
    /// The new sync has begun.
    Began,
    /// The system says that the network is gone. The sync is left alone.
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
    /// Something in its queue was sent, changed or taken out.
    Changed(OwnedRoomId),
    /// A message was not sent, for a reason that may pass.
    Failed(OwnedRoomId),
    /// A message was refused for good.
    Refused(OwnedRoomId),
    /// The user tries a message again, or throws one away.
    TryAgain(OwnedRoomId),
    /// The user is no longer in it.
    Left(OwnedRoomId),

    // Answers to questions
    /// What lies in the queues, as it was when `number` was the last news.
    Waiting {
        number: u64,
        found: BTreeMap<OwnedRoomId, Queue>,
    },
    /// The devices of the people in `rooms`, asked for when `number` was the number of the outage.
    Devices {
        number: u64,
        rooms: Vec<OwnedRoomId>,
        answer: Devices,
    },
    /// The members of `rooms` were looked at when `number` was the number of the list.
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
            Self::Failed(_) => ("Failed", vec![]),
            Self::Refused(_) => ("Refused", vec![]),
            Self::TryAgain(_) => ("TryAgain", vec![]),
            Self::Left(_) => ("Left", vec![]),
            Self::Waiting { number, found } => {
                ("Waiting", vec![Some(number.to_string()), many(found.len())])
            }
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
