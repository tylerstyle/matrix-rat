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
mod tests {
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    use super::*;
    use crate::matrix::left::testing::Server;
    use crate::matrix::{MatrixCmd, spawn};
    use crate::paths::Paths;

    /// An event of the cache as the SDK keeps it: `rules` says whether notification
    /// rules were applied to it on arrival.
    fn cached(id: &str, sender: &str, content: serde_json::Value, rules: bool) -> TimelineEvent {
        cached_with(id, sender, content, serde_json::json!({}), rules)
    }

    fn cached_with(
        id: &str,
        sender: &str,
        content: serde_json::Value,
        unsigned: serde_json::Value,
        rules: bool,
    ) -> TimelineEvent {
        let json = serde_json::json!({
            "type": "m.room.message",
            "event_id": id,
            "sender": sender,
            "origin_server_ts": 1_000,
            "content": content,
            "unsigned": unsigned,
        });
        let mut event = TimelineEvent::from_plaintext(
            matrix_sdk::ruma::serde::Raw::from_json_string(json.to_string()).unwrap(),
        );
        if rules {
            event.set_push_actions(vec![Action::Notify]);
        }
        event
    }

    fn ids(unread: Unread<'_>) -> Vec<String> {
        unread
            .without_rules
            .into_iter()
            .map(|event| event.event_id().unwrap().to_string())
            .collect()
    }

    /// A panic while the watch's lock was held used to poison it for good: the next
    /// notification panicked, and dropping the watch while that panic unwound aborted
    /// the whole program.
    #[test]
    fn a_watch_whose_lock_was_poisoned_still_arms_and_lets_go_of_the_channel() {
        let (events, _answers) = crate::matrix::matrix_event_channel();
        let state = std::sync::Arc::new(std::sync::Mutex::new(WatchState {
            events: Some(events),
            ..WatchState::default()
        }));
        let watch = Watch(state.clone());
        crate::locks::poison(&state);
        watch.arm();
        assert!(lock_or_recover(&state).armed.is_some());
        drop(watch);
        assert!(lock_or_recover(&state).events.is_none());
    }

    /// Of what the SDK counts as unread (after the receipt, or after our newest
    /// message), the messages without notification rules are picked, newest first;
    /// those with rules, in threads, or redacted are not, as the SDK counts them.
    #[test]
    fn unread_without_rules_picks_what_the_sdk_counted_without_rules() {
        let me = matrix_sdk::ruma::user_id!("@alice:localhost");
        let bob = "@bob:localhost";
        let text = |body: &str| serde_json::json!({ "msgtype": "m.text", "body": body });
        let in_thread = serde_json::json!({
            "msgtype": "m.text",
            "body": "in a thread",
            "m.relates_to": { "rel_type": "m.thread", "event_id": "$2" }
        });
        let events = [
            cached("$1", me.as_str(), text("mine"), true),
            cached("$2", bob, text("no rules"), false),
            cached("$3", bob, text("rules"), true),
            cached("$4", bob, text("no rules either"), false),
            cached("$5", bob, in_thread.clone(), false),
            cached_with(
                "$6",
                bob,
                serde_json::json!({}),
                serde_json::json!({ "redacted_because": { "type": "m.room.redaction" } }),
                false,
            ),
        ];
        // No receipt: our own message counts as one.
        assert_eq!(ids(unread_without_rules(&events, None, me)), ["$4", "$2"]);
        // The newest message outside the thread is the redacted one, without rules.
        assert!(!unread_without_rules(&events, None, me).newest_has_rules);
        // A receipt further on.
        let three = matrix_sdk::ruma::event_id!("$3");
        assert_eq!(ids(unread_without_rules(&events, Some(three), me)), ["$4"]);
        // A receipt on a message in a thread says nothing about the room (the SDK
        // leaves those out).
        let five = matrix_sdk::ruma::event_id!("$5");
        assert_eq!(
            ids(unread_without_rules(&events, Some(five), me)),
            ["$4", "$2"]
        );
        // Nor does our own message in a thread.
        let events = [
            cached("$7", bob, text("no rules"), false),
            cached("$8", me.as_str(), in_thread, true),
        ];
        assert_eq!(ids(unread_without_rules(&events, None, me)), ["$7"]);
        assert!(unread_without_rules(&[], None, me).without_rules.is_empty());
        assert!(!unread_without_rules(&[], None, me).newest_has_rules);
        // As the SDK tells them: a null `redacted_because` is no redaction, and an
        // `m.thread` relation without its root is no thread.
        let events = [
            cached("$9", bob, text("rules"), true),
            cached_with(
                "$10",
                bob,
                text("not redacted"),
                serde_json::json!({ "redacted_because": null }),
                false,
            ),
            cached(
                "$11",
                bob,
                serde_json::json!({
                    "msgtype": "m.text",
                    "body": "no root",
                    "m.relates_to": { "rel_type": "m.thread" }
                }),
                false,
            ),
        ];
        assert_eq!(ids(unread_without_rules(&events, None, me)), ["$11", "$10"]);
        // Everything after the receipt came with rules, the newest too: nothing is
        // left, and nothing can come (the room's counts need no more looking at).
        let nine = matrix_sdk::ruma::event_id!("$9");
        let events = [
            cached("$9", bob, text("read"), false),
            cached("$12", bob, text("rules"), true),
        ];
        let unread = unread_without_rules(&events, Some(nine), me);
        assert!(unread.without_rules.is_empty() && unread.newest_has_rules);
    }

    /// The SDK reloads a room's messages from its store as soon as nobody looks at the
    /// room, as after fetching back to what was read last. Those without notification
    /// rules come back with empty ones and are picked all the same; and while the newest
    /// is such a one, the room is not done with.
    #[test]
    fn messages_without_rules_are_still_picked_once_reloaded_from_the_store() {
        let me = matrix_sdk::ruma::user_id!("@alice:localhost");
        let bob = "@bob:localhost";
        let text = |body: &str| serde_json::json!({ "msgtype": "m.text", "body": body });
        let events = [
            cached("$1", bob, text("read"), true),
            cached("$2", bob, text("no rules"), false),
            cached("$3", bob, text("rules"), true),
            cached("$4", bob, text("no rules either"), false),
        ]
        .map(|event| {
            // As the store keeps it.
            let kept = serde_json::to_string(&event).unwrap();
            serde_json::from_str::<TimelineEvent>(&kept).unwrap()
        });
        assert!(
            events[1].push_actions().is_some_and(<[Action]>::is_empty),
            "the store tells the two apart now: `rules_matched` can as well"
        );
        let one = matrix_sdk::ruma::event_id!("$1");
        let unread = unread_without_rules(&events, Some(one), me);
        assert!(!unread.newest_has_rules);
        assert_eq!(ids(unread), ["$4", "$2"]);
        // Read, and still the newest: what follows it may come without rules as well.
        let four = matrix_sdk::ruma::event_id!("$4");
        let unread = unread_without_rules(&events, Some(four), me);
        assert!(unread.without_rules.is_empty() && !unread.newest_has_rules);
    }

