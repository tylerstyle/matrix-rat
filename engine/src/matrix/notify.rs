//! Turns the SDK's notifications (messages that the account's push rules say deserve
//! one) into plain notices for the UI, which decides whether to show them.

mod late_counts;
mod own_members;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::deserialized_responses::{RawAnySyncOrStrippedTimelineEvent, TimelineEvent};
use matrix_sdk::event_cache::RoomEventCacheGenericUpdate;
use matrix_sdk::ruma::events::receipt::{ReceiptThread, ReceiptType};
use matrix_sdk::ruma::events::room::message::MessageType;
use matrix_sdk::ruma::events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{
    EventId, MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedRoomId, OwnedUserId, RoomId, UserId,
};
use matrix_sdk::sync::Notification;
use matrix_sdk::{Client, Room};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, mpsc, watch};

use super::MatrixEvent;
use super::left::LeftRooms;
use super::safety::{IgnoredSet, is_ignored_in};
use crate::locks::lock_or_recover;
use crate::text::{sanitize_line, truncate};
use crate::time::{Instant, SystemTime, UNIX_EPOCH};

pub use own_members::OwnMembers;

/// Messages older than this when they arrive are history catching up, not news.
pub const FRESH: Duration = Duration::from_secs(120);
const BODY_COLUMNS: usize = 240;

/// Something worth telling the user about while they are looking elsewhere.
#[derive(Clone, PartialEq, Eq)]
pub struct Notice {
    pub room_id: String,
    /// Room name; for a direct chat this is the other person.
    pub room: String,
    pub sender: String,
    pub body: String,
    /// A mention or keyword hit, as opposed to an ordinary message.
    pub highlight: bool,
    /// Event id of the thread the message belongs to, if any.
    pub thread: Option<String>,
}

/// Hand-written: the text of a message does not belong in a log.
impl std::fmt::Debug for Notice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Notice(highlight: {})", self.highlight)
    }
}

/// Invitations carry no time, so old ones cannot be told from new ones. The first
/// syncs of a session deliver every pending invitation again; those are not news.
const SETTLE: Duration = Duration::from_secs(20);

#[derive(Default)]
struct WatchState {
    events: Option<crate::matrix::MatrixEventTx>,
    /// When the first room list arrived: the session is up from then on.
    armed: Option<crate::time::Instant>,
    /// Rooms whose invitation has been announced.
    invited: std::collections::HashSet<String>,
    told: Told,
}

/// The messages that were announced, each for as long as it is news. The server can send one
/// again, and the SDK tells of it again then, also of one that was announced late.
#[derive(Clone, Default)]
pub(super) struct Told(Arc<Mutex<HashMap<OwnedEventId, Instant>>>);

impl Told {
    /// The most messages remembered; beyond them the oldest goes.
    const MOST: usize = 500;

    /// Whether the message `id`, which is to be announced now, is so for the first time.
    fn first(&self, id: &EventId) -> bool {
        let now = Instant::now();
        let mut told = lock_or_recover(&self.0);
        told.retain(|_, at| now.saturating_duration_since(*at) <= FRESH);
        if !told.contains_key(id) {
            make_room(&mut told, Self::MOST, |at| *at);
        }
        told.insert(id.to_owned(), now).is_none()
    }
}

/// Makes room for one more in `map`, which holds `most`: the oldest goes, as `since` tells.
fn make_room<K, V>(map: &mut HashMap<K, V>, most: usize, since: impl Fn(&V) -> Instant)
where
    K: Clone + Eq + std::hash::Hash,
{
    if map.len() < most {
        return;
    }
    let oldest = map.iter().min_by_key(|(_, value)| since(value));
    if let Some(oldest) = oldest.map(|(key, _)| key.clone()) {
        map.remove(&oldest);
    }
}

/// Keeps notices flowing while it lives. The handler itself cannot be removed from
/// the client, and the client may outlive the session in background tasks; dropping
/// this takes the channel away from the handler, so the worker's event channel can
/// close.
pub struct Watch(std::sync::Arc<std::sync::Mutex<WatchState>>);

