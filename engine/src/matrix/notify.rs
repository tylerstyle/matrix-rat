//! Turns the SDK's notifications (messages that the account's push rules say deserve
//! one) into plain notices for the UI, which decides whether to show them.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::deserialized_responses::{RawAnySyncOrStrippedTimelineEvent, TimelineEvent};
use matrix_sdk::event_cache::{RoomEventCache, RoomEventCacheGenericUpdate};
use matrix_sdk::ruma::events::receipt::{ReceiptThread, ReceiptType};
use matrix_sdk::ruma::events::room::message::MessageType;
use matrix_sdk::ruma::events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent};
use matrix_sdk::ruma::push::Action;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{
    EventId, MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedRoomId, OwnedUserId, RoomId, UserId,
};
use matrix_sdk::sync::{Notification, RoomUpdates};
use matrix_sdk::{Client, Room};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, mpsc, watch};

use super::MatrixEvent;
use super::direct::Door;
use super::left::LeftRooms;
use super::safety::{IgnoredSet, is_ignored_in};
use crate::locks::lock_or_recover;
use crate::rt;
use crate::text::{sanitize_line, truncate};
use crate::time::{Instant, SystemTime, UNIX_EPOCH};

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

/// Names the rooms in which somebody wrote a message that the SDK took in without
/// notification rules, one at least for each answer that has such a message: it applies none
/// while our own membership is not known. (Of an answer missed here, a room is not named: it
/// is counted and announced only if its members are fetched by [`OwnMembers`].)
async fn name_rooms_without_rules(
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
fn came_without_rules(event: &TimelineEvent, own: &UserId) -> bool {
    event.push_actions().is_none()
        && is_message(event.raw())
        && event
            .raw()
            .deserialize()
            .is_ok_and(|event| event.sender() != own)
}

/// Resolves once the whole list of `room`'s members is there, whoever asked for it (`false`:
/// nobody will ever tell, or we are no longer in the room).
async fn members_came(room: Room) -> bool {
    let mut changes = room.subscribe_info();
    while !room.are_members_synced() {
        if room.state() != matrix_sdk::RoomState::Joined || changes.next().await.is_none() {
            return false;
        }
    }
    true
}

/// The next room that is named.
async fn next_named(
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

/// One task that [`OwnMembers`] started for a room; its answer comes with this.
struct Task {
    room_id: OwnedRoomId,
    number: u64,
}

/// The rooms that a task of one kind runs for, each with the number of that task. A room we are
/// no longer in is taken out. If we join it again, a task from before can still answer, and
/// another one can run for the room by then: the number tells them apart.
#[derive(Default)]
struct Running {
    rooms: HashMap<OwnedRoomId, u64>,
    /// How many were started.
    started: u64,
}

impl Running {
    fn start(&mut self, room_id: OwnedRoomId) -> Task {
        self.started += 1;
        self.rooms.insert(room_id.clone(), self.started);
        Task {
            room_id,
            number: self.started,
        }
    }

    /// Takes note that `task` has answered: `false` if that is not of interest any more, as we
    /// were out of the room since it was started.
    fn ended(&mut self, task: &Task) -> bool {
        let runs = self.rooms.get(&task.room_id) == Some(&task.number);
        if runs {
            self.rooms.remove(&task.room_id);
        }
        runs
    }
}

/// Outcome of one background late-notification recount.
struct LateCountOutcome {
    counts: LateCounts,
    known: HashMap<OwnedEventId, Late>,
    done: bool,
}

/// What a room's messages without rules add to the SDK's counts.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct LateCounts {
    /// Notifications and mentions among them.
    late: (u64, u64),
    /// What the SDK counted as such by itself when they were counted.
    beside: (u64, u64),
}

impl LateCounts {
    /// What to add to the SDK's counts now that they are `counted`. It can apply the rules to
    /// a message after all (one that the server sends again, or whose key came): until the
    /// late ones are counted anew, whatever it counts more may be one of them.
    fn to_add(self, counted: (u64, u64)) -> (u64, u64) {
        let left =
            |late: u64, before: u64, now: u64| late.saturating_sub(now.saturating_sub(before));
        (
            left(self.late.0, self.beside.0, counted.0),
            left(self.late.1, self.beside.1, counted.1),
        )
    }
}

/// What the SDK counts in a room by itself: notifications and mentions.
fn counted(room: &Room) -> (u64, u64) {
    (room.num_unread_notifications(), room.num_unread_mentions())
}

/// What late counts were made from: the SDK's count of unread messages, what it [`counted`]
/// of them by itself, and what was read last.
type LateStamp = (u64, (u64, u64), Option<OwnedEventId>);

/// Notification rules can only be applied in a room where our own membership is
/// known locally. Servers normally send it along with the room; some do not (Continuwuity
/// 26.11 ignores sliding sync's `$ME`), and then neither notifications nor notification
/// counts work there. This fetches the member list of such rooms, once per room, a few
/// at a time. Dropping it stops the fetches.
///
/// What came with such a room before the fetch ended (a new room's first answer, a room's
/// newest message right after logging in) the SDK took in without rules, and it counts
/// that as messages that neither notify nor mention us, for good.
/// [`Self::compute_late_counts`] applies the rules to what of it is still unread, and an
/// [`Announcer`] announces what is still news.
///
/// Somebody else can have the members fetched first: whoever opens the room or looks at a
/// person in it. So the rooms with such messages are named as they come
/// ([`name_rooms_without_rules`]), and each is seen to once our membership is known there,
/// however that came about ([`Self::see_to_unruled`]).
///
/// The SDK's store gives such messages back with empty rules, which cannot be told from
/// rules that matched nothing, and the SDK reloads a room from there whenever nobody looks
/// at it any more, as after fetching back to what was read last. In these rooms the rules
/// are therefore applied to both kinds, and what the SDK counted but holds no longer is
/// loaded again ([`Self::counted_events`]). After a restart they are rooms like any other:
/// one still unread then is counted as the SDK counts it.
///
/// All of this is remembered of joined rooms only ([`Self::forget_left`]).
#[derive(Default)]
pub struct OwnMembers {
    tried: HashSet<OwnedRoomId>,
    /// Rooms where our membership is known; nothing to do there.
    fine: HashSet<OwnedRoomId>,
    /// Rooms whose local membership check is currently running in [`Self::checks`].
    checking: Running,
    /// Rooms whose local membership check panicked; held in cooldown so a broken store
    /// entry cannot spin in a tight respawn loop.
    failed_checks: HashMap<OwnedRoomId, Instant>,
    /// Total panic count per room; once a room hits [`Self::MAX_CHECK_PANICS`] it moves
    /// permanently to [`Self::tried`] instead of panicking every 5 minutes all day.
    panic_counts: HashMap<OwnedRoomId, u8>,
    /// Rooms whose local check found no own membership and are waiting for a fetch slot
    /// in [`Self::fetches`].
    missing: HashSet<OwnedRoomId>,
    /// Local store checks (`get_member_no_sync`) off the session loop so startup never
    /// blocks the room list or opening a room. Each answers whether our membership is known,
    /// or `None` if it panicked.
    checks: rt::JoinSet<(Task, Option<bool>)>,
    /// Rooms whose members are being fetched in [`Self::fetches`].
    fetching: Running,
    /// Each fetch answers whether its room has unread messages, or `None` if it failed.
    fetches: rt::JoinSet<(Task, Option<bool>)>,
    /// Rooms whose membership was fetched, where unread messages may be without rules,
    /// each with what the rules make of such messages, worked out once. A room goes once
    /// nothing such can be left (see [`Self::cached_late_counts`]).
    late: HashMap<OwnedRoomId, HashMap<OwnedEventId, Late>>,
    /// Precomputed counts for rooms in [`Self::late`], read synchronously by `summarize()`
    /// without awaiting the event cache on the session loop.
    late_cached: HashMap<OwnedRoomId, LateCounts>,
    /// What was already computed from or is in flight per room in [`Self::late`], avoiding
    /// redundant event-cache reads when nothing changed.
    late_stamp: HashMap<OwnedRoomId, LateStamp>,
    /// Rooms whose late counts are currently being computed in [`Self::late_tasks`].
    late_counting: Running,
    /// Background event-cache reads for late counts (`None`: it panicked).
    late_tasks: rt::JoinSet<(Task, Option<LateCountOutcome>)>,
    /// Tells the [`Announcer`] of a room whose members came (nobody in most tests).
    announce: Option<mpsc::UnboundedSender<OwnedRoomId>>,
    /// The rooms that [`name_rooms_without_rules`] names (nobody does in most tests).
    named: Option<mpsc::UnboundedReceiver<OwnedRoomId>>,
    /// Those of them that are not seen to yet, [`Self::MOST`] of them.
    unruled: HashSet<OwnedRoomId>,
    /// Rooms in [`Self::unruled`] that [`Self::lists`] waits for.
    awaited: Running,
    /// Each waits for the member list of one room, and answers whether it came
    /// ([`members_came`]).
    lists: rt::JoinSet<(Task, bool)>,
    /// Knows a room before the room list does.
    client: Option<Client>,
    /// The lists are loaded behind it.
    door: Door,
    /// The announcer, and who names the rooms: they end with this.
    _tasks: rt::JoinSet<()>,
}

/// What the notification rules make of one message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Late {
    notifies: bool,
    mentions: bool,
}

