//! What came into a room before our own membership of it was known, the SDK tells nobody of: it
//! could not apply the notification rules then. Here such rooms are named as their messages
//! come in, and what of them is still news is told once the room's members are there.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::deserialized_responses::{RawAnySyncOrStrippedTimelineEvent, TimelineEvent};
use matrix_sdk::event_cache::RoomEventCacheGenericUpdate;
use matrix_sdk::ruma::{EventId, OwnedEventId, OwnedRoomId, OwnedUserId, RoomId, UserId};
use matrix_sdk::sync::{Notification, RoomUpdates};
use matrix_sdk::{Client, Room};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, mpsc, watch};

use super::event::{is_message, redacted, rules_matched, thread_of};
use super::notice::{NoticeOutcome, at_or_before_receipt_in_stream, notice};
use super::thrown_away::{Line, Message};
use super::{is_fresh, make_room};
use crate::locks::lock_or_recover;
use crate::matrix::MatrixEvent;
use crate::matrix::left::LeftRooms;
use crate::matrix::safety::IgnoredSet;
use crate::time::Instant;

/// Announces what came into rooms before our membership of them was known: the SDK applied
/// no notification rules to that, and so told no one ([`watch`](super::watch())) of it.
pub(super) struct Announcer {
    pub(super) client: Client,
    pub(super) events: crate::matrix::MatrixEventTx,
    pub(super) ignored: watch::Receiver<IgnoredSet>,
    pub(super) left: LeftRooms,
    pub(super) read_here: ReadHere,
    pub(super) line: Line,
}

/// How far the user has read in this session, by room and thread. The SDK knows of a receipt
/// only once the server has sent it back: until then, a message that was just read here is not
/// to be announced late. Each with the time when it was read.
#[derive(Clone, Default)]
pub(in crate::matrix) struct ReadHere(Arc<Mutex<HashMap<ReadIn, (OwnedEventId, Instant)>>>);

/// A room, or the thread in it with this root.
type ReadIn = (OwnedRoomId, Option<String>);

impl ReadHere {
    /// The most rooms and threads remembered. Beyond them the one goes that was read longest
    /// ago: its receipt is back.
    const MOST: usize = 500;

    /// `room` (or its thread `root`) was read up to `newest`.
    pub(in crate::matrix) fn read(&self, room: &RoomId, root: Option<&str>, newest: OwnedEventId) {
        let mut read = lock_or_recover(&self.0);
        let place = (room.to_owned(), root.map(str::to_owned));
        if !read.contains_key(&place) {
            make_room(&mut read, Self::MOST, |(_, at)| *at);
        }
        read.insert(place, (newest, Instant::now()));
    }

    /// Whether the message `id` of `room` (in its thread `root`), one of `events`, was read.
    pub(in crate::matrix) fn covers(
        &self,
        events: &[TimelineEvent],
        room: &RoomId,
        root: Option<&str>,
        id: &EventId,
    ) -> bool {
        let place = (room.to_owned(), root.map(str::to_owned));
        let newest = lock_or_recover(&self.0).get(&place).cloned();
        newest.is_some_and(|(newest, _)| at_or_before_receipt_in_stream(events, id, &[newest]))
    }
}

impl Announcer {
    /// How long a room is looked at after its members came. The SDK takes in an answer of
    /// the server first and hands its messages to the room's cache after that (right after
    /// a login that is an answer with many rooms): what it took in without rules can still
    /// be on its way there.
    const STILL_COMING: Duration = Duration::from_secs(10);

    /// Announces the messages that came without rules into the rooms that `rooms` names, as
    /// their members come: each once, by the rules as they are now and as [`notice`] does
    /// any other. `changes`: the rooms whose cache got something. One task for all rooms,
    /// that keeps none of their messages: after a login the members of hundreds can come
    /// within seconds.
    pub(super) async fn run(
        self,
        mut rooms: mpsc::UnboundedReceiver<OwnedRoomId>,
        mut changes: broadcast::Receiver<RoomEventCacheGenericUpdate>,
    ) {
        // Until when each room is looked at, and which of its messages were.
        let mut looking: HashMap<OwnedRoomId, (Instant, HashSet<OwnedEventId>)> = HashMap::new();
        loop {
            let changed = tokio::select! {
                room = rooms.recv() => {
                    let Some(room) = room else {
                        return;
                    };
                    let until = Instant::now() + Self::STILL_COMING;
                    // (Named again: what was looked at stays so.)
                    looking.entry(room.clone()).or_insert((until, HashSet::new())).0 = until;
                    vec![room]
                }
                change = changes.recv() => match change {
                    Ok(change) => vec![change.room_id],
                    // More at once than there is room for: it could be any of them.
                    Err(RecvError::Lagged(_)) => looking.keys().cloned().collect(),
                    Err(RecvError::Closed) => return,
                },
            };
            let now = Instant::now();
            looking.retain(|_, (until, _)| now < *until);
            for id in changed {
                let Some((_, seen)) = looking.get_mut(&id) else {
                    continue;
                };
                let look = crate::crash::catch_unwind_future(self.look(&id, seen));
                if look.await.is_err() {
                    tracing::warn!("announcing late messages panicked");
                }
            }
        }
    }