    /// A server that does not send our membership, and a member list that comes only after
    /// the SDK has fetched back to what was read last and unloaded that part again: the
    /// mention in it is counted all the same, and every message.
    #[tokio::test]
    async fn a_mention_the_sdk_has_unloaded_is_counted_once_the_members_are_known() {
        use crate::matrix::spaces::fake;
        use serde_json::json;

        const ROOM: &str = "!r:localhost";
        let said = |id: &str, body: &str, mentions: serde_json::Value| {
            json!({
                "type": "m.room.message",
                "event_id": id,
                "sender": "@bob:localhost",
                "origin_server_ts": 1_000,
                "content": { "msgtype": "m.text", "body": body, "m.mentions": mentions },
            })
        };
        let member = |who: &str| fake::state("m.room.member", who, json!({ "membership": "join" }));
        let rooms = json!({ "join": { ROOM: {
            "state": { "events": [member("@bob:localhost")] },
            "timeline": {
                "limited": true,
                "prev_batch": "before",
                "events": [
                    said("$later1", "one", json!({})),
                    said("$later2", "two", json!({})),
                    said("$later3", "three", json!({})),
                ],
            },
            "ephemeral": { "events": [{
                "type": "m.receipt",
                "content": { "$read": { "m.read": { fake::ME: { "ts": 1 } } } },
            }] },
        } } });
        let older = json!({ "start": "before", "chunk": [
            said("$mention", "look here", json!({ "user_ids": [fake::ME] })),
            said("$read", "read", json!({})),
        ] })
        .to_string();
        // Asked for, the server says of each which room it is in.
        let listed = |who: &str| {
            let mut event = member(who);
            event["room_id"] = json!(ROOM);
            event
        };
        let members = json!({ "chunk": [listed("@bob:localhost"), listed(fake::ME)] }).to_string();
        let server = fake::Server::answering(
            rooms,
            Box::new(move |request| {
                if request.path.ends_with("/messages") {
                    Some(fake::Reply::Json(older.clone()))
                } else if request.path.ends_with("/members") {
                    Some(fake::Reply::Json(members.clone()))
                } else {
                    None
                }
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let room = client.rooms().pop().expect("the room");
        let unread = async |wanted: u64| {
            let there = async {
                while room.num_unread_messages() != wanted {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            if tokio::time::timeout(Duration::from_secs(10), there)
                .await
                .is_err()
            {
                panic!("{} unread, wanted {wanted}", room.num_unread_messages());
            }
        };
        unread(3).await;
        // As the SDK's own queue fetches back, for a receipt it does not know the message of.
        let (cache, _drops) = crate::matrix::cache::room(&room).await.unwrap();
        let (_, looking) = cache.subscribe().await.unwrap();
        cache.pagination().run_backwards_once(30).await.unwrap();
        unread(4).await;
        assert_eq!(cache.events().await.unwrap().len(), 5);
        drop(looking);
        let unloaded = async {
            while cache.events().await.unwrap().len() != 3 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), unloaded)
            .await
            .expect("the SDK keeps the older messages loaded now: is any of this needed?");
        assert_eq!(
            room.num_unread_mentions(),
            0,
            "the SDK counts it by itself now"
        );

        let fetched =
            OwnMembers::fetch(room.clone(), Door::default(), Duration::from_secs(10)).await;
        assert_eq!(fetched, Some(true));
        let own = room.get_member_no_sync(room.own_user_id()).await.unwrap();
        assert!(own.is_some(), "our membership is known now");
        let late = OwnMembers::compute_late_counts(room.clone(), HashMap::new()).await;
        assert_eq!(late.counts.late, (4, 1), "(messages, mentions)");
        assert_eq!(late.known.len(), 4, "only what is unread is kept");
        // Asked again, nothing is worked out anew.
        let again = OwnMembers::compute_late_counts(room.clone(), late.known).await;
        assert_eq!(again.counts.late, (4, 1));
    }

    /// Fetches that end together are all taken in, whichever `finished` reports: one
    /// in a room with unread messages asks for the counts again (from `finished` or
    /// from the next `ensure`), and each room fetched has its counts looked at; a fetch
    /// that failed adds nothing.
    #[tokio::test]
    async fn fetches_that_end_together_are_all_taken_in() {
        use matrix_sdk_ui::room_list_service::RoomListItem;

        let quiet = matrix_sdk::ruma::room_id!("!quiet:localhost").to_owned();
        let unread = matrix_sdk::ruma::room_id!("!unread:localhost").to_owned();
        let failed = matrix_sdk::ruma::room_id!("!failed:localhost").to_owned();
        let mut own = OwnMembers::default();
        for (room, answer) in [
            (&quiet, Some(false)),
            (&unread, Some(true)),
            (&failed, None),
        ] {
            let task = own.fetching.start(room.clone());
            own.fetches.spawn(async move { (task, answer) });
        }
        for _ in 0..3 {
            tokio::task::yield_now().await;
        }
        let first = own.finished().await;
        let client = Server {
            joined: vec!["!quiet:localhost", "!unread:localhost"],
            ..Server::default()
        }
        .client()
        .await;
        let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
        let rest = own.ensure(&rooms, &LeftRooms::default());
        assert!(first || rest);
        assert!(own.fetches.is_empty() && own.fetching.rooms.is_empty());
        assert_eq!(own.late.len(), 2);
        assert!(own.late.contains_key(&quiet) && own.late.contains_key(&unread));
    }

    #[tokio::test]
    async fn a_message_in_a_room_left_here_is_not_announced() {
        use matrix_sdk::ruma::push::Action;
        use matrix_sdk::ruma::room_id;
        use matrix_sdk::ruma::serde::Raw;

        let room_id = room_id!("!gone:localhost");
        let client = Server {
            joined: vec![room_id.as_str()],
            ..Server::default()
        }
        .client()
        .await;
        let room = client.get_room(room_id).unwrap();
        let sent = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let message = serde_json::json!({
            "type": "m.room.message",
            "event_id": "$fresh:localhost",
            "sender": crate::matrix::left::testing::BOB,
            "origin_server_ts": sent,
            "content": { "msgtype": "m.text", "body": "still there?" }
        });
        let notification = || Notification {
            actions: vec![Action::Notify],
            event: RawAnySyncOrStrippedTimelineEvent::Sync(
                Raw::from_json_string(message.to_string()).unwrap(),
            ),
        };
        let (_, ignored) = watch::channel(IgnoredSet::default());
        let left = LeftRooms::default();
        let outcome = notice(notification(), &room, &client, &ignored, &left).await;
        assert!(matches!(outcome, NoticeOutcome::Show(notice) if notice.body == "still there?"));
        left.mark(room_id);
        let outcome = notice(notification(), &room, &client, &ignored, &left).await;
        assert!(matches!(outcome, NoticeOutcome::Ignore));
    }

    #[test]
    fn at_or_before_receipt_in_stream_orders_by_stream_not_clock() {
        use matrix_sdk::ruma::event_id;

        let bob = crate::matrix::left::testing::BOB;
        let text = |body: &str| serde_json::json!({ "msgtype": "m.text", "body": body });
        let events = [
            cached("$e1:localhost", bob, text("one"), true),
            cached("$e2:localhost", bob, text("two"), true),
            cached("$e3:localhost", bob, text("three"), true),
            cached("$e4:localhost", bob, text("four"), true),
        ];
        let e1 = event_id!("$e1:localhost");
        let e2 = event_id!("$e2:localhost");
        let e3 = event_id!("$e3:localhost");
        let e4 = event_id!("$e4:localhost");
        let missing = event_id!("$missing:localhost");

        // At or before `$e2` in stream order: `$e1` and `$e2` are read, `$e3` and `$e4` are not.
        assert!(at_or_before_receipt_in_stream(
            &events,
            e1,
            &[e2.to_owned()]
        ));
        assert!(at_or_before_receipt_in_stream(
            &events,
            e2,
            &[e2.to_owned()]
        ));
        assert!(!at_or_before_receipt_in_stream(
            &events,
            e3,
            &[e2.to_owned()]
        ));
        assert!(!at_or_before_receipt_in_stream(
            &events,
            e4,
            &[e2.to_owned()]
        ));
        // Multiple receipts: the newest in stream order governs (`$e3` covers `$e2`).
        assert!(at_or_before_receipt_in_stream(
            &events,
            e2,
            &[e1.to_owned(), e3.to_owned()]
        ));
        assert!(!at_or_before_receipt_in_stream(
            &events,
            e4,
            &[e1.to_owned(), e3.to_owned()]
        ));
        // Unknown receipt or unknown event in cache: never suppresses.
        assert!(!at_or_before_receipt_in_stream(
            &events,
            e1,
            &[missing.to_owned()]
        ));
        assert!(!at_or_before_receipt_in_stream(
            &events,
            missing,
            &[e4.to_owned()]
        ));
    }

    fn timeline_message_json(
        event_id: &str,
        sent_ms: u64,
        body: &str,
        thread_root: Option<&str>,
    ) -> serde_json::Value {
        let mut content = serde_json::json!({ "msgtype": "m.text", "body": body });
        if let Some(root) = thread_root {
            content["m.relates_to"] = serde_json::json!({
                "rel_type": "m.thread",
                "event_id": root,
            });
        }
        serde_json::json!({
            "type": "m.room.message",
            "event_id": event_id,
            "sender": crate::matrix::left::testing::BOB,
            "origin_server_ts": sent_ms,
            "content": content,
        })
    }

    fn notification_for(message: &serde_json::Value) -> Notification {
        Notification {
            actions: vec![Action::Notify],
            event: RawAnySyncOrStrippedTimelineEvent::Sync(
                Raw::from_json_string(message.to_string()).unwrap(),
            ),
        }
    }

    async fn fake_room_with_stream(
        room_id: &str,
        timeline_events: Vec<serde_json::Value>,
        receipt_content: Option<serde_json::Value>,
    ) -> (super::super::spaces::fake::Server, Client, Room) {
        use super::super::spaces::fake;

        let bob_member = fake::state(
            "m.room.member",
            crate::matrix::left::testing::BOB,
            serde_json::json!({ "membership": "join", "displayname": "Bob" }),
        );
        let mut joined = fake::joined(false, vec![bob_member]);
        joined["timeline"]["events"] = serde_json::Value::Array(timeline_events);
        if let Some(content) = receipt_content {
            joined["ephemeral"] = serde_json::json!({
                "events": [{ "type": "m.receipt", "content": content }]
            });
        }
        let server = fake::Server::start(serde_json::json!({
            "join": { room_id: joined }
        }))
        .await;
        let client = fake::client(&server).await;
        let room = client
            .get_room(<&matrix_sdk::ruma::RoomId>::try_from(room_id).unwrap())
            .unwrap();
        (server, client, room)
    }

    #[tokio::test]
    async fn notice_ignores_read_events_but_announces_late_arriving_messages() {
        use super::super::spaces::fake::ME;

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        // Simulate a room read at `read_ts`, followed in the stream by a late-arriving
        // bridged/federated message whose `origin_server_ts` is 20 s *earlier* than `read_ts`.
        let read_ts = now_ms.saturating_sub(10_000);
        let older_ts = read_ts.saturating_sub(5_000);
        let bridged_ts = read_ts.saturating_sub(20_000);
        let newer_ts = now_ms.saturating_sub(2_000);
        let (_, ignored) = watch::channel(IgnoredSet::default());
        let left = LeftRooms::default();

        // 1. No receipt stored: behaves as today (fresh message is announced).
        let no_receipt_ev = timeline_message_json("$m1:localhost", read_ts, "no receipt", None);
        let (server, client, room) =
            fake_room_with_stream("!none:localhost", vec![no_receipt_ev.clone()], None).await;
        let reqs_before = server.requests().len();
        let outcome = notice(
            notification_for(&no_receipt_ev),
            &room,
            &client,
            &ignored,
            &left,
        )
        .await;
        assert!(matches!(outcome, NoticeOutcome::Show(n) if n.body == "no receipt"));
        assert_eq!(
            server.requests().len(),
            reqs_before,
            "store/cache reads only"
        );

        // 2. Exact match on our own receipt suppresses even with an empty timeline cache
        // and no `ts`, while someone else's receipt never suppresses our notice.
        let exact_ev = timeline_message_json("$exact:localhost", newer_ts, "exact match", None);
        let bobs_ev = timeline_message_json("$bobs_only:localhost", newer_ts, "bob read it", None);
        let (server, client, room) = fake_room_with_stream(
            "!exact:localhost",
            vec![],
            Some(serde_json::json!({
                "$exact:localhost": {
                    "m.read": { ME: {} }
                },
                "$bobs_only:localhost": {
                    "m.read": { crate::matrix::left::testing::BOB: { "ts": now_ms } }
                }
            })),
        )
        .await;
        let reqs_before = server.requests().len();
        assert!(matches!(
            notice(notification_for(&exact_ev), &room, &client, &ignored, &left).await,
            NoticeOutcome::Ignore
        ));
        assert!(matches!(
            notice(notification_for(&bobs_ev), &room, &client, &ignored, &left).await,
            NoticeOutcome::Show(n) if n.body == "bob read it"
        ));
        assert_eq!(
            server.requests().len(),
            reqs_before,
            "store/cache reads only"
        );

        // 3. Public `main` receipt in stream order:
        //    [$older, $seen (receipt ts = read_ts), $late_bridged (ts < read_ts!), $newer]
        //    Replayed read events before/at `$seen` are ignored; the late-arriving
        //    bridged message after `$seen` in the stream is still announced despite its
        //    earlier `origin_server_ts`.
        let older_ev = timeline_message_json("$older:localhost", older_ts, "replayed old", None);
        let seen_ev = timeline_message_json("$seen:localhost", read_ts, "replayed read", None);
        let late_ev = timeline_message_json(
            "$late_bridged:localhost",
            bridged_ts,
            "late bridged signal msg",
            None,
        );
        let newer_ev = timeline_message_json("$newer:localhost", newer_ts, "fresh", None);
        let (server, client, room) = fake_room_with_stream(
            "!main-public:localhost",
            vec![
                older_ev.clone(),
                seen_ev.clone(),
                late_ev.clone(),
                newer_ev.clone(),
            ],
            Some(serde_json::json!({
                "$seen:localhost": {
                    "m.read": { ME: { "ts": read_ts, "thread_id": "main" } }
                }
            })),
        )
        .await;
        let reqs_before = server.requests().len();
        assert!(matches!(
            notice(notification_for(&older_ev), &room, &client, &ignored, &left).await,
            NoticeOutcome::Ignore
        ));
        assert!(matches!(
            notice(notification_for(&seen_ev), &room, &client, &ignored, &left).await,
            NoticeOutcome::Ignore
        ));
        assert!(matches!(
            notice(notification_for(&late_ev), &room, &client, &ignored, &left).await,
            NoticeOutcome::Show(n) if n.body == "late bridged signal msg"
        ));
        assert!(matches!(
            notice(notification_for(&newer_ev), &room, &client, &ignored, &left).await,
            NoticeOutcome::Show(n) if n.body == "fresh"
        ));
        assert_eq!(
            server.requests().len(),
            reqs_before,
            "store/cache reads only"
        );

        // 4. Private (`m.read.private`) receipt follows the same stream-order rule.
        let (server, client, room) = fake_room_with_stream(
            "!main-private:localhost",
            vec![older_ev.clone(), seen_ev.clone(), late_ev.clone()],
            Some(serde_json::json!({
                "$seen:localhost": {
                    "m.read.private": { ME: { "ts": read_ts, "thread_id": "main" } }
                }
            })),
        )
        .await;
        let reqs_before = server.requests().len();
        assert!(matches!(
            notice(notification_for(&older_ev), &room, &client, &ignored, &left).await,
            NoticeOutcome::Ignore
        ));
        assert!(matches!(
            notice(notification_for(&seen_ev), &room, &client, &ignored, &left).await,
            NoticeOutcome::Ignore
        ));
        assert!(matches!(
            notice(notification_for(&late_ev), &room, &client, &ignored, &left).await,
            NoticeOutcome::Show(n) if n.body == "late bridged signal msg"
        ));
        assert_eq!(
            server.requests().len(),
            reqs_before,
            "store/cache reads only"
        );
    }

    /// With a join the last messages from before it come too, fresh ones among them: no news.
    /// What is written after it is, and so is what came before we changed our name.
    #[tokio::test]
    async fn what_was_written_before_we_joined_is_not_announced() {
        use super::super::spaces::fake::ME;

        let message = |id: &str| timeline_message_json(id, now_ms(), id, None);
        let joins = |before: Option<&str>| {
            let join = serde_json::json!({ "membership": "join" });
            let mut event = super::super::spaces::fake::state("m.room.member", ME, join);
            event["sender"] = serde_json::json!(ME);
            event["origin_server_ts"] = serde_json::json!(now_ms());
            if let Some(before) = before {
                let before = serde_json::json!({ "membership": before });
                event["unsigned"] = serde_json::json!({ "prev_content": before });
            }
            event
        };
        let (_, ignored) = watch::channel(IgnoredSet::default());
        let left = LeftRooms::default();
        for (name, before, first_told) in [
            ("open to all", None, 2),
            ("invited", Some("invite"), 2),
            ("again", Some("leave"), 2),
            ("a new name", Some("join"), 0),
        ] {
            let messages = ["$1", "$2", "$3"].map(message);
            let [first, second, third] = messages.clone();
            let stream = vec![first, second, joins(before), third];
            let (server, client, room) =
                fake_room_with_stream("!lively:localhost", stream, None).await;
            let requests = server.requests().len();
            let mut told = Vec::new();
            for message in &messages {
                let notification = notification_for(message);
                let outcome = notice(notification, &room, &client, &ignored, &left).await;
                if let NoticeOutcome::Show(notice) = outcome {
                    told.push(notice.body);
                }
            }
            assert_eq!(told, ["$1", "$2", "$3"][first_told..], "{name}");
            let asked = server.requests().len() - requests;
            assert_eq!(asked, 0, "store/cache reads only");
        }
    }

    #[tokio::test]
    async fn notice_respects_thread_receipts_without_letting_main_hide_threads() {
        use super::super::spaces::fake::ME;

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let read_ts = now_ms.saturating_sub(10_000);
        let earlier = read_ts.saturating_sub(5_000);
        let bridged_ts = read_ts.saturating_sub(20_000);
        let (_, ignored) = watch::channel(IgnoredSet::default());
        let left = LeftRooms::default();

        // 1. A `main` receipt suppresses an earlier main-timeline event in the stream,
        //    but does NOT suppress an unread thread reply even if that reply sits earlier
        //    in the room's stream.
        let main_old = timeline_message_json("$main_old:localhost", earlier, "old main", None);
        let reply_unread = timeline_message_json(
            "$reply:localhost",
            earlier,
            "unread thread",
            Some("$root:localhost"),
        );
        let main_seen = timeline_message_json("$main_seen:localhost", read_ts, "read main", None);
        let (server, client, room) = fake_room_with_stream(
            "!main-vs-thread:localhost",
            vec![main_old.clone(), reply_unread.clone(), main_seen],
            Some(serde_json::json!({
                "$main_seen:localhost": {
                    "m.read": { ME: { "ts": read_ts, "thread_id": "main" } }
                }
            })),
        )
        .await;
        let reqs_before = server.requests().len();
        assert!(matches!(
            notice(notification_for(&main_old), &room, &client, &ignored, &left).await,
            NoticeOutcome::Ignore
        ));
        assert!(matches!(
            notice(notification_for(&reply_unread), &room, &client, &ignored, &left).await,
            NoticeOutcome::Show(n)
                if n.body == "unread thread" && n.thread.as_deref() == Some("$root:localhost")
        ));
        assert_eq!(
            server.requests().len(),
            reqs_before,
            "store/cache reads only"
        );

        // 2. Public & private thread receipts suppress earlier/exact replies in their
        //    thread, announce late-arriving replies after the receipt (even with earlier
        //    `origin_server_ts`), and never hide another thread or the main timeline.
        let main_msg =
            timeline_message_json("$main_msg:localhost", earlier, "main still unread", None);
        let t1_old = timeline_message_json(
            "$t1_old:localhost",
            earlier,
            "old t1",
            Some("$root1:localhost"),
        );
        let t3_old = timeline_message_json(
            "$t3_old:localhost",
            earlier,
            "other thread",
            Some("$root3:localhost"),
        );
        let t1_seen = timeline_message_json(
            "$t1_seen:localhost",
            read_ts,
            "seen t1",
            Some("$root1:localhost"),
        );
        let t2_seen = timeline_message_json(
            "$t2_seen:localhost",
            read_ts,
            "exact t2",
            Some("$root2:localhost"),
        );
        let t1_late = timeline_message_json(
            "$t1_late:localhost",
            bridged_ts,
            "late t1",
            Some("$root1:localhost"),
        );
        let (server, client, room) = fake_room_with_stream(
            "!threaded:localhost",
            vec![
                main_msg.clone(),
                t1_old.clone(),
                t3_old.clone(),
                t1_seen,
                t2_seen.clone(),
                t1_late.clone(),
            ],
            Some(serde_json::json!({
                "$t1_seen:localhost": {
                    "m.read": { ME: { "ts": read_ts, "thread_id": "$root1:localhost" } }
                },
                "$t2_seen:localhost": {
                    "m.read.private": { ME: { "ts": read_ts, "thread_id": "$root2:localhost" } }
                }
            })),
        )
        .await;
        let reqs_before = server.requests().len();
        assert!(matches!(
            notice(notification_for(&t1_old), &room, &client, &ignored, &left).await,
            NoticeOutcome::Ignore
        ));
        assert!(matches!(
            notice(notification_for(&t2_seen), &room, &client, &ignored, &left).await,
            NoticeOutcome::Ignore
        ));
        assert!(matches!(
            notice(notification_for(&t1_late), &room, &client, &ignored, &left).await,
            NoticeOutcome::Show(n) if n.body == "late t1"
        ));
        assert!(matches!(
            notice(notification_for(&t3_old), &room, &client, &ignored, &left).await,
            NoticeOutcome::Show(n) if n.body == "other thread"
        ));
        assert!(matches!(
            notice(notification_for(&main_msg), &room, &client, &ignored, &left).await,
            NoticeOutcome::Show(n) if n.body == "main still unread"
        ));
        assert_eq!(
            server.requests().len(),
            reqs_before,
            "store/cache reads only"
        );

        // 3. An unthreaded receipt covers earlier main and thread events in the stream,
        //    while still announcing a late-arriving event after it with an earlier clock.
        let main_before = timeline_message_json("$main_b:localhost", earlier, "main", None);
        let reply_before = timeline_message_json(
            "$reply_b:localhost",
            earlier,
            "thread",
            Some("$root:localhost"),
        );
        let wide_seen = timeline_message_json("$wide:localhost", read_ts, "wide", None);
        let reply_late = timeline_message_json(
            "$reply_late:localhost",
            bridged_ts,
            "late thread",
            Some("$root:localhost"),
        );
        let (server, client, room) = fake_room_with_stream(
            "!room-wide:localhost",
            vec![
                main_before.clone(),
                reply_before.clone(),
                wide_seen,
                reply_late.clone(),
            ],
            Some(serde_json::json!({
                "$wide:localhost": {
                    "m.read.private": { ME: { "ts": read_ts } }
                }
            })),
        )
        .await;
        let reqs_before = server.requests().len();
        assert!(matches!(
            notice(
                notification_for(&main_before),
                &room,
                &client,
                &ignored,
                &left
            )
            .await,
            NoticeOutcome::Ignore
        ));
        assert!(matches!(
            notice(
                notification_for(&reply_before),
                &room,
                &client,
                &ignored,
                &left
            )
            .await,
            NoticeOutcome::Ignore
        ));
        assert!(matches!(
            notice(notification_for(&reply_late), &room, &client, &ignored, &left).await,
            NoticeOutcome::Show(n) if n.body == "late thread"
        ));
        assert_eq!(
            server.requests().len(),
            reqs_before,
            "store/cache reads only"
        );
    }

    /// A client in the room `!late:localhost`, whose server leaves our own membership out
    /// until it is asked for the members. Each sync brings the next of `answers`, the room as
    /// the sync has it; `muted` if the account's rules keep the room quiet.
    async fn late_room(
        answers: Vec<serde_json::Value>,
        muted: bool,
    ) -> (super::super::spaces::fake::Server, Client, Room) {
        use super::super::spaces::fake;
        use serde_json::json;

        const ROOM: &str = "!late:localhost";
        let member = |who: &str| {
            let mut event = fake::state("m.room.member", who, json!({ "membership": "join" }));
            event["room_id"] = json!(ROOM);
            event
        };
        let bob = crate::matrix::left::testing::BOB;
        let members = json!({ "chunk": [member(bob), member(fake::ME)] }).to_string();
        let quiet = json!({ "global": { "override": [{
            "rule_id": ROOM,
            "default": false,
            "enabled": true,
            "conditions": [{ "kind": "event_match", "key": "room_id", "pattern": ROOM }],
            "actions": [],
        }] } });
        let syncs = std::sync::atomic::AtomicUsize::new(0);
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                if request.path.ends_with("/members") {
                    return Some(fake::Reply::Json(members.clone()));
                }
                if !request.path.ends_with("/sync") {
                    return None;
                }
                let at = syncs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut answer = json!({ "next_batch": format!("s{}", at + 1) });
                if let Some(room) = answers.get(at) {
                    answer["rooms"] = json!({ "join": { ROOM: room } });
                }
                if muted && at == 0 {
                    answer["account_data"] =
                        json!({ "events": [{ "type": "m.push_rules", "content": quiet }] });
                }
                Some(fake::Reply::Json(answer.to_string()))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let room = client.rooms().pop().expect("the room");
        let own = room.get_member_no_sync(room.own_user_id()).await.unwrap();
        assert!(own.is_none(), "our membership is not known yet");
        (server, client, room)
    }

    /// Someone who announces for `client`, where `@eve:localhost` is ignored, and what is
    /// said.
    fn announcer(client: &Client) -> (Announcer, crate::matrix::MatrixEventRx) {
        let (events, said) = crate::matrix::matrix_event_channel();
        let eve = matrix_sdk::ruma::user_id!("@eve:localhost").to_owned();
        let (_, ignored) = watch::channel(IgnoredSet::new([eve].into()));
        let announcer = Announcer {
            client: client.clone(),
            events,
            ignored,
            left: LeftRooms::default(),
            read_here: ReadHere::default(),
            told: Told::default(),
        };
        (announcer, said)
    }

    /// What was said so far: the text, or that it was kept quiet.
    fn told(said: &mut crate::matrix::MatrixEventRx) -> Vec<String> {
        std::iter::from_fn(|| said.try_recv().ok())
            .map(|event| match event {
                MatrixEvent::LateNotice(notice) => {
                    let thread = notice.thread.map(|root| format!(", in {root}"));
                    let loud = if notice.highlight { ", loud" } else { "" };
                    format!("{}{loud}{}", notice.body, thread.unwrap_or_default())
                }
                MatrixEvent::SuppressedNotice { .. } => "suppressed".to_owned(),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    fn now_ms() -> u64 {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        u64::try_from(now.as_millis()).unwrap()
    }

    /// What came without rules is announced as any other message is: not what is old, was
    /// read (on another device, or as we wrote after it), is redacted, or an edit; not what
    /// an ignored person says; a thread by itself. Oldest first, and only once.
    #[tokio::test]
    async fn what_came_without_rules_is_announced_by_the_same_rules_as_the_rest() {
        use super::super::spaces::fake::ME;
        use serde_json::json;

        let now = now_ms();
        let said = |id: &str, body: &str| timeline_message_json(id, now, body, None);
        let reply =
            |id: &str, body: &str, root: &str| timeline_message_json(id, now, body, Some(root));
        let mut ours = reply("$ours", "ours", "$root1");
        ours["sender"] = json!(ME);
        let mut redacted = said("$redacted", "gone");
        redacted["unsigned"] = json!({ "redacted_because": { "type": "m.room.redaction" } });
        let mut edit = said("$edit", "* two");
        edit["content"]["m.relates_to"] = json!({ "rel_type": "m.replace", "event_id": "$plain" });
        edit["content"]["m.new_content"] = json!({ "msgtype": "m.text", "body": "two" });
        let mut ignored = said("$ignored", "from someone ignored");
        ignored["sender"] = json!("@eve:localhost");
        let mut mention = said("$mention", "look here");
        mention["content"]["m.mentions"] = json!({ "user_ids": [ME] });
        let answer = json!({
            "timeline": { "events": [
                timeline_message_json("$old", now - 180_000, "three minutes ago", None),
                said("$read", "read elsewhere"),
                reply("$answered", "answered", "$root1"),
                ours,
                reply("$other", "in another thread", "$root2"),
                said("$plain", "one"),
                redacted,
                edit,
                ignored,
                mention,
            ] },
            "ephemeral": { "events": [{
                "type": "m.receipt",
                "content": { "$read": { "m.read": { ME: { "ts": now, "thread_id": "main" } } } },
            }] },
        });
        for muted in [false, true] {
            let (_server, client, room) = late_room(vec![answer.clone()], muted).await;
            let (announcer, mut events) = announcer(&client);
            let (cache, _drops) = crate::matrix::cache::room(&room).await.unwrap();
            let messages = cache.events().await.unwrap();
            assert_eq!(messages.len(), 10);
            // While our membership is not known nothing can be said, and nothing is lost.
            let mut seen = HashSet::new();
            announcer.look_at(&room, &messages, &mut seen).await;
            assert_eq!(told(&mut events), [""; 0]);

            room.sync_members().await.unwrap();
            announcer.look_at(&room, &messages, &mut seen).await;
            let wanted: &[&str] = if muted {
                &[]
            } else {
                &[
                    "in another thread, in $root2",
                    "one",
                    "suppressed",
                    "look here, loud",
                ]
            };
            assert_eq!(told(&mut events), wanted, "muted: {muted}");
            announcer.look_at(&room, &messages, &mut seen).await;
            assert_eq!(told(&mut events), [""; 0], "again");
        }
    }

    /// Whoever wrote in a room after a message has read it, with whatever kind of event.
    #[test]
    fn nothing_from_before_our_own_newest_message_is_late_news() {
        let event = |id: &str, sender: &str, rules: bool| {
            let mut json = timeline_message_json(id, now_ms(), "text", None);
            json["sender"] = serde_json::json!(sender);
            let mut event =
                TimelineEvent::from_plaintext(Raw::from_json_string(json.to_string()).unwrap());
            if rules {
                event.set_push_actions(vec![Action::Notify]);
            }
            event
        };
        let (me, bob) = ("@alice:localhost", "@bob:localhost");
        let own = <&UserId>::try_from(me).unwrap();
        let ids = |events: &[TimelineEvent]| -> Vec<String> {
            late_news(events, own)
                .into_iter()
                .map(|event| event.event_id().unwrap().to_string())
                .collect()
        };
        let events = [
            event("$1", bob, false),
            event("$2", me, false),
            event("$3", bob, false),
            // Announced when it came.
            event("$4", bob, true),
            event("$5", bob, false),
        ];
        assert_eq!(ids(&events), ["$3", "$5"]);
        assert_eq!(ids(&events[..2]), [""; 0]);
    }

    /// An answer that the SDK took in before it had the members, and whose messages it gives
    /// to the room's cache only afterwards: they are announced as well, once. What came with
    /// rules is left to the SDK.
    #[tokio::test]
    async fn a_message_still_on_its_way_when_the_members_come_is_announced_too() {
        use serde_json::json;

        let now = now_ms();
        let answer = |events: serde_json::Value| json!({ "timeline": { "events": events } });
        let answers = vec![
            answer(json!([])),
            answer(json!([timeline_message_json(
                "$1",
                now,
                "on its way",
                None
            )])),
            answer(json!([timeline_message_json(
                "$2",
                now,
                "with rules",
                None
            )])),
            answer(json!([timeline_message_json(
                "$3",
                now,
                "with rules too",
                None
            )])),
        ];
        let (_server, client, room) = late_room(answers, false).await;
        let (announcer, mut events) = announcer(&client);
        let (members_came, rooms) = mpsc::unbounded_channel();
        members_came.send(room.room_id().to_owned()).unwrap();
        let changes = crate::matrix::cache::changes(&client).unwrap();
        let work = tokio::spawn(announcer.run(rooms, changes));
        client.sync_once(SyncSettings::default()).await.unwrap();
        room.sync_members().await.unwrap();
        client.sync_once(SyncSettings::default()).await.unwrap();
        let first = tokio::time::timeout(Duration::from_secs(5), events.recv()).await;
        assert!(
            matches!(first, Ok(Some(MatrixEvent::LateNotice(notice))) if notice.body == "on its way")
        );
        client.sync_once(SyncSettings::default()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(told(&mut events), [""; 0]);
        work.abort();
    }

    /// The list of who is ignored comes in the same answer, and the tracker has not taken it in.
    #[tokio::test]
    async fn a_message_that_comes_with_the_word_that_its_sender_is_ignored_is_kept_quiet() {
        use super::super::spaces::fake;
        use serde_json::json;

        let bob = crate::matrix::left::testing::BOB;
        for ignores in [false, true] {
            let mut message = timeline_message_json("$1", now_ms(), "hello", None);
            message["content"]["m.mentions"] = json!({ "user_ids": [fake::ME] });
            let mut room = fake::joined(false, vec![]);
            room["timeline"]["events"] = json!([message]);
            let mut news = json!({
                "next_batch": "s2",
                "rooms": { "join": { "!r:localhost": room } },
            });
            if ignores {
                let content = json!({ "ignored_users": { bob: {} } });
                news["account_data"] =
                    json!({ "events": [{ "type": "m.ignored_user_list", "content": content }] });
            }
            let news = news.to_string();
            let syncs = std::sync::atomic::AtomicUsize::new(0);
            let server = fake::Server::answering(
                json!({}),
                Box::new(move |request| {
                    let second = request.path.ends_with("/sync")
                        && syncs.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1;
                    second.then(|| fake::Reply::Json(news.clone()))
                }),
            )
            .await;
            let client = fake::client(&server).await;
            let (events, mut said) = crate::matrix::matrix_event_channel();
            let (_nobody, ignored) = watch::channel(IgnoredSet::default());
            let _watch = watch(&client, events, ignored, LeftRooms::default()).await;
            client.sync_once(SyncSettings::default()).await.unwrap();
            match said.try_recv() {
                Ok(MatrixEvent::Notice(notice)) if !ignores => assert_eq!(notice.body, "hello"),
                Ok(MatrixEvent::SuppressedNotice { .. }) if ignores => {}
                other => panic!("ignores: {ignores}, {other:?}"),
            }
            assert!(said.try_recv().is_err());
        }
    }

    /// Whoever was ignored before is so from the start, without the server saying it again.
    #[tokio::test]
    async fn who_is_ignored_is_known_from_the_store_after_a_restart() {
        use super::super::spaces::fake;
        use serde_json::json;

        let bob = crate::matrix::left::testing::BOB;
        let content = json!({ "ignored_users": { bob: {} } });
        let first = json!({
            "next_batch": "s1",
            "account_data": { "events": [{ "type": "m.ignored_user_list", "content": content }] },
        });
        let first = std::sync::Mutex::new(Some(first.to_string()));
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                let sync = request.path.ends_with("/sync");
                let first = sync.then(|| first.lock().unwrap().take()).flatten();
                first.map(fake::Reply::Json)
            }),
        )
        .await;
        let stores =
            std::env::temp_dir().join(format!("matrix-rat-ignored-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&stores);
        let (_nobody, ignored) = watch::channel(IgnoredSet::default());
        for start in ["first", "second"] {
            let client = fake::client_with_databases(&server, &stores).await;
            let bob = UserId::parse(bob).unwrap();
            assert!(is_ignored(&client, &ignored, &bob), "{start} start");
        }
        let _ = std::fs::remove_dir_all(&stores);
    }

    /// Who has the members first is told, and then the worker's own fetch ends: the room is
    /// named twice, its message is announced once.
    #[tokio::test]
    async fn a_room_named_twice_has_its_message_announced_once() {
        use serde_json::json;

        let late = timeline_message_json("$1", now_ms(), "early", None);
        let mut ignored = timeline_message_json("$2", now_ms(), "from someone ignored", None);
        ignored["sender"] = json!("@eve:localhost");
        let answers = vec![json!({ "timeline": { "events": [late, ignored] } })];
        let (_server, client, room) = late_room(answers, false).await;
        room.sync_members().await.unwrap();
        let (announcer, mut events) = announcer(&client);
        let (members_came, rooms) = mpsc::unbounded_channel();
        let changes = crate::matrix::cache::changes(&client).unwrap();
        let work = tokio::spawn(announcer.run(rooms, changes));
        for _ in 0..2 {
            members_came.send(room.room_id().to_owned()).unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert_eq!(told(&mut events), ["early", "suppressed"]);
        work.abort();
    }

    /// A message the SDK applied no rules to is one that came before our membership was known;
    /// one that it cannot read never has any, and what is no message or our own is no news.
    #[test]
    fn only_a_message_of_somebody_else_that_can_be_read_came_without_rules() {
        use serde_json::json;

        let own = matrix_sdk::ruma::user_id!("@alice:localhost");
        let text = json!({ "msgtype": "m.text", "body": "hi" });
        let came = |sender: &str, content: &serde_json::Value, rules: bool| {
            super::came_without_rules(&cached("$1", sender, content.clone(), rules), own)
        };
        assert!(came("@bob:localhost", &text, false));
        assert!(!came("@bob:localhost", &text, true));
        assert!(!came("@alice:localhost", &text, false));
        assert!(!came("@bob:localhost", &json!({ "msgtype": 1 }), false));
        let joined = json!({
            "type": "m.room.member",
            "state_key": "@bob:localhost",
            "event_id": "$2",
            "sender": "@bob:localhost",
            "origin_server_ts": 1,
            "content": { "membership": "join" },
        });
        let joined = Raw::from_json_string(joined.to_string()).unwrap();
        assert!(!super::came_without_rules(
            &TimelineEvent::from_plaintext(joined),
            own
        ));
    }

    /// What the SDK counts more by itself than when the late ones were counted may be one of
    /// them: it is not added a second time.
    #[test]
    fn late_counts_make_way_for_what_the_sdk_counts_after_all() {
        let counts = LateCounts {
            late: (2, 1),
            beside: (3, 0),
        };
        assert_eq!(counts.to_add((3, 0)), (2, 1));
        assert_eq!(counts.to_add((4, 1)), (1, 0));
        assert_eq!(counts.to_add((9, 9)), (0, 0));
        // Something was read: the late ones are counted anew at once.
        assert_eq!(counts.to_add((0, 0)), (2, 1));
    }

    /// What was told is told once, whoever tells it, and no more is remembered than may be.
    #[test]
    fn a_message_is_told_for_the_first_time_once() {
        let id = |id: &str| EventId::parse(id).unwrap();
        let told = Told::default();
        let elsewhere = told.clone();
        assert!(told.first(&id("$1")));
        assert!(!elsewhere.first(&id("$1")));
        assert!(elsewhere.first(&id("$2")));
        for n in 0..2 * Told::MOST {
            told.first(&id(&format!("$more{n}")));
        }
        assert!(lock_or_recover(&told.0).len() <= Told::MOST);
        // The oldest went, one for each that came.
        for n in Told::MOST..2 * Told::MOST {
            assert!(!told.first(&id(&format!("$more{n}"))), "{n}");
        }
        assert!(told.first(&id("$1")));
    }

    /// What was read here covers what came before it, in its own thread only.
    #[test]
    fn what_was_read_here_covers_what_came_before_it() {
        let text = serde_json::json!({ "msgtype": "m.text", "body": "hi" });
        let events: Vec<_> = ["$1", "$2", "$3"]
            .iter()
            .map(|id| cached(id, "@bob:localhost", text.clone(), false))
            .collect();
        let room = RoomId::parse("!r:localhost").unwrap();
        let id = |id: &str| EventId::parse(id).unwrap();
        let here = ReadHere::default();
        let covers = |root: Option<&str>, of: &str| here.covers(&events, &room, root, &id(of));
        assert!(!covers(None, "$1"));
        here.read(&room, None, id("$2"));
        assert!(covers(None, "$1") && covers(None, "$2") && !covers(None, "$3"));
        assert!(!covers(Some("$1"), "$2"));
        here.read(&room, Some("$1"), id("$3"));
        assert!(covers(Some("$1"), "$2"));
        assert!(!covers(None, "$3"));
        for n in 0..2 * ReadHere::MOST {
            here.read(&room, Some(&format!("${n}")), id("$3"));
        }
        assert!(lock_or_recover(&here.0).len() <= ReadHere::MOST);
        for n in ReadHere::MOST..2 * ReadHere::MOST {
            assert!(covers(Some(&format!("${n}")), "$3"), "{n}");
        }
        assert!(!covers(None, "$1"));
    }

    /// So much changed at once that nobody can say in which rooms: the rooms that are waited
    /// for are looked at all the same.
    #[tokio::test]
    async fn a_message_still_on_its_way_is_announced_when_too_much_changed_at_once() {
        use serde_json::json;

        let late = timeline_message_json("$1", now_ms(), "on its way", None);
        let answers = vec![
            json!({ "timeline": { "events": [] } }),
            json!({ "timeline": { "events": [late] } }),
        ];
        let (_server, client, room) = late_room(answers, false).await;
        let (announcer, mut events) = announcer(&client);
        let (members_came, rooms) = mpsc::unbounded_channel();
        members_came.send(room.room_id().to_owned()).unwrap();
        // Room for one change.
        let (tell, changes) = broadcast::channel(1);
        let work = tokio::spawn(announcer.run(rooms, changes));
        client.sync_once(SyncSettings::default()).await.unwrap();
        room.sync_members().await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(told(&mut events), [""; 0]);
        for other in ["!a:localhost", "!b:localhost"] {
            let room_id = RoomId::parse(other).unwrap();
            tell.send(RoomEventCacheGenericUpdate { room_id }).unwrap();
        }
        let first = tokio::time::timeout(Duration::from_secs(5), events.recv()).await;
        assert!(
            matches!(first, Ok(Some(MatrixEvent::LateNotice(notice))) if notice.body == "on its way")
        );
        work.abort();
    }

    /// The real worker at a server that leaves our own membership out and takes its time with
    /// the member list: a message that comes meanwhile is announced once the list is there,
    /// and only once. What is old is not, and what comes later is announced as ever.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_message_that_came_before_our_membership_was_known_is_announced_afterwards() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        use serde_json::json;

        use super::super::spaces::fake;
        use crate::matrix::{SecretStoreMode, WorkerOptions, spawn_with};

        const ROOM: &str = "!r:localhost";
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let members = Arc::new(tokio::sync::Semaphore::new(0));
        let more = Arc::new(AtomicBool::new(false));
        let sync = fake::syncing({
            let (members, more) = (members.clone(), more.clone());
            move |answer| match answer {
                0 => Some(json!({ ROOM: {
                    "name": "Room",
                    "initial": true,
                    "bump_stamp": 1,
                    "required_state": [
                        fake::state("m.room.create", "", json!({ "creator": fake::ME })),
                        fake::state(
                            "m.room.member",
                            crate::matrix::left::testing::BOB,
                            json!({ "membership": "join", "displayname": "Bob" }),
                        ),
                    ],
                    "timeline": [
                        timeline_message_json("$old", now_ms - 600_000, "ten minutes ago", None),
                    ],
                } })),
                1 => Some(json!({ ROOM: {
                    "bump_stamp": 2,
                    "timeline": [timeline_message_json("$early", now_ms, "early", None)],
                } })),
                // Asked for what follows the early one: that was taken in, without rules.
                2 => {
                    members.add_permits(1);
                    more.load(Ordering::SeqCst).then(|| {
                        json!({ ROOM: {
                            "bump_stamp": 3,
                            "timeline": [timeline_message_json("$later", now_ms, "later", None)],
                        } })
                    })
                }
                _ => None,
            }
        });
        let listed = |who: &str| {
            let mut event = fake::state(
                "m.room.member",
                who,
                json!({ "membership": "join", "displayname": "Bob" }),
            );
            event["room_id"] = json!(ROOM);
            event
        };
        let list = json!({ "chunk": [
            listed(crate::matrix::left::testing::BOB),
            listed(fake::ME),
        ] })
        .to_string();
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                if request.path.ends_with("/members") {
                    return Some(fake::Reply::Held(members.clone(), list.clone()));
                }
                sync(request)
            }),
        )
        .await;

        let root = std::env::temp_dir().join(format!("matrix-rat-late-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "late".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, mut events) = spawn_with(paths, WorkerOptions::agent(SecretStoreMode::File));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        let mut said = Vec::new();
        for _ in 0..2 {
            let next = async {
                loop {
                    match events.recv().await.expect("worker stopped") {
                        MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                        MatrixEvent::Notice(notice) => return notice.body,
                        MatrixEvent::LateNotice(notice) => {
                            return format!("{}, late", notice.body);
                        }
                        _ => {}
                    }
                }
            };
            if let Ok(body) = tokio::time::timeout(Duration::from_secs(10), next).await {
                said.push(body);
            }
            more.store(true, Ordering::SeqCst);
        }
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(said, ["early, late", "later"]);
    }

    #[tokio::test]
    async fn no_members_are_fetched_for_a_room_left_here() {
        use matrix_sdk::ruma::room_id;
        use matrix_sdk_ui::room_list_service::RoomListItem;

        let room = room_id!("!quiet:localhost");
        let client = Server {
            without_members: vec![room.as_str()],
            ..Server::default()
        }
        .client()
        .await;
        let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
        let left = LeftRooms::default();
        left.mark(room);
        let mut own = OwnMembers::default();
        own.ensure(&rooms, &left);
        assert!(own.tried.is_empty());
        assert!(own.checks.is_empty());
        assert!(own.fetches.is_empty());
        // The same room, not left: its local check runs off the loop without recounting,
        // then `ensure` promotes the missing room into a fetch.
        assert!(!own.ensure(&rooms, &LeftRooms::default()));
        assert!(own.checking.rooms.contains_key(room));
        assert!(own.tried.is_empty());
        assert!(!own.finished().await);
        assert!(own.missing.contains(room));
        assert!(!own.ensure(&rooms, &LeftRooms::default()));
        assert!(own.tried.contains(room));
        assert_eq!(own.fetches.len(), 1);
    }

    #[tokio::test]
    async fn known_own_member_marks_fine_without_recount_or_counting_against_most() {
        use matrix_sdk::ruma::room_id;
        use matrix_sdk_ui::room_list_service::RoomListItem;

        let room = room_id!("!known:localhost");
        let client = Server {
            joined: vec![room.as_str()],
            ..Server::default()
        }
        .client()
        .await;
        let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
        let left = LeftRooms::default();
        let mut own = OwnMembers::default();
        // `ensure` is non-blocking: the local store check runs in `checks`, not inline.
        assert!(!own.ensure(&rooms, &left));
        assert!(own.checking.rooms.contains_key(room));
        assert!(own.fine.is_empty());
        assert!(own.tried.is_empty());
        // A "known" outcome moves the room to `fine` without triggering a recount or
        // counting against `MOST`.
        assert!(!own.finished().await);
        assert!(own.fine.contains(room));
        assert!(own.tried.is_empty());
        assert!(own.missing.is_empty());
        assert!(own.late.is_empty());
        assert!(own.checking.rooms.is_empty());
        assert!(!own.ensure(&rooms, &left));
        assert!(own.checks.is_empty());
        assert!(own.fetches.is_empty());
    }

    /// What is remembered of a room where we are not any more: nothing.
    fn assert_nothing_is_remembered(own: &OwnMembers) {
        let rooms = [&own.unruled, &own.fine, &own.tried, &own.missing];
        assert_eq!(rooms.map(HashSet::len), [0; 4]);
        let running = [
            &own.awaited,
            &own.checking,
            &own.fetching,
            &own.late_counting,
        ];
        assert_eq!(running.map(|of| of.rooms.len()), [0; 4]);
        assert!(own.failed_checks.is_empty() && own.panic_counts.is_empty());
        assert!(own.late.is_empty() && own.late_cached.is_empty() && own.late_stamp.is_empty());
    }

    #[tokio::test]
    async fn nothing_is_remembered_of_a_room_once_we_are_out_of_it() {
        use matrix_sdk::ruma::room_id;
        use matrix_sdk_ui::room_list_service::RoomListItem;

        let id = || room_id!("!known:localhost").to_owned();
        let client = Server {
            joined: vec!["!known:localhost"],
            ..Server::default()
        }
        .client()
        .await;
        let running = || Running {
            rooms: HashMap::from([(id(), 1)]),
            started: 1,
        };
        let everything = || OwnMembers {
            unruled: HashSet::from([id()]),
            awaited: running(),
            fetching: running(),
            late_counting: running(),
            fine: HashSet::from([id()]),
            tried: HashSet::from([id()]),
            checking: running(),
            missing: HashSet::from([id()]),
            failed_checks: HashMap::from([(id(), Instant::now())]),
            panic_counts: HashMap::from([(id(), 1)]),
            late: HashMap::from([(id(), HashMap::new())]),
            late_cached: HashMap::from([(id(), LateCounts::default())]),
            late_stamp: HashMap::from([(id(), (1, (1, 1), None))]),
            client: Some(client.clone()),
            ..OwnMembers::default()
        };
        let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
        // Left here, though it looks joined still.
        let left = LeftRooms::default();
        left.mark(&id());
        let mut own = everything();
        own.ensure(&rooms, &left);
        assert_nothing_is_remembered(&own);
        // Left wherever; and then it goes from the list, too.
        client.rooms().pop().unwrap().leave().await.unwrap();
        for rooms in [rooms, Default::default()] {
            let mut own = everything();
            own.ensure(&rooms, &LeftRooms::default());
            assert_nothing_is_remembered(&own);
        }
    }

    /// What a task that runs for a room can answer.
    #[derive(Clone, Copy, Debug)]
    enum Answer {
        /// Whether the member list came.
        List(bool),
        /// The members are fetched, and whether there are unread messages.
        Fetch(bool),
        /// Whether our membership is known; nothing, as it panicked.
        Check(Option<bool>),
        /// The late messages are counted, or all of them are done with.
        Count { done: bool },
    }

    impl Answer {
        fn start(self, own: &mut OwnMembers, room_id: OwnedRoomId) -> Task {
            let running = match self {
                Self::List(_) => &mut own.awaited,
                Self::Fetch(_) => &mut own.fetching,
                Self::Check(_) => &mut own.checking,
                Self::Count { .. } => &mut own.late_counting,
            };
            running.start(room_id)
        }

        fn comes(self, own: &mut OwnMembers, task: Task) {
            match self {
                Self::List(came) => own.took_list::<()>(Ok((task, came))),
                Self::Fetch(unread) => {
                    own.took_fetch::<()>(Some(Ok((task, Some(unread)))));
                }
                Self::Check(known) => own.took_check::<()>(Some(Ok((task, known)))),
                Self::Count { done } => {
                    let outcome = LateCountOutcome {
                        counts: LateCounts {
                            late: (1, 1),
                            beside: (0, 0),
                        },
                        known: HashMap::new(),
                        done,
                    };
                    own.took_late::<()>(Some(Ok((task, Some(outcome)))));
                }
            }
        }
    }

    /// A room is left and joined again while a task runs for it, and then that one answers.
    /// Another of its kind may run for the room by then, whose answer still counts.
    #[test]
    fn an_answer_from_before_we_left_a_room_changes_nothing_once_we_joined_it_again() {
        let id = || matrix_sdk::ruma::room_id!("!r:localhost").to_owned();
        let remembered = |own: &OwnMembers| {
            (
                (own.unruled.clone(), own.fine.clone(), own.missing.clone()),
                (own.panic_counts.clone(), own.failed_checks.clone()),
                (own.late.clone(), own.late_stamp.clone()),
                own.late_cached.get(&id()).map(|counts| counts.late),
            )
        };
        let answers = [
            Answer::List(true),
            Answer::List(false),
            Answer::Fetch(true),
            Answer::Check(Some(true)),
            Answer::Check(Some(false)),
            Answer::Check(None),
            Answer::Count { done: false },
            Answer::Count { done: true },
        ];
        let mut wrong = Vec::new();
        for answer in answers {
            for another in [false, true] {
                let mut own = OwnMembers::default();
                let old = answer.start(&mut own, id());
                own.forget_left(&Default::default(), &LeftRooms::default());
                assert_nothing_is_remembered(&own);
                own.unruled.insert(id());
                own.late.insert(id(), HashMap::new());
                own.late_stamp.insert(id(), (1, (0, 0), None));
                let new = another.then(|| answer.start(&mut own, id()));
                let before = remembered(&own);
                answer.comes(&mut own, old);
                if remembered(&own) != before {
                    wrong.push(format!("{answer:?} was taken, another: {another}"));
                }
                if let Some(new) = new {
                    answer.comes(&mut own, new);
                    if remembered(&own) == before {
                        wrong.push(format!("{answer:?} of the new one was not taken"));
                    }
                }
            }
        }
        assert_eq!(wrong, [""; 0]);
    }

    /// Nor is a room waited for that nobody can answer for.
    #[tokio::test]
    async fn a_named_room_is_given_up_when_nobody_can_answer_for_it() {
        use matrix_sdk::ruma::room_id;
        use matrix_sdk_ui::room_list_service::RoomListItem;

        let (new, gone) = (room_id!("!new:localhost"), room_id!("!gone:localhost"));
        let client = Server {
            without_members: vec![new.as_str()],
            ..Server::default()
        }
        .client()
        .await;
        let left = LeftRooms::default();
        let mut own = OwnMembers {
            client: Some(client.clone()),
            ..OwnMembers::default()
        };
        own.is_unruled(new.to_owned());
        own.is_unruled(gone.to_owned());
        // The room list does not have the new one yet.
        own.ensure(&Default::default(), &left);
        assert_eq!(own.unruled, HashSet::from([new.to_owned()]));
        let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
        own.ensure(&rooms, &left);
        let number = own.awaited.rooms[new];
        let room_id = new.to_owned();
        own.took_list::<()>(Ok((Task { room_id, number }, false)));
        assert!(own.awaited.rooms.is_empty() && own.unruled.is_empty() && own.fine.is_empty());

        for n in 0..2 * OwnMembers::MOST {
            own.is_unruled(RoomId::parse(format!("!r{n}:localhost")).unwrap());
        }
        assert_eq!(own.unruled.len(), OwnMembers::MOST);
    }

    /// The members of a room will not come once we are out of it.
    #[tokio::test]
    async fn nobody_waits_for_the_members_of_a_room_that_we_left() {
        let client = Server {
            without_members: vec!["!new:localhost"],
            ..Server::default()
        }
        .client()
        .await;
        let room = client.rooms().pop().unwrap();
        let mut wait = std::pin::pin!(members_came(room.clone()));
        let short = Duration::from_millis(100);
        assert!(tokio::time::timeout(short, wait.as_mut()).await.is_err());
        room.leave().await.unwrap();
        let ended = tokio::time::timeout(Duration::from_secs(5), wait).await;
        assert_eq!(ended, Ok(false));
    }

    #[tokio::test]
    async fn once_nobody_names_rooms_nobody_is_asked_for_them() {
        let id = matrix_sdk::ruma::room_id!("!r:localhost").to_owned();
        let (name, named) = mpsc::unbounded_channel();
        let mut own = OwnMembers {
            named: Some(named),
            ..OwnMembers::default()
        };
        name.send(id.clone()).unwrap();
        assert!(!own.finished().await);
        assert!(own.unruled.contains(&id));
        drop(name);
        let short = Duration::from_millis(100);
        let ended = tokio::time::timeout(short, own.finished()).await;
        assert!(ended.is_ok() && own.named.is_none());
        let idle = tokio::time::timeout(short, own.finished()).await;
        assert!(idle.is_err());
    }

    #[tokio::test]
    async fn own_member_checks_are_bounded_and_stale_missing_rooms_are_pruned() {
        use matrix_sdk::ruma::room_id;
        use matrix_sdk_ui::room_list_service::RoomListItem;

        let ids = [
            "!r0:localhost",
            "!r1:localhost",
            "!r2:localhost",
            "!r3:localhost",
            "!r4:localhost",
            "!r5:localhost",
        ];
        let client = Server {
            joined: ids.to_vec(),
            ..Server::default()
        }
        .client()
        .await;
        let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
        let left = LeftRooms::default();
        let mut own = OwnMembers::default();
        // A stale room in `missing` that is no longer in `rooms` must be pruned rather
        // than blocking subsequent checks.
        own.missing
            .insert(room_id!("!vanished:localhost").to_owned());
        assert!(!own.ensure(&rooms, &left));
        assert!(own.missing.is_empty());
        assert_eq!(own.checks.len(), OwnMembers::CHECKS_AT_ONCE);
        assert_eq!(own.checking.rooms.len(), OwnMembers::CHECKS_AT_ONCE);
        while !own.checks.is_empty() {
            assert!(!own.finished().await);
            assert!(!own.ensure(&rooms, &left));
        }
        assert_eq!(own.fine.len(), ids.len());
        assert!(own.tried.is_empty());
        assert!(own.fetches.is_empty());
    }

    /// A fetch of a room's members that the server never answers gives its slot back
    /// after its budget (one of two: the browser never gave up, and both held for good
    /// kept every other room's check waiting).
    #[tokio::test]
    async fn a_member_fetch_the_server_never_answers_gives_its_slot_back() {
        use crate::matrix::spaces::fake;
        let server = fake::Server::answering(
            serde_json::json!({ "join": { "!r:localhost": fake::joined(false, vec![]) } }),
            Box::new(|request| {
                request
                    .path
                    .ends_with("/members")
                    .then_some(fake::Reply::Never)
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let room = client.rooms().pop().expect("the room");
        let fetched = tokio::time::timeout(
            Duration::from_secs(5),
            OwnMembers::fetch(room, Door::default(), Duration::from_millis(300)),
        )
        .await;
        assert_eq!(fetched, Ok(None), "the slot was held on");
        assert!(
            server
                .requests()
                .iter()
                .any(|request| request.path.ends_with("/members"))
        );
    }

    /// A4-3: A panicking local membership check for `!a:example` enters cooldown instead
    /// of immediately respawning forever on the next `ensure` call.
    #[tokio::test]
    async fn panicked_own_member_check_backs_off_and_does_not_respawn() {
        use matrix_sdk::ruma::room_id;
        use matrix_sdk_ui::room_list_service::RoomListItem;

        let room = room_id!("!a:example");
        let client = Server {
            joined: vec![room.as_str()],
            ..Server::default()
        }
        .client()
        .await;
        let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
        let left = LeftRooms::default();
        let mut own = OwnMembers::default();

        // 1. Panic inside `spawn_check` is caught and records a cooldown.
        own.spawn_check(room.to_owned(), async {
            panic!("synthetic own-member check panic");
        });
        assert_eq!(own.checks.len(), 1);
        assert!(!own.finished().await);
        assert!(own.checking.rooms.is_empty());
        assert!(own.failed_checks.contains_key(room));
        assert!(!own.ensure(&rooms, &left));
        assert!(
            own.checks.is_empty(),
            "panicked own-member check must not respawn during cooldown"
        );
        assert!(own.fetches.is_empty());

        // 2. Belt-and-suspenders: even an uncaught panic directly in `checks` backs off
        // the room once `checks` empties rather than respawning forever.
        own.failed_checks.clear();
        own.checking.start(room.to_owned());
        own.checks.spawn(async {
            panic!("uncaught raw check panic");
        });
        assert!(!own.finished().await);
        assert!(!own.ensure(&rooms, &left));
        assert!(
            own.checks.is_empty(),
            "uncaught own-member check panic must not respawn in a tight loop"
        );
        assert!(own.failed_checks.contains_key(room));
        assert!(!own.tried.contains(room));

        // 3. Permanent-panic cap: after `MAX_CHECK_PANICS` (3) panics for the same room,
        // it moves to `tried` permanently so it does not keep panicking every 5 minutes.
        own.failed_checks.clear();
        own.spawn_check(room.to_owned(), async {
            panic!("third own-member check panic");
        });
        assert!(!own.finished().await);
        assert!(
            own.tried.contains(room),
            "permanently panicking room must move to tried after MAX_CHECK_PANICS"
        );
        assert!(!own.failed_checks.contains_key(room));
        assert!(!own.ensure(&rooms, &left));
        assert!(own.checks.is_empty());
    }

    /// A message from someone else in a joined room produces one notice with the
    /// sender's name and the text; our own messages produce none.
    /// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_message_from_someone_else_is_announced() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
            .with_test_writer()
            .try_init();
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

        let root = std::env::temp_dir().join(format!("matrix-rat-notify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, mut events) = spawn(paths);
        handle.send(MatrixCmd::LoginPassword {
            homeserver: homeserver.clone(),
            username,
            password: password.into(),
        });
        // Wait until the room list is there, so the sync is running.
        let synced = async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    // The list arrives in batches; wait for a room we have joined.
                    // (The test server collects private rooms of other tests, which
                    // Bob cannot join: wait for the room both are in.)
                    MatrixEvent::Rooms(rooms)
                        if rooms
                            .iter()
                            .any(|room| !room.is_pending() && room.name == "Test Lounge") =>
                    {
                        return rooms;
                    }
                    _ => {}
                }
            }
        };
        let listed = tokio::time::timeout(Duration::from_secs(60), synced)
            .await
            .expect("timed out waiting for rooms");
        let shared_counts: std::collections::HashMap<String, u64> = listed
            .iter()
            .map(|room| (room.id.clone(), room.notifications))
            .collect();
        // Not the invitations: nothing arrives in a room we have not joined.
        let shared: Vec<String> = listed
            .into_iter()
            .filter(|room| !room.is_pending())
            .filter(|room| room.name == "Test Lounge")
            .map(|room| room.id)
            .collect();

        // Bob writes into a room both are in.
        let bob = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        bob.matrix_auth()
            .login_username("bob", "bobpass")
            .initial_device_display_name("matrix-rat notify test")
            .send()
            .await
            .unwrap();
        bob.sync_once(SyncSettings::default()).await.unwrap();
        // A room both are in: Bob joins (or is already in) the first one that lets him.
        let mut room = None;
        for id in &shared {
            let id = <&matrix_sdk::ruma::RoomId>::try_from(id.as_str()).unwrap();
            if let Ok(joined) = bob.join_room_by_id(id).await {
                room = Some(joined);
                break;
            }
        }
        let room = room.expect("bob can join a room of the test user");
        // Give the worker a moment to learn its own membership where the server did
        // not send it.
        tokio::time::sleep(Duration::from_secs(3)).await;
        let text = format!("ping {}", std::process::id());
        room.send(RoomMessageEventContent::text_plain(&text))
            .await
            .unwrap();

        // Either the SDK announces the message itself (it can when it knows our own
        // membership of the room), or the server's notification count for the room
        // goes up, which the UI turns into a notification.
        let before = shared_counts
            .get(room.room_id().as_str())
            .copied()
            .unwrap_or(0);
        let wait = async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Notice(notice) if notice.body == text => {
                        assert_eq!(notice.room_id, room.room_id().as_str());
                        assert!(!format!("{notice:?}").contains("ping"));
                        return "detailed";
                    }
                    MatrixEvent::Rooms(rooms) => {
                        let now = rooms
                            .iter()
                            .find(|listed| listed.id == room.room_id().as_str())
                            .map_or(0, |listed| listed.notifications);
                        if now > before {
                            return "count";
                        }
                    }
                    _ => {}
                }
            }
        };
        let how = tokio::time::timeout(Duration::from_secs(30), wait)
            .await
            .expect("timed out waiting for any sign of the new message");
        eprintln!("announced by: {how}");
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = bob.matrix_auth().logout().await;
        let _ = std::fs::remove_dir_all(root);
    }
}