impl Watch {
    /// The first room list is in. Invitations count as news once the session has
    /// settled after this, however long the start took.
    pub fn arm(&self) {
        let mut state = lock_or_recover(&self.0);
        state.armed.get_or_insert_with(crate::time::Instant::now);
    }

    /// What was announced, for whoever else announces something.
    pub(super) fn told(&self) -> Told {
        lock_or_recover(&self.0).told.clone()
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        lock_or_recover(&self.0).events.take();
    }
}

/// Registers the handler for this session.
pub async fn watch(
    client: &Client,
    events: crate::matrix::MatrixEventTx,
    ignored: watch::Receiver<IgnoredSet>,
    left: LeftRooms,
) -> Watch {
    let state = std::sync::Arc::new(std::sync::Mutex::new(WatchState {
        events: Some(events),
        ..WatchState::default()
    }));
    let watch = Watch(state.clone());
    client
        .register_notification_handler(move |notification, room, client| {
            let invitation = matches!(
                notification.event,
                RawAnySyncOrStrippedTimelineEvent::Stripped(_)
            );
            let message = match &notification.event {
                RawAnySyncOrStrippedTimelineEvent::Sync(raw) => {
                    raw.get_field::<OwnedEventId>("event_id").ok().flatten()
                }
                RawAnySyncOrStrippedTimelineEvent::Stripped(_) => None,
            };
            let (events, told) = {
                let mut state = lock_or_recover(&state);
                let told = state.told.clone();
                let settled = state.armed.is_some_and(|at| at.elapsed() >= SETTLE);
                // An invitation is announced once per room, and only as news.
                if invitation && !(settled && state.invited.insert(room.room_id().to_string())) {
                    // Seen during the start: remember it, so it is not news later.
                    state.invited.insert(room.room_id().to_string());
                    (None, told)
                } else {
                    (state.events.clone(), told)
                }
            };
            let (ignored, left) = (ignored.clone(), left.clone());
            async move {
                let Some(events) = events else {
                    return;
                };
                match notice(notification, &room, &client, &ignored, &left).await {
                    NoticeOutcome::Show(notice) => {
                        if message.is_none_or(|id| told.first(&id)) {
                            let _ = events.send(MatrixEvent::Notice(notice));
                        }
                    }
                    NoticeOutcome::Suppressed(room_id) => {
                        let _ = events.send(MatrixEvent::SuppressedNotice { room_id });
                    }
                    NoticeOutcome::Ignore => {}
                }
            }
        })
        .await;
    watch
}

enum NoticeOutcome {
    Show(Notice),
    Suppressed(String),
    Ignore,
}

async fn notice(
    notification: Notification,
    room: &Room,
    client: &Client,
    ignored: &watch::Receiver<IgnoredSet>,
    left: &LeftRooms,
) -> NoticeOutcome {
    // Left here: a sync answer that was on its way can bring the room back, looking
    // joined and with its last messages (see `super::left`). Those are not news.
    if left.gone(room) {
        return NoticeOutcome::Ignore;
    }
    if !notification
        .actions
        .iter()
        .any(|action| action.should_notify())
    {
        return NoticeOutcome::Ignore;
    }
    let highlight = notification
        .actions
        .iter()
        .any(|action| action.is_highlight());
    let room_name = super::names::room_name(room).await;
    let mut thread = None;
    let (sender, body) = match &notification.event {
        RawAnySyncOrStrippedTimelineEvent::Sync(raw) => {
            thread = thread_of(raw.json().get());
            let Ok(event) = raw.deserialize() else {
                return NoticeOutcome::Ignore;
            };
            // `m.rtc.notification` is handled by `calls::Calls` as `CallRinging`.
            if super::calls::is_rtc_notification(&event) {
                return NoticeOutcome::Ignore;
            }
            if Some(event.sender()) == client.user_id() {
                return NoticeOutcome::Ignore;
            }
            if !is_fresh(event.origin_server_ts()) {
                return NoticeOutcome::Ignore;
            }
            if is_ignored(client, ignored, event.sender()) {
                return NoticeOutcome::Suppressed(room.room_id().to_string());
            }
            if is_behind_us(room, event.event_id(), thread.as_deref()).await {
                return NoticeOutcome::Ignore;
            }
            let sender = super::search::member_name(room, event.sender()).await;
            (sender, describe(&event))
        }
        // An invitation: only the bare facts are known.
        RawAnySyncOrStrippedTimelineEvent::Stripped(raw) => {
            let inviter: Option<matrix_sdk::ruma::OwnedUserId> = match room.invite_details().await {
                Ok(invite) => Some(invite.inviter_id),
                Err(_) => serde_json::from_str::<serde_json::Value>(raw.json().get())
                    .ok()
                    .and_then(|value| value.get("sender")?.as_str()?.try_into().ok()),
            };
            if let Some(user) = &inviter
                && is_ignored(client, ignored, user)
            {
                return NoticeOutcome::Suppressed(room.room_id().to_string());
            }
            (String::new(), "You are invited to this room".to_owned())
        }
    };
    NoticeOutcome::Show(Notice {
        room_id: room.room_id().to_string(),
        room: sanitize_line(&room_name),
        sender: sanitize_line(&sender),
        body: truncate(sanitize_line(&body).trim(), BODY_COLUMNS),
        highlight,
        thread,
    })
}