impl OwnMembers {
    const AT_ONCE: usize = 2;
    /// How long one fetch of a room's members (of `AT_ONCE` at a time) may take in all.
    const FETCH_BUDGET: Duration = Duration::from_secs(120);
    /// Bounded concurrent local store checks so a large account neither blocks startup
    /// nor floods the store with hundreds of reads at once.
    const CHECKS_AT_ONCE: usize = 4;
    /// A safety net for odd servers, not a crawler: after this many rooms it stops.
    const MOST: usize = 500;
    /// Cooldown after a local membership check panics so a broken store entry never
    /// respawns in a tight 100% CPU loop.
    const PANIC_COOLDOWN: Duration = Duration::from_secs(5 * 60);
    /// After this many panics on the same room's check, stop retrying it for the session.
    const MAX_CHECK_PANICS: u8 = 3;
    /// How far [`Self::counted_events`] goes back, in pages of [`Self::PAGE`] messages: as
    /// far as the SDK does for what was read last.
    const MOST_PAGES: usize = 20;
    const PAGE: u16 = 30;

    /// To be made before the sync is started: what comes earlier is not heard of here.
    pub(super) fn new(
        client: Client,
        events: crate::matrix::MatrixEventTx,
        ignored: watch::Receiver<IgnoredSet>,
        left: LeftRooms,
        read_here: ReadHere,
        told: Told,
        door: Door,
    ) -> Self {
        let (announce, rooms) = mpsc::unbounded_channel();
        let (name, named) = mpsc::unbounded_channel();
        let mut tasks = rt::JoinSet::new();
        if let Some(own) = client.user_id().map(ToOwned::to_owned) {
            let updates = client.subscribe_to_all_room_updates();
            tasks.spawn(name_rooms_without_rules(own, updates, name));
        }
        let announcer = Announcer {
            client: client.clone(),
            events,
            ignored,
            left,
            read_here,
            told,
        };
        if let Some(changes) = super::cache::changes(&announcer.client) {
            tasks.spawn(announcer.run(rooms, changes));
        }
        Self {
            announce: Some(announce),
            named: Some(named),
            client: Some(client),
            door,
            _tasks: tasks,
            ..Self::default()
        }
    }