    /// One look at what the cache holds of a room.
    async fn look(&self, id: &RoomId, seen: &mut HashSet<OwnedEventId>) {
        let Some(room) = self.client.get_room(id) else {
            return;
        };
        let Some((cache, _handles)) = crate::matrix::cache::room(&room).await else {
            return;
        };
        if let Ok(events) = cache.events().await {
            self.look_at(&room, &events, seen).await;
        }
    }

    /// One look at the messages of `room`, but for those `seen` before.
    async fn look_at(
        &self,
        room: &Room,
        events: &[TimelineEvent],
        seen: &mut HashSet<OwnedEventId>,
    ) {
        let mut late = late_news(events, room.own_user_id());
        late.retain(|event| event.event_id().is_some_and(|id| !seen.contains(id)));
        if late.is_empty() {
            return;
        }
        // Without it our membership is not known after all.
        let Ok(Some(rules)) = room.push_context().await else {
            return;
        };
        for event in late {
            let Some(id) = event.event_id() else {
                continue;
            };
            if !seen.insert(id.to_owned()) {
                continue;
            }
            let root = thread_of(event.raw().json().get());
            if self
                .read_here
                .covers(events, room.room_id(), root.as_deref(), id)
            {
                continue;
            }
            let Some(sent) = event.raw().get_field("origin_server_ts").ok().flatten() else {
                continue;
            };
            let notification = Notification {
                actions: rules.for_event(event.raw()).await,
                event: RawAnySyncOrStrippedTimelineEvent::Sync(event.raw().clone()),
            };
            match notice(notification, room, &self.client, &self.ignored, &self.left).await {
                // (It came out of the cache. If the SDK has put that away since, it is told.)
                NoticeOutcome::Show(notice) | NoticeOutcome::Unplaced(notice) => {
                    let message = Message {
                        id: id.to_owned(),
                        sent,
                        thread: root,
                        is_news: true,
                        event: MatrixEvent::LateNotice(notice),
                    };
                    self.line.take(room, message, &self.events, &self.left);
                }
                NoticeOutcome::Suppressed(room_id) => {
                    let _ = self.events.send(MatrixEvent::SuppressedNotice { room_id });
                }
                NoticeOutcome::Ignore => {}
            }
        }
    }
}

/// Names the rooms in which somebody wrote a message that the SDK took in without
/// notification rules, one at least for each answer that has such a message: it applies none
/// while our own membership is not known. (Of an answer missed here, a room is not named: it
/// is counted and announced only if its members are fetched by [`OwnMembers`](super::OwnMembers).)
pub(super) async fn name_rooms_without_rules(
    own: OwnedUserId,
    mut updates: broadcast::Receiver<RoomUpdates>,
    rooms: mpsc::UnboundedSender<OwnedRoomId>,
) {
    loop {
        let updates = match updates.recv().await {
            Ok(updates) => updates,
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return,
        };
        for (id, update) in updates.joined {
            let mut events = update.timeline.events.iter();
            if events.any(|event| came_without_rules(event, &own)) && rooms.send(id).is_err() {
                return;
            }
        }
    }
}

/// Whether `event`, as an answer of the server brought it, is a message of somebody else that
/// the SDK applied no rules to. (To one that cannot be read it applies none either, wherever it
/// comes.)
pub(super) fn came_without_rules(event: &TimelineEvent, own: &UserId) -> bool {
    event.push_actions().is_none()
        && is_message(event.raw())
        && event
            .raw()
            .deserialize()
            .is_ok_and(|event| event.sender() != own)
}

/// Resolves once the whole list of `room`'s members is there, whoever asked for it (`false`:
/// nobody will ever tell, or we are no longer in the room).
pub(super) async fn members_came(room: Room) -> bool {
    let mut changes = room.subscribe_info();
    while !room.are_members_synced() {
        if room.state() != matrix_sdk::RoomState::Joined || changes.next().await.is_none() {
            return false;
        }
    }
    true
}

/// The next room that is named.
pub(super) async fn next_named(
    named: &mut Option<mpsc::UnboundedReceiver<OwnedRoomId>>,
) -> Option<OwnedRoomId> {
    named.as_mut()?.recv().await
}

/// Of a room's messages (`events`, oldest first) those that may have to be announced late:
/// fresh, taken in without notification rules (or with none that matched, see
/// [`rules_matched`]), and not followed by something of ours. Who has written after a
/// message has read it; in a thread that goes for the thread alone.
fn late_news<'a>(events: &'a [TimelineEvent], own: &UserId) -> Vec<&'a TimelineEvent> {
    let mut wrote_in = HashSet::new();
    let mut late = Vec::new();
    for event in events.iter().rev() {
        let raw = event.raw();
        let thread = thread_of(raw.json().get());
        let sender = raw.get_field::<OwnedUserId>("sender").ok().flatten();
        if sender.as_deref() == Some(own) {
            wrote_in.insert(thread);
            continue;
        }
        let sent = raw.get_field("origin_server_ts").ok().flatten();
        if sent.is_some_and(is_fresh)
            && !rules_matched(event)
            && !redacted(raw)
            && !wrote_in.contains(&thread)
        {
            late.push(event);
        }
    }
    late.reverse();
    late
}

#[cfg(test)]
mod tests;
