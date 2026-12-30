//! Messages that the SDK tells of and does not keep: whether they are news, the server is asked.
//!
//! Somebody accepts an invitation, here or in another client. The server's next answer brings the
//! room with our join, and up to twenty messages from before it. If that answer is taken in before
//! the SDK knows of the join (here on a busy machine, as the answer to the join itself is still on
//! its way), the room is an invitation to the SDK still. A server can say in the same answer that
//! we are in the room. Continuwuity does not (see `still_joined`). Then the SDK (0.21) applies the
//! notification rules to the messages, tells of each, and throws them away, as an invitation has no
//! messages: the room's cache never gets them. So it goes with every answer until the SDK knows.
//!
//! Whether a message is news goes by the order in the room ([`notice`](super::notice)): what was
//! written before the join is not, nor what was read elsewhere. Of these messages the server alone
//! has the order. So they wait here, while it is asked for the newest messages of their room, once
//! for all that came with one answer. What comes into the room meanwhile waits behind them, so all
//! of it is told in its order. Without an answer they are told: one too many rather than one missed.
//!
//! Nothing is written down for this, neither into the stores nor into the room's cache. So it needs
//! no word of the write fence, and the messages come into the cache as the room is opened.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::api::client::message::get_message_events::v3::Request as MessagesOf;
use matrix_sdk::ruma::{MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedRoomId, RoomId, UInt};

use super::notice::{Place, has, place};
use super::{Told, is_fresh};
use crate::locks::lock_or_recover;
use crate::logsafe;
use crate::matrix::left::LeftRooms;
use crate::matrix::{MatrixEvent, MatrixEventTx};
use crate::rt;

/// How long the server has for an answer, and a message waits at most, or twice that if it came
/// while the server was asked for others. (Where there is no answer, nothing more is asked while
/// messages wait in that room.)
const PATIENCE: Duration = Duration::from_secs(10);

/// How many of a room's messages the server is asked for: the twenty that an answer brings at most,
/// and those that can have come since.
const NEWEST: u16 = 60;

/// The most messages that wait in one room, and the most rooms where some do. What is beyond is
/// told at once.
const MOST_IN_A_ROOM: usize = 100;
const MOST_ROOMS: usize = 20;

/// A message that is to be told.
pub(super) struct Message {
    pub(super) id: OwnedEventId,
    pub(super) sent: MilliSecondsSinceUnixEpoch,
    /// The thread that it belongs to, if any.
    pub(super) thread: Option<String>,
    /// The room's cache has it, and says so. Otherwise the server is asked.
    pub(super) is_news: bool,
    /// What tells the app of it.
    pub(super) event: MatrixEvent,
}

/// Through here goes whatever is told of a message: each once, and those of a room in its order.
#[derive(Clone, Default)]
pub(in crate::matrix) struct Line {
    told: Told,
    waits: Arc<Mutex<Waits>>,
}

/// The messages that wait, by their room, with a task for each room that has some.
#[derive(Default)]
struct Waits {
    rooms: HashMap<OwnedRoomId, Vec<Message>>,
    tasks: rt::JoinSet<()>,
    ended: bool,
}

impl Line {
    /// Tells `events` of `message` in `room`: at once, if it is news and nothing waits before it.
    pub(super) fn take(
        &self,
        room: &Room,
        message: Message,
        events: &MatrixEventTx,
        left: &LeftRooms,
    ) {
        let mut guard = lock_or_recover(&self.waits);
        let waits = &mut *guard;
        if waits.ended {
            return;
        }
        if let Some(before) = waits.rooms.get_mut(room.room_id()) {
            if before.len() < MOST_IN_A_ROOM {
                before.push(message);
                return;
            }
        } else if !message.is_news && waits.rooms.len() < MOST_ROOMS {
            waits.rooms.insert(room.room_id().to_owned(), vec![message]);
            // (Those that have ended go.)
            while waits.tasks.try_join_next().is_some() {}
            let (line, room) = (self.clone(), room.clone());
            let (events, left) = (events.clone(), left.clone());
            waits.tasks.spawn(async move {
                let seen_to = line.see_to(&room, &events, &left);
                if crate::crash::catch_unwind_future(seen_to).await.is_err() {
                    tracing::warn!("asking for the order of messages panicked");
                    lock_or_recover(&line.waits).rooms.remove(room.room_id());
                }
            });
            return;
        }
        drop(guard);
        self.tell(message, events);
    }

    fn tell(&self, message: Message, events: &MatrixEventTx) {
        if self.told.first(&message.id) {
            let _ = events.send(message.event);
        }
    }

    /// The session is over: nothing is told any more.
    pub(super) fn end(&self) {
        let mut waits = lock_or_recover(&self.waits);
        waits.ended = true;
        waits.tasks.abort_all();
        waits.rooms.clear();
    }

    /// Tells what is news of the messages that wait in `room`, until there are none.
    async fn see_to(&self, room: &Room, events: &MatrixEventTx, left: &LeftRooms) {
        let mut newest = Vec::new();
        let mut answers = true;
        while let Some(messages) = self.next(room.room_id()) {
            let is_known = |message: &Message| message.is_news || has(&newest, &message.id);
            if answers && !messages.iter().all(is_known) {
                match ask_for_the_newest(room).await {
                    Some(there) => newest = there,
                    None => answers = false,
                }
            }
            for message in messages {
                let thread = message.thread.as_deref();
                let is_behind_us = !message.is_news
                    && place(room, &newest, &message.id, thread).await == Place::BehindUs;
                // (A page can have been frozen while it waited, and the room left.)
                if !is_behind_us && is_fresh(message.sent) && !left.gone(room) {
                    self.tell(message, events);
                }
            }
        }
    }

    /// The messages that wait in the room `id` now. If there are none, nobody sees to it any more.
    fn next(&self, id: &RoomId) -> Option<Vec<Message>> {
        let mut waits = lock_or_recover(&self.waits);
        let messages = std::mem::take(waits.rooms.get_mut(id)?);
        if messages.is_empty() {
            waits.rooms.remove(id);
            return None;
        }
        Some(messages)
    }
}

/// The newest messages of `room`, oldest first, as the server has them. (Not by `Room::messages`:
/// that decrypts them, too, and here only their order counts.)
async fn ask_for_the_newest(room: &Room) -> Option<Vec<TimelineEvent>> {
    let mut request = MessagesOf::backward(room.room_id().to_owned());
    request.limit = UInt::from(NEWEST);
    let client = room.client();
    let why = match rt::timeout(PATIENCE, client.send(request)).await {
        Ok(Ok(answer)) => {
            let newest_first = answer.chunk.into_iter().take(NEWEST.into());
            let events = newest_first.map(|event| TimelineEvent::from_plaintext(event.cast()));
            let mut events: Vec<_> = events.collect();
            events.reverse();
            return Some(events);
        }
        Ok(Err(err)) => logsafe::kind(&err),
        Err(_) => logsafe::TIMED_OUT,
    };
    tracing::debug!(%why, "could not ask for the order of messages");
    None
}

#[cfg(test)]
mod tests;