    /// One room's members, asked of the server within `budget`: it holds one of
    /// `AT_ONCE` slots, and a server that asks for minutes of patience (or, in the
    /// browser, one that never answers) holds it no longer. The list of a big room is a
    /// big answer, so not `requests::STEP`. Answers whether the room has unread messages.
    /// Cut short by the write fence, it asks again after that: nobody else does.
    async fn fetch(room: Room, door: Door, budget: Duration) -> Option<bool> {
        match door.load_members_whenever(&room, budget).await {
            Ok(()) => Some(room.num_unread_messages() > 0),
            Err(unsaid) => {
                tracing::debug!(
                    why = %unsaid.why(),
                    "could not fetch members for notifications"
                );
                None
            }
        }
    }

    /// Resolves when one of the running checks, fetches, or late-count tasks ends, or a room
    /// is to be seen to ([`Self::see_to_unruled`]), so the next rooms can start without
    /// waiting for the room list to change: `true` when a fetch went through in a room with
    /// unread messages or a background late-count task changed a room's cached counts. Never
    /// resolves while idle. [`Self::ensure`] is to follow.
    pub async fn finished(&mut self) -> bool {
        tokio::select! {
            room_id = next_named(&mut self.named), if self.named.is_some() => {
                match room_id {
                    Some(room_id) => self.is_unruled(room_id),
                    // Nobody names any more.
                    None => self.named = None,
                }
                false
            }
            Some(ended) = self.lists.join_next(), if !self.lists.is_empty() => {
                self.took_list(ended);
                false
            }
            ended = self.fetches.join_next(), if !self.fetches.is_empty() => {
                self.took_fetch(ended)
            }
            ended = self.checks.join_next(), if !self.checks.is_empty() => {
                self.took_check(ended);
                false
            }
            ended = self.late_tasks.join_next(), if !self.late_tasks.is_empty() => {
                self.took_late(ended)
            }
            else => std::future::pending().await,
        }
    }