/// Whether `user` is ignored: here, or as the server last said. A new list can come in the same
/// answer as the message (or the call), and this is asked before the tracker has had its turn.
/// The SDK has it in memory by then: from its store at the start, and from an answer before
/// anybody hears of the messages in it. (So somebody who is no longer ignored stays quiet until
/// the server has sent that back.)
pub(super) fn is_ignored(
    client: &Client,
    ignored: &watch::Receiver<IgnoredSet>,
    user: &UserId,
) -> bool {
    let as_told = client.subscribe_to_ignore_user_list_changes();
    is_ignored_in(ignored, user) || as_told.read().iter().any(|id| id == user)
}

/// Whether a message sent at `sent` is news still.
fn is_fresh(sent: MilliSecondsSinceUnixEpoch) -> bool {
    let sent = UNIX_EPOCH + Duration::from_millis(sent.0.into());
    SystemTime::now().duration_since(sent).unwrap_or_default() <= FRESH
}

/// Whether `event_id` appears in `events` (oldest first) at or before any event
/// carrying one of our stored read receipts (`receipts`).
///
/// Walks from newest to oldest so a duplicate re-delivered later in the stream is
/// judged by its latest position (matching the SDK's `find_and_process_events`).
/// Never uses clocks (`receipt.ts` vs `origin_server_ts`), because late-arriving
/// bridged or federated messages can carry an `origin_server_ts` older than a receipt
/// that was sent before they arrived in the room's stream. Returns `false` whenever
/// ordering is not known locally.
fn at_or_before_receipt_in_stream(
    events: &[TimelineEvent],
    event_id: &EventId,
    receipts: &[OwnedEventId],
) -> bool {
    let mut seen_receipt = false;
    for event in events.iter().rev() {
        let Some(id) = event.event_id() else {
            continue;
        };
        if receipts
            .iter()
            .any(|receipt| receipt.as_str() == id.as_str())
        {
            seen_receipt = true;
        }
        if id == event_id {
            return seen_receipt;
        }
    }
    false
}

/// Whether the message `event_id` stands before the event with which we came into the room, as
/// `events` (oldest first) has them: with a join the server sends the last messages from before
/// it as well. (By that order, not by clocks: see [`at_or_before_receipt_in_stream`]. If the
/// join is not among them, they are all from after it.)
fn before_we_joined(events: &[TimelineEvent], own: &UserId, event_id: &EventId) -> bool {
    let mut joined = false;
    for event in events.iter().rev() {
        joined = joined || is_our_join(event, own);
        if event.event_id().is_some_and(|id| id == event_id) {
            return joined;
        }
    }
    false
}