    /// Takes note of a room that was named. (Of one too many the messages are still counted and
    /// announced if its members are fetched here.)
    fn is_unruled(&mut self, room_id: OwnedRoomId) {
        if self.unruled.len() < Self::MOST {
            self.unruled.insert(room_id);
        }
    }

    /// Takes note of a wait for a room's member list that ended. If the list came, we are in it.
    /// If not, it never will: the room is given up.
    fn took_list<E>(&mut self, ended: Result<(Task, bool), E>) {
        let Ok((task, came)) = ended else {
            return;
        };
        if !self.awaited.ended(&task) {
            return;
        }
        if came {
            self.fine.insert(task.room_id);
        } else {
            self.unruled.remove(&task.room_id);
        }
    }

    /// What is remembered of a room goes when we are no longer in it: joined again, it is a new
    /// one. With the room, or with an invitation to it, the SDK forgets that we were a member.
    fn forget_left(
        &mut self,
        rooms: &matrix_sdk_ui::eyeball_im::Vector<matrix_sdk_ui::room_list_service::RoomListItem>,
        left: &LeftRooms,
    ) {
        let is_in = |room: &Room| room.state() == matrix_sdk::RoomState::Joined && !left.gone(room);
        let joined: HashSet<&RoomId> = rooms
            .iter()
            .filter(|room| is_in(room))
            .map(|room| room.room_id())
            .collect();
        let stays = |id: &OwnedRoomId| joined.contains(&**id);
        // One that came just now can be named before it is in the list.
        let client = self.client.as_ref();
        let known = |id: &OwnedRoomId| client.and_then(|client| client.get_room(id));
        self.unruled
            .retain(|id| stays(id) || known(id).is_some_and(|room| is_in(&room)));
        self.fine.retain(stays);
        self.tried.retain(stays);
        self.missing.retain(stays);
        self.awaited.rooms.retain(|id, _| stays(id));
        self.checking.rooms.retain(|id, _| stays(id));
        self.fetching.rooms.retain(|id, _| stays(id));
        self.late_counting.rooms.retain(|id, _| stays(id));
        self.failed_checks.retain(|id, _| stays(id));
        self.panic_counts.retain(|id, _| stays(id));
        self.late.retain(|id, _| stays(id));
        self.late_cached.retain(|id, _| stays(id));
        self.late_stamp.retain(|id, _| stays(id));
    }

    /// Our membership in a room is known now: what came there before is counted and announced
    /// from now on.
    fn members_are_known(&mut self, room_id: OwnedRoomId) {
        self.fine.insert(room_id.clone());
        self.unruled.remove(&room_id);
        self.late.entry(room_id.clone()).or_default();
        self.late_stamp.remove(&room_id);
        if let Some(announce) = &self.announce {
            // (Each once as a rule: see `Self::unruled`, `Self::tried`.)
            let _ = announce.send(room_id);
        }
    }

    /// Sees to the rooms where a message came without rules, in those where our membership is
    /// known by now: from a check, or from the whole member list, whoever asked for it. The
    /// list of the others is waited for, also where our own fetch of it failed. Whether one of
    /// them has unread messages.
    fn see_to_unruled(
        &mut self,
        rooms: &matrix_sdk_ui::eyeball_im::Vector<matrix_sdk_ui::room_list_service::RoomListItem>,
    ) -> bool {
        if self.unruled.is_empty() {
            return false;
        }
        let mut unread = false;
        for room in rooms {
            let id = room.room_id();
            if !self.unruled.contains(id) {
                continue;
            }
            if room.is_space() {
                self.unruled.remove(id);
            } else if self.fine.contains(id) || room.are_members_synced() {
                unread |= room.num_unread_messages() > 0;
                self.members_are_known(id.to_owned());
            } else if self.awaited.rooms.len() < Self::MOST && !self.awaited.rooms.contains_key(id)
            {
                let task = self.awaited.start(id.to_owned());
                let room = Room::clone(room);
                self.lists.spawn(async move {
                    let came = crate::crash::catch_unwind_future(members_came(room)).await;
                    (task, came.unwrap_or(false))
                });
            }
        }
        unread
    }