/// Whether we came into the room with `event`. (A new name or picture of ours looks the same but
/// for what was there before.)
fn is_our_join(event: &TimelineEvent, own: &UserId) -> bool {
    #[derive(serde::Deserialize)]
    struct Member {
        #[serde(rename = "type")]
        kind: String,
        content: Membership,
        #[serde(default)]
        unsigned: Before,
    }
    #[derive(serde::Deserialize)]
    struct Membership {
        membership: Option<String>,
    }
    #[derive(Default, serde::Deserialize)]
    struct Before {
        prev_content: Option<Membership>,
    }
    let joined = |content: &Membership| content.membership.as_deref() == Some("join");
    // (Most are messages: they have no state key.)
    let whose = event.raw().get_field::<String>("state_key").ok().flatten();
    whose.as_deref() == Some(own.as_str())
        && serde_json::from_str::<Member>(event.raw().json().get()).is_ok_and(|member| {
            member.kind == "m.room.member"
                && joined(&member.content)
                && !member.unsigned.prev_content.as_ref().is_some_and(joined)
        })
}

/// Whether the message `event_id` of `room` (in `thread`, if it belongs to one) is none of the
/// news there: it was read, or written before we joined.
///
/// Store and event-cache reads only (no network). Checks both public (`m.read`) and
/// private (`m.read.private`) receipts for `Unthreaded` and either `Thread(root)`
/// (for an event in a thread — the room's `"main"` receipt says nothing about
/// threads) or `Main` (for a main-timeline event).
///
/// So it is only when:
/// - one of our own receipts points directly at `event_id`, or
/// - `event_id` sits at or before one of those receipt events, or before our own join, in
///   the room's cached stream (`RoomEventCache::events`, which the SDK updates from the sync
///   response before running notification handlers).
///
/// When stream ordering between `event_id` and the receipt or the join cannot be established
/// from the cache, returns `false` so the message is still announced rather than risking a
/// missed notice.
async fn is_behind_us(room: &Room, event_id: &EventId, thread: Option<&str>) -> bool {
    let own = room.own_user_id();
    let scoped = match thread {
        Some(root) => OwnedEventId::try_from(root).ok().map(ReceiptThread::Thread),
        None => Some(ReceiptThread::Main),
    };
    let mut receipts = Vec::new();
    for receipt_thread in [Some(ReceiptThread::Unthreaded), scoped]
        .into_iter()
        .flatten()
    {
        for kind in [ReceiptType::Read, ReceiptType::ReadPrivate] {
            match room.load_user_receipt(kind, &receipt_thread, own).await {
                Ok(Some((seen_at, _receipt))) => {
                    if seen_at == event_id {
                        return true;
                    }
                    receipts.push(seen_at);
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::debug!(
                        why = %crate::logsafe::kind(&err),
                        "could not load own read receipt for notice"
                    );
                }
            }
        }
    }
    let Some((cache, _handles)) = super::cache::room(room).await else {
        return false;
    };
    match cache.events().await {
        Ok(events) => {
            at_or_before_receipt_in_stream(&events, event_id, &receipts)
                || before_we_joined(&events, own, event_id)
        }
        Err(err) => {
            tracing::debug!(
                why = %crate::logsafe::event_cache(&err),
                "could not read event cache for the order of a notice"
            );
            false
        }
    }
}

/// The thread an event belongs to, read from its `m.thread` relation.
fn thread_of(event_json: &str) -> Option<String> {
    let event: serde_json::Value = serde_json::from_str(event_json).ok()?;
    let relation = event.get("content")?.get("m.relates_to")?;
    (relation.get("rel_type")?.as_str()? == "m.thread")
        .then(|| relation.get("event_id")?.as_str().map(sanitize_line))
        .flatten()
}

/// Announces what came into rooms before our membership of them was known: the SDK applied
/// no notification rules to that, and so told no one ([`watch`]) of it.
struct Announcer {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    ignored: watch::Receiver<IgnoredSet>,
    left: LeftRooms,
    read_here: ReadHere,
    told: Told,
}

/// How far the user has read in this session, by room and thread. The SDK knows of a receipt
/// only once the server has sent it back: until then, a message that was just read here is not
/// to be announced late. Each with the time when it was read.
#[derive(Clone, Default)]
pub(super) struct ReadHere(Arc<Mutex<HashMap<ReadIn, (OwnedEventId, Instant)>>>);

/// A room, or the thread in it with this root.
type ReadIn = (OwnedRoomId, Option<String>);

impl ReadHere {
    /// The most rooms and threads remembered. Beyond them the one goes that was read longest
    /// ago: its receipt is back.
    const MOST: usize = 500;