    /// Takes note of a fetch that ended; `true` as for [`Self::finished`].
    fn took_fetch<E>(&mut self, ended: Option<Result<(Task, Option<bool>), E>>) -> bool {
        let Some(Ok((task, unread))) = ended else {
            return false;
        };
        let (true, Some(unread)) = (self.fetching.ended(&task), unread) else {
            return false;
        };
        self.members_are_known(task.room_id);
        unread
    }

    /// Applies one completed background late-count task; returns `true` when cached counts
    /// changed so `summarize()` should re-emit the room list.
    fn took_late<E>(&mut self, ended: Option<Result<(Task, Option<LateCountOutcome>), E>>) -> bool {
        let Some(Ok((task, outcome))) = ended else {
            return false;
        };
        let (true, Some(outcome)) = (self.late_counting.ended(&task), outcome) else {
            return false;
        };
        if outcome.done {
            self.late.remove(&task.room_id);
            self.late_stamp.remove(&task.room_id);
            let prev = self.late_cached.remove(&task.room_id);
            return prev.is_some_and(|prev| prev.late != (0, 0));
        }
        let Some(known) = self.late.get_mut(&task.room_id) else {
            return false;
        };
        *known = outcome.known;
        let prev = self
            .late_cached
            .insert(task.room_id, outcome.counts)
            .unwrap_or_default();
        prev != outcome.counts
    }

    /// Records a room whose local check panicked, keeping `failed_checks` bounded by
    /// [`Self::MOST`] and moving permanently panicking rooms to [`Self::tried`] after
    /// [`Self::MAX_CHECK_PANICS`].
    fn mark_check_panicked(&mut self, room_id: OwnedRoomId, now: Instant) {
        let count = self
            .panic_counts
            .entry(room_id.clone())
            .and_modify(|n| *n = n.saturating_add(1))
            .or_insert(1);
        if *count >= Self::MAX_CHECK_PANICS {
            self.failed_checks.remove(&room_id);
            self.panic_counts.remove(&room_id);
            self.tried.insert(room_id);
            return;
        }
        if self.failed_checks.len() < Self::MOST || self.failed_checks.contains_key(&room_id) {
            self.failed_checks.insert(room_id, now);
        } else {
            self.panic_counts.remove(&room_id);
            self.tried.insert(room_id);
        }
    }

    /// Spawns one local own-membership check wrapped in `catch_unwind_future` so a panic
    /// backs off the room cleanly without touching the worker panic slot.
    fn spawn_check<F>(&mut self, id: OwnedRoomId, check: F)
    where
        F: std::future::Future<Output = bool> + matrix_sdk::SendOutsideWasm + 'static,
    {
        let task = self.checking.start(id);
        self.checks.spawn(async move {
            let known = crate::crash::catch_unwind_future(check).await.ok();
            if known.is_none() {
                tracing::warn!("own-member check panicked; backing off room");
            }
            (task, known)
        });
    }

    /// Takes note of a local membership check that ended: known rooms move straight to
    /// [`Self::fine`] without counting against [`Self::MOST`] or asking for a recount;
    /// missing ones queue for a fetch in [`Self::ensure`]; panicked ones enter cooldown.
    fn took_check<E>(&mut self, ended: Option<Result<(Task, Option<bool>), E>>) {
        let Some(Ok((task, known))) = ended else {
            return;
        };
        if !self.checking.ended(&task) {
            return;
        }
        let room_id = task.room_id;
        match known {
            Some(true) => {
                self.fine.insert(room_id);
            }
            Some(false) if !self.tried.contains(&room_id) && !self.fine.contains(&room_id) => {
                self.missing.insert(room_id);
            }
            Some(false) => {}
            None => self.mark_check_panicked(room_id, Instant::now()),
        }
    }

    /// Returns the last precomputed `(notifications, mentions)` among `room`'s unread
    /// messages that arrived before our membership was known. Pure in-memory lookup so
    /// `summarize()` never awaits SQLite or event-cache reads on the hot session loop.
    pub fn cached_late_counts(&self, room: &Room) -> (u64, u64) {
        if room.num_unread_messages() == 0 {
            return (0, 0);
        }
        self.late_cached
            .get(room.room_id())
            .map(|counts| counts.to_add(counted(room)))
            .unwrap_or_default()
    }

    /// The messages of a room as far back as the SDK counted them as unread. Once it has
    /// fetched back to what was read last it keeps only the newest of them in memory; the
    /// rest is in its store and loaded from there.
    async fn counted_events(
        room: &Room,
        cache: &RoomEventCache,
        receipt: Option<&EventId>,
    ) -> Option<Vec<TimelineEvent>> {
        let all_there = |events: &[TimelineEvent]| {
            let unread = unread_without_rules(events, receipt, room.own_user_id());
            unread.to_the_last_read || unread.messages >= room.num_unread_messages()
        };
        let events = cache.events().await.ok()?;
        if all_there(&events) {
            return Some(events);
        }
        // Held until all is read: the SDK unloads a room that nobody looks at.
        let (mut events, _looking) = cache.subscribe().await.ok()?;
        let older = async {
            for _ in 0..Self::MOST_PAGES {
                if all_there(&events) {
                    break;
                }
                let Ok(page) = cache.pagination().run_backwards_once(Self::PAGE).await else {
                    break;
                };
                let Ok(now) = cache.events().await else {
                    break;
                };
                events = now;
                if page.reached_start {
                    break;
                }
            }
        };
        // What came in time is counted.
        let _ = rt::timeout(super::requests::STEP, older).await;
        Some(events)
    }

    /// Computes late counts for `room` off the session loop (`A4-8`).
    async fn compute_late_counts(
        room: Room,
        known: HashMap<OwnedEventId, Late>,
    ) -> LateCountOutcome {
        // (Before the messages are read: one that is counted here meanwhile has its rules.)
        let beside = counted(&room);
        if room.num_unread_messages() == 0 {
            return LateCountOutcome {
                counts: LateCounts::default(),
                known,
                done: false,
            };
        }
        let Some((cache, _handles)) = super::cache::room(&room).await else {
            return LateCountOutcome {
                counts: LateCounts::default(),
                known,
                done: false,
            };
        };
        let receipt = room
            .read_receipts()
            .latest_active
            .map(|receipt| receipt.event_id);
        let Some(events) = Self::counted_events(&room, &cache, receipt.as_deref()).await else {
            return LateCountOutcome {
                counts: LateCounts::default(),
                known,
                done: false,
            };
        };
        let unread = unread_without_rules(&events, receipt.as_deref(), room.own_user_id());
        if unread.without_rules.is_empty() {
            // Sync hands the cache its messages in order: once the newest came with
            // rules, nothing taken in without them is still on its way.
            return LateCountOutcome {
                counts: LateCounts::default(),
                known,
                done: unread.newest_has_rules,
            };
        }
        let (mut notifications, mut mentions) = (0, 0);
        // Only what is still unread is kept: a room can stay here for the whole session.
        let mut still = HashMap::new();
        let mut rules = None;
        for event in unread.without_rules {
            let Some(id) = event.event_id() else {
                continue;
            };
            let late = match known.get(id) {
                Some(late) => *late,
                None => {
                    if rules.is_none() {
                        rules = room.push_context().await.ok().flatten();
                    }
                    let Some(rules) = &rules else {
                        break;
                    };
                    let actions = rules.for_event(event.raw()).await;
                    Late {
                        notifies: actions.iter().any(Action::should_notify),
                        mentions: actions.iter().any(Action::is_highlight),
                    }
                }
            };
            still.insert(id.to_owned(), late);
            notifications += u64::from(late.notifies);
            mentions += u64::from(late.mentions);
        }
        LateCountOutcome {
            counts: LateCounts {
                late: (notifications, mentions),
                beside,
            },
            known: still,
            done: false,
        }
    }