    /// `room` (or its thread `root`) was read up to `newest`.
    pub(super) fn read(&self, room: &RoomId, root: Option<&str>, newest: OwnedEventId) {
        let mut read = lock_or_recover(&self.0);
        let place = (room.to_owned(), root.map(str::to_owned));
        if !read.contains_key(&place) {
            make_room(&mut read, Self::MOST, |(_, at)| *at);
        }
        read.insert(place, (newest, Instant::now()));
    }

    /// Whether the message `id` of `room` (in its thread `root`), one of `events`, was read.
    pub(super) fn covers(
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
    async fn run(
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
        let Some((cache, _handles)) = super::cache::room(&room).await else {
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
            let notification = Notification {
                actions: rules.for_event(event.raw()).await,
                event: RawAnySyncOrStrippedTimelineEvent::Sync(event.raw().clone()),
            };
            let said =
                match notice(notification, room, &self.client, &self.ignored, &self.left).await {
                    NoticeOutcome::Show(notice) if self.told.first(id) => {
                        MatrixEvent::LateNotice(notice)
                    }
                    NoticeOutcome::Show(_) => continue,
                    NoticeOutcome::Suppressed(room_id) => MatrixEvent::SuppressedNotice { room_id },
                    NoticeOutcome::Ignore => continue,
                };
            let _ = self.events.send(said);
        }
    }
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

/// Whether the notification rules were applied to an event and one matched. Without that
/// it is unknown whether they were applied at all: an event without rules comes back from
/// the SDK's store with empty ones.
fn rules_matched(event: &TimelineEvent) -> bool {
    event
        .push_actions()
        .is_some_and(|actions| !actions.is_empty())
}

/// Whether an event was redacted, as the SDK tells (a `redacted_because` that is not null).
fn redacted(raw: &Raw<AnySyncTimelineEvent>) -> bool {
    raw.get_field::<serde_json::Value>("unsigned")
        .ok()
        .flatten()
        .is_some_and(|unsigned| {
            unsigned
                .get("redacted_because")
                .is_some_and(|because| !because.is_null())
        })
}

/// One line saying what happened.
fn describe(event: &AnySyncTimelineEvent) -> String {
    let AnySyncTimelineEvent::MessageLike(event) = event else {
        return "New activity".to_owned();
    };
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign ruma AnySyncMessageLikeEvent and MessageType"
    )]
    match event {
        AnySyncMessageLikeEvent::RoomMessage(message) => match message.as_original() {
            Some(message) => match &message.content.msgtype {
                MessageType::Image(_) => "sent a picture".to_owned(),
                MessageType::Video(_) => "sent a video".to_owned(),
                MessageType::Audio(audio) => {
                    if audio.voice.is_some() {
                        "sent a voice message".to_owned()
                    } else {
                        "sent an audio message".to_owned()
                    }
                }
                MessageType::Location(loc) => {
                    format!("sent a location: {}", super::convert::location_label(loc))
                }
                MessageType::File(file) => format!("sent a file: {}", file.filename()),
                other => super::asked::body(other),
            },
            None => "New activity".to_owned(),
        },
        AnySyncMessageLikeEvent::RoomEncrypted(_) => "Encrypted message".to_owned(),
        AnySyncMessageLikeEvent::Sticker(_) => "sent a sticker".to_owned(),
        AnySyncMessageLikeEvent::UnstablePollStart(poll) => match poll.as_original() {
            Some(poll) => format!(
                "started a poll: {}",
                poll.content.poll_start().question.text
            ),
            None => "New activity".to_owned(),
        },
        AnySyncMessageLikeEvent::PollStart(_) => "started a poll".to_owned(),
        AnySyncMessageLikeEvent::UnstablePollResponse(_)
        | AnySyncMessageLikeEvent::PollResponse(_) => "voted in a poll".to_owned(),
        AnySyncMessageLikeEvent::UnstablePollEnd(_) | AnySyncMessageLikeEvent::PollEnd(_) => {
            "ended a poll".to_owned()
        }
        _ => "New activity".to_owned(),
    }
}

#[cfg(test)]
mod late_tests;

#[cfg(test)]
mod tests;