    /// Spawns bounded background tasks to refresh late counts for rooms in [`Self::late`]
    /// whose unread count or read receipt changed.
    fn refresh_late(
        &mut self,
        rooms: &matrix_sdk_ui::eyeball_im::Vector<matrix_sdk_ui::room_list_service::RoomListItem>,
    ) {
        if self.late.is_empty() {
            return;
        }
        if self.late_tasks.is_empty() {
            self.late_counting.rooms.clear();
        }
        for room in rooms {
            let id = room.room_id();
            if !self.late.contains_key(id) {
                continue;
            }
            let unread = room.num_unread_messages();
            if unread == 0 {
                self.late_cached.remove(id);
                self.late_stamp.remove(id);
                continue;
            }
            let stamp: LateStamp = (
                unread,
                counted(room),
                room.read_receipts()
                    .latest_active
                    .map(|receipt| receipt.event_id),
            );
            if self.late_stamp.get(id) == Some(&stamp) || self.late_counting.rooms.contains_key(id)
            {
                continue;
            }
            if self.late_tasks.len() >= Self::CHECKS_AT_ONCE {
                break;
            }
            let known = self.late.get(id).cloned().unwrap_or_default();
            self.late_stamp.insert(id.to_owned(), stamp);
            let task = self.late_counting.start(id.to_owned());
            let room: Room = (**room).clone();
            self.late_tasks.spawn(async move {
                let work = Self::compute_late_counts(room, known);
                let outcome = crate::crash::catch_unwind_future(work).await.ok();
                if outcome.is_none() {
                    tracing::warn!("own-member late-count task panicked");
                }
                (task, outcome)
            });
        }
    }

    /// Starts bounded local checks and server fetches for rooms that need them, and
    /// takes note of those that ended meanwhile: `true` as for [`Self::finished`], for
    /// any fetch that went through in a room with unread messages. Never awaits store I/O
    /// on the session loop.
    pub fn ensure(
        &mut self,
        rooms: &matrix_sdk_ui::eyeball_im::Vector<matrix_sdk_ui::room_list_service::RoomListItem>,
        left: &LeftRooms,
    ) -> bool {
        let mut recount = false;
        while let Some(ended) = self.fetches.try_join_next() {
            recount |= self.took_fetch(Some(ended));
        }
        while let Some(ended) = self.checks.try_join_next() {
            self.took_check(Some(ended));
        }
        while let Some(ended) = self.late_tasks.try_join_next() {
            recount |= self.took_late(Some(ended));
        }
        while let Some(ended) = self.lists.try_join_next() {
            self.took_list(ended);
        }
        while let Some(room_id) = self.named.as_mut().and_then(|named| named.try_recv().ok()) {
            self.is_unruled(room_id);
        }
        self.forget_left(rooms, left);
        recount |= self.see_to_unruled(rooms);
        self.refresh_late(rooms);
        let now = Instant::now();
        self.failed_checks
            .retain(|_, at| now.saturating_duration_since(*at) < Self::PANIC_COOLDOWN);
        if self.checks.is_empty() && !self.checking.rooms.is_empty() {
            // Belt-and-suspenders: the check of any room left in `checking` after `checks`
            // emptied died without an answer (e.g. panic during drop); back it off
            // rather than immediately respawning it forever.
            let stale: Vec<OwnedRoomId> = self.checking.rooms.drain().map(|(id, _)| id).collect();
            for id in stale {
                self.mark_check_panicked(id, now);
            }
        }
        // Promote checked rooms missing our membership into fetches first, dropping any
        // room that left or vanished from the list so it cannot stall future checks.
        if !self.missing.is_empty() {
            let mut remaining = HashSet::new();
            for room in rooms {
                let id = room.room_id();
                if !self.missing.contains(id) {
                    continue;
                }
                if room.state() != matrix_sdk::RoomState::Joined
                    || left.gone(room)
                    || room.is_space()
                    || self.tried.contains(id)
                    || self.fine.contains(id)
                {
                    continue;
                }
                if self.fetches.len() < Self::AT_ONCE && self.tried.len() < Self::MOST {
                    self.tried.insert(id.to_owned());
                    let task = self.fetching.start(id.to_owned());
                    let (room, door) = (Room::clone(room), self.door.clone());
                    self.fetches.spawn(async move {
                        let work = Self::fetch(room, door, Self::FETCH_BUDGET);
                        let unread = crate::crash::catch_unwind_future(work).await;
                        if unread.is_err() {
                            tracing::warn!("own-member fetch panicked");
                        }
                        (task, unread.ok().flatten())
                    });
                } else {
                    remaining.insert(id.to_owned());
                }
            }
            self.missing = remaining;
        }
        if self.fetches.len() >= Self::AT_ONCE
            || self.missing.len() >= Self::AT_ONCE
            || self.tried.len() >= Self::MOST
        {
            return recount;
        }
        for room in rooms {
            if self.checks.len() >= Self::CHECKS_AT_ONCE {
                return recount;
            }
            // A room left here can look joined (see `super::left`): its members are
            // none of our business any more, and asking would only fail.
            if room.state() != matrix_sdk::RoomState::Joined
                || left.gone(room)
                || room.is_space()
                || self.tried.contains(room.room_id())
                || self.fine.contains(room.room_id())
                || self.checking.rooms.contains_key(room.room_id())
                || self.missing.contains(room.room_id())
                || self.failed_checks.contains_key(room.room_id())
            {
                continue;
            }
            // Only rooms whose check finds no own member count against `MOST` (when
            // promoted to a fetch above).
            let id = room.room_id().to_owned();
            let room = room.clone();
            self.spawn_check(id, async move {
                matches!(
                    room.get_member_no_sync(room.own_user_id()).await,
                    Ok(Some(_))
                )
            });
        }
        recount
    }
}

/// What [`unread_without_rules`] found in a room's event cache.
struct Unread<'a> {
    /// The unread messages the SDK took in without notification rules, or with none that
    /// matched (once reloaded from its store the first look like the second), newest first.
    without_rules: Vec<&'a TimelineEvent>,
    /// Whether the room's newest message (not in a thread) came with rules for certain:
    /// one of them matched.
    newest_has_rules: bool,
    /// How many of the messages looked at the SDK counts as unread, with rules or without.
    messages: u64,
    /// Whether the messages went back to what was read last, or to our own newest.
    to_the_last_read: bool,
}

/// The messages of a room's event cache (`events`, oldest first) that the SDK counts as
/// unread but as neither notifying nor mentioning; the same the SDK counts: those after
/// the newest of the read receipt and our own messages (which count as one), not in a
/// thread (each thread is counted apart), not redacted.
fn unread_without_rules<'a>(
    events: &'a [TimelineEvent],
    receipt: Option<&EventId>,
    own: &UserId,
) -> Unread<'a> {
    let mut unread = Unread {
        without_rules: Vec::new(),
        newest_has_rules: false,
        messages: 0,
        to_the_last_read: false,
    };
    let mut newest = true;
    for event in events.iter().rev() {
        let raw = event.raw();
        if in_thread(raw) {
            continue;
        }
        if std::mem::take(&mut newest) {
            unread.newest_has_rules = rules_matched(event);
        }
        if receipt.is_some() && event.event_id() == receipt {
            unread.to_the_last_read = true;
            break;
        }
        if raw
            .get_field::<OwnedUserId>("sender")
            .ok()
            .flatten()
            .as_deref()
            == Some(own)
        {
            unread.to_the_last_read = true;
            break;
        }
        if redacted(raw) {
            continue;
        }
        unread.messages += u64::from(is_message(raw));
        if !rules_matched(event) {
            unread.without_rules.push(event);
        }
    }
    unread
}

/// Whether the notification rules were applied to an event and one matched. Without that
/// it is unknown whether they were applied at all: an event without rules comes back from
/// the SDK's store with empty ones.
fn rules_matched(event: &TimelineEvent) -> bool {
    event
        .push_actions()
        .is_some_and(|actions| !actions.is_empty())
}

/// Whether an event is one that the SDK counts as a message (its `marks_as_unread`): text,
/// a sticker or a poll, or an encrypted one, and no edit.
fn is_message(raw: &Raw<AnySyncTimelineEvent>) -> bool {
    let kind = raw.get_field::<String>("type").ok().flatten();
    if !matches!(
        kind.as_deref(),
        Some(
            "m.room.message"
                | "m.room.encrypted"
                | "m.sticker"
                | "m.message"
                | "org.matrix.msc1767.message"
                | "m.poll.start"
                | "org.matrix.msc3381.poll.start"
                | "m.poll.end"
                | "org.matrix.msc3381.poll.end"
        )
    ) {
        return false;
    }
    let content = raw.get_field::<serde_json::Value>("content").ok().flatten();
    content
        .as_ref()
        .and_then(|content| content.get("m.relates_to")?.get("rel_type")?.as_str())
        != Some("m.replace")
}

/// Whether an event is in a thread, as the SDK tells (`m.thread` with its root).
fn in_thread(raw: &Raw<AnySyncTimelineEvent>) -> bool {
    let content = raw.get_field::<serde_json::Value>("content").ok().flatten();
    content
        .as_ref()
        .and_then(|content| content.get("m.relates_to"))
        .is_some_and(|relation| {
            relation.get("rel_type").and_then(serde_json::Value::as_str) == Some("m.thread")
                && relation
                    .get("event_id")
                    .is_some_and(serde_json::Value::is_string)
        })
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
