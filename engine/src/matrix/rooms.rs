//! Per-room work: timelines, sending, reactions, receipts, invites.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use futures::{StreamExt, pin_mut};
use matrix_sdk::ruma::api::client::receipt::create_receipt::v3::ReceiptType;
use matrix_sdk::ruma::events::Mentions;
use matrix_sdk::ruma::events::room::message::{
    RoomMessageEventContent, RoomMessageEventContentWithoutRelation,
};
use matrix_sdk::ruma::{EventId, OwnedEventId, OwnedTransactionId, OwnedUserId, RoomId, UserId};
use matrix_sdk::{Client, Room, RoomMemberships, SendOutsideWasm};
use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
use matrix_sdk_ui::timeline::{
    EventSendState, EventTimelineItem, MsgLikeKind, RoomExt, SendTarget, Timeline, TimelineDetails,
    TimelineEventFocusThreadMode, TimelineEventItemId, TimelineFocus, TimelineItem,
    TimelineItemContent, TimelineReadReceiptTracking,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{oneshot, watch};

use super::direct::{DirectSend, Door, Try};
use super::first_room::View;
use super::lanes::Lanes;
use super::outbox::Outbox;
use super::paging::{self, PageError, Paging};
use super::safety::{IgnoredSet, is_ignored_in};
use super::{BigUploadCmd, DetachedTimeline, MatrixCmd, MatrixEvent, SdkResult, drafts, threads};
use crate::format::Outgoing;
use crate::locks::lock_or_recover;
use crate::logsafe;
use crate::model::ItemRef;
use crate::rt::{self, JoinHandle};
use crate::time::Instant;

mod as_written;
mod polls;
mod sending;
pub(super) mod to_send;

/// Returns `(max_timelines, idle_expiry)` for the worker's room-timeline cache. Tighter
/// on wasm32 so a phone tab keeps fewer SDK room event caches resident at once (`A1-3`).
const fn timeline_cache_limits(browser: bool) -> (usize, Duration) {
    if browser {
        (3, Duration::from_secs(5 * 60))
    } else {
        (6, Duration::from_secs(20 * 60))
    }
}

/// Recently used timelines stay alive so going back to a room is instant and keeps the
/// history that was already loaded.
const KEEP_TIMELINES: usize = timeline_cache_limits(cfg!(target_family = "wasm")).0;
/// A cached timeline that was not used for this long, and is not shown, is dropped: it
/// holds about 6 KB per message it has loaded (its items, and the SDK's event cache of
/// the room, which cannot shrink while a timeline listens to it). The room's events
/// stay in the store; opened again, it starts from its latest ones and pages back.
const IDLE_TIMELINE: Duration = timeline_cache_limits(cfg!(target_family = "wasm")).1;
const PAGE: u16 = 40;
/// What a page of older or newer messages the user waits for may take, the first page's
/// second try included (see `page_back`): in the browser nothing else ends a request that
/// gets no answer, and natively the SDK retries a failing server for minutes.
const PAGE_BUDGET: Duration = Duration::from_secs(45);
/// At a shutdown, the changes commands left running (a message on its way to the send
/// queue, a reaction) are waited for this long at most. Stopping the sync (up to two
/// seconds) and saving the session come after it, and all of it must end within the
/// three seconds the app waits for the worker when no file is being sent. (What is being
/// written into a send queue as that ends has a moment of its own, see
/// [`super::lanes::Limits`].)
const ACTIONS_WAIT: Duration = Duration::from_millis(750);
/// Coalesce window for bursts of timeline diffs inside [`forward`] (20 ms; independent
/// of `RoomsDue`'s 30 ms room-list settle) so reconnect decryption waves or big
/// back-pages emit at most one snapshot per frame instead of queuing one full
/// `Vec<Message>` copy per diff.
const TIMELINE_SETTLE: Duration = Duration::from_millis(20);
/// Upper bound on immediately ready diff batches drained per loop turn
/// (`wakers::next_now`).
const MAX_DRAIN_DIFF_BATCHES: usize = 1024;
/// Upper bound [`forward`] waits for `matrix-sdk-ui`'s async event-cache update task to
/// deliver a live back-page's diffs when `live_paginate_backwards` returned before the
/// diffs reached the timeline stream.
const LIVE_PAGE_DIFF_WAIT: Duration = Duration::from_millis(250);
/// Upper bound on the off-startup initial `load_pinned_events` GET so a 502 reverse proxy
/// retrying for 15 minutes never holds pins or stalls pagination answers.
const INITIAL_PIN_LOAD_TIMEOUT: Duration = Duration::from_secs(10);

/// A timeline kept for a room (or the open thread), and when it was last used.
struct Cached {
    /// As `threads::key` names it.
    key: String,
    timeline: Arc<Timeline>,
    last_used: Instant,
}

pub(super) enum TimelineBackground {
    Opened(OpenedTimeline),
    ForwarderPanicked,
    ForwarderRestartDue,
}

pub(super) enum OpenedTimeline {
    Live {
        room_id: String,
        thread: Option<String>,
        generation: u64,
        timeline: Arc<Timeline>,
        need_page: bool,
    },
    LiveFailed {
        generation: u64,
        key: String,
        error: anyhow::Error,
    },
    Cached {
        room_id: String,
        thread: Option<String>,
        timeline: Arc<Timeline>,
    },
    CachedFailed {
        key: String,
        error: anyhow::Error,
    },
    Detached {
        room_id: String,
        thread: Option<String>,
        generation: u64,
        target_event: String,
        timeline: Arc<Timeline>,
    },
    Failed {
        generation: u64,
        reason: String,
    },
}

#[cfg(not(target_family = "wasm"))]
type PendingTimelineWork =
    Box<dyn FnOnce(Arc<Timeline>) -> matrix_sdk::BoxFuture<'static, Result<()>> + Send + 'static>;
#[cfg(target_family = "wasm")]
type PendingTimelineWork =
    Box<dyn FnOnce(Arc<Timeline>) -> matrix_sdk::BoxFuture<'static, Result<()>> + 'static>;

/// Who waits for a timeline that is being built.
enum Parked {
    /// Something of its own, that starts once the timeline is there. If it cannot be had, a toast
    /// says why ([`Timelines::fail`]).
    Action {
        what: &'static str,
        work: PendingTimelineWork,
    },
    /// Something in its room's lane ([`super::lanes`]), which is told the timeline, or why it
    /// cannot be had.
    Piece(oneshot::Sender<Result<Arc<Timeline>, String>>),
}

#[derive(Default)]
struct PendingBuild {
    actions: VecDeque<Parked>,
    standalone_task: Option<JoinHandle<()>>,
}

/// An in-flight off-loop `OpenRoom` / `OpenThread` cache-miss timeline build (`A4-8`).
struct PendingOpenRoom {
    room_id: String,
    thread: Option<String>,
    generation: u64,
    paginate: bool,
}

/// What the forwarder is streaming to the UI: a live room/thread timeline, or a
/// detached `/context` slice around an event.
enum StreamKind {
    Live,
    Detached {
        target_event: String,
        timeline: Arc<Timeline>,
        reached_start: Arc<AtomicBool>,
        reached_end: Arc<AtomicBool>,
    },
}

struct ActiveStream {
    room_id: String,
    thread: Option<String>,
    generation: u64,
    kind: StreamKind,
}

/// The view the worker was streaming right before a jump took over, kept in case the UI
/// had already cancelled that jump (`CancelOpenEvent`) before hearing of the switch.
struct BeforeJump {
    jump_generation: u64,
    previous: Option<ActiveStream>,
    at: Instant,
}

struct DetachedForward {
    target_event: String,
    reached_start: Arc<AtomicBool>,
    reached_end: Arc<AtomicBool>,
    /// Live timeline for the same room/thread, used only to count newly arriving tail messages.
    live: Option<Arc<Timeline>>,
}

pub struct Timelines {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    /// Most recently used last.
    cache: VecDeque<Cached>,
    /// The cache keys of what is shown: the open room, and the open thread in it. Their
    /// timelines are never dropped for being idle.
    shown: Vec<String>,
    /// Forwards the open room's timeline to the UI.
    forwarder: Option<JoinHandle<()>>,
    /// Control channel into the active [`forward`] task so pagination answers and
    /// `NudgeSync` flushes drain and emit any held `Timeline` snapshot strictly before
    /// `Paginated*` (browser refocus nit).
    forward_ctl: Option<UnboundedSender<ForwardCtl>>,
    /// Number of times the active view's forwarder was restarted after a panic.
    forwarder_restarts: usize,
    /// When the next forwarder restart is due after a panic.
    forwarder_restart_at: Option<Instant>,
    /// The running request for older messages, if any, and the generation it answers.
    paginator: Option<(u64, Paging)>,
    /// The running request for newer messages on a detached timeline, if any.
    forward_paginator: Option<Paging>,
    /// What `forwarder` is currently streaming (`None` when no room is open).
    active: Option<ActiveStream>,
    /// Saved when a jump replaces `active`, so a late `CancelOpenEvent` can restore it.
    before_jump: Option<BeforeJump>,
    /// Background `/context` request for `OpenEvent`, so slow servers never block sync.
    event_opener: Option<JoinHandle<()>>,
    pending_open_event_gen: Option<u64>,
    /// Background timeline build for cache-miss `OpenRoom`/`OpenThread`, so SQLite
    /// contention on one room never stalls `Shutdown`/`Send`/`OpenRoom` (`A4-8`).
    room_opener: Option<JoinHandle<()>>,
    pending_open_room: Option<PendingOpenRoom>,
    /// Who waits for an in-flight timeline build, keyed by `threads::key(room_id, thread)`, so
    /// that at most one build runs per view.
    pending_builds: std::collections::HashMap<String, PendingBuild>,
    open_tx: UnboundedSender<OpenedTimeline>,
    open_rx: UnboundedReceiver<OpenedTimeline>,
    media: super::media::Media,
    previews: super::previews::Previews,
    /// Running requests for member lists (for sender names).
    member_fetches: rt::JoinSet<()>,
    /// Set while a command for a thread is handled: the event the thread starts at.
    /// `timeline` then answers with that thread's timeline instead of the room's.
    thread: Option<String>,
    read_marks: threads::ReadMarks,
    uploads: super::upload::Uploads,
    /// Files too large for the send queue, sent in slices (the browser's).
    big_uploads: super::big_upload::BigUploads,
    /// What is stored of the drafts, as far as the UI may not know it.
    stored_drafts: drafts::StoredDrafts,
    /// Current ignored users (`m.ignored_user_list`), shared with open timelines.
    ignored: watch::Receiver<IgnoredSet>,
    /// Bumped whenever our own account/room member profile syncs.
    own_refresh: watch::Receiver<u64>,
    own_room_names: super::people::OwnRoomNames,
    bridges: super::bridge::BridgeStates,
    bridge_fetcher: Option<super::bridge::BridgeFetcher>,
    unread_flags: UnreadFlags,
    pinned_cache: Arc<std::sync::Mutex<super::moderation::PinnedCache>>,
    /// Lookups of saved messages at a time, over all requests.
    saved_limit: Arc<tokio::sync::Semaphore>,
    /// The running request for a page of a room's threads, if any.
    thread_lister: Option<JoinHandle<()>>,
    /// The running edit-history lookup for message details, if any.
    edit_history: Option<JoinHandle<()>>,
    /// What commands left running that changes something (a send, a reaction, a read
    /// receipt). It holds the session's client and timelines, so it ends with the
    /// session (see `stop`); at a shutdown it is given a moment first.
    actions: rt::JoinSet<()>,
    /// What commands left running that only looks something up or says something
    /// passing (pinned and saved messages, a source, a retried decryption, typing).
    /// Ends with the session too, and is not waited for.
    lookups: rt::JoinSet<()>,
    /// Rooms left in this session (see [`super::left`]).
    left: super::left::LeftRooms,
    direct_chats: super::own_lists::DirectChats,
    /// Looks at a room's list of members before something is sent there.
    late_members: super::late_members::LateMembers,
    /// Where whatever is sent past the send queues asks first.
    door: Door,
    /// What is sent, room by room, in the order it was written in.
    lanes: Lanes,
    /// What became of the messages that went out lately.
    went: to_send::Went,
    /// Has [`Self::went`] told.
    went_listens: rt::JoinHandle<()>,
    /// How far the user has read, for what is announced late.
    read_here: super::notify::ReadHere,
    /// Whoever turns the send queues.
    outbox: Outbox,
    /// Polls that were ended here.
    ended_polls: polls::Ended,
}

impl Timelines {
    pub fn new(
        client: Client,
        events: crate::matrix::MatrixEventTx,
        ignored: watch::Receiver<IgnoredSet>,
        own_refresh: watch::Receiver<u64>,
        own_room_names: super::people::OwnRoomNames,
        left: super::left::LeftRooms,
    ) -> Self {
        let (open_tx, open_rx) = unbounded_channel();
        let late_members = super::late_members::LateMembers::default();
        let outbox = Outbox::nobody();
        let lanes = Lanes::new(events.clone(), outbox.clone(), left.clone());
        let (went, went_listens) = to_send::Went::listen(&client, events.clone());
        Self {
            media: super::media::Media::new(client.clone(), events.clone()),
            previews: super::previews::Previews::new(client.clone(), events.clone()),
            member_fetches: rt::JoinSet::new(),
            uploads: super::upload::Uploads::new(client.clone(), events.clone()),
            went,
            went_listens,
            big_uploads: super::big_upload::BigUploads::new(client.clone(), events.clone()),
            client,
            cache: VecDeque::new(),
            shown: Vec::new(),
            forwarder: None,
            forward_ctl: None,
            forwarder_restarts: 0,
            forwarder_restart_at: None,
            paginator: None,
            forward_paginator: None,
            active: None,
            before_jump: None,
            event_opener: None,
            pending_open_event_gen: None,
            room_opener: None,
            pending_open_room: None,
            pending_builds: std::collections::HashMap::new(),
            open_tx,
            open_rx,
            thread: None,
            read_marks: Default::default(),
            stored_drafts: Default::default(),
            ignored,
            own_refresh,
            own_room_names,
            bridges: super::bridge::BridgeStates::default(),
            bridge_fetcher: None,
            unread_flags: UnreadFlags::start(events.clone(), left.clone()),
            pinned_cache: Arc::default(),
            saved_limit: Arc::new(tokio::sync::Semaphore::new(super::saved::CONCURRENCY)),
            thread_lister: None,
            edit_history: None,
            actions: rt::JoinSet::new(),
            lookups: rt::JoinSet::new(),
            lanes,
            left,
            direct_chats: Default::default(),
            late_members,
            door: Door::default(),
            read_here: Default::default(),
            outbox,
            ended_polls: polls::Ended::default(),
            events,
        }
    }

    /// The worker's write fence: the big uploads write nothing to the store while it
    /// is up.
    pub(super) fn with_write_fence(mut self, fence: Arc<AtomicBool>) -> Self {
        self.stored_drafts.listed.set_write_fence(fence.clone());
        self.big_uploads.set_write_fence(fence);
        self
    }

    /// Where it says how far the user has read.
    pub(super) fn with_read_here(mut self, read_here: super::notify::ReadHere) -> Self {
        self.read_here = read_here;
        self
    }

    /// With what the whole session changes its direct chats by.
    pub(super) fn with_direct_chats(mut self, chats: super::own_lists::DirectChats) -> Self {
        self.direct_chats = chats;
        self
    }

    pub(super) fn with_late_members(
        mut self,
        late_members: super::late_members::LateMembers,
    ) -> Self {
        self.late_members = late_members;
        self
    }

    pub(super) fn with_door(mut self, door: Door) -> Self {
        self.door = door;
        self
    }

    pub(super) fn with_outbox(mut self, outbox: Outbox) -> Self {
        self.lanes.set_outbox(outbox.clone());
        self.outbox = outbox;
        self
    }

    pub(super) fn with_bridges(
        mut self,
        bridges: super::bridge::BridgeStates,
        fetcher: super::bridge::BridgeFetcher,
    ) -> Self {
        self.bridges = bridges;
        self.bridge_fetcher = Some(fetcher);
        self
    }

    fn request_bridge(&self, room_id: &str) {
        if let Some(fetcher) = &self.bridge_fetcher {
            fetcher.request(room_id);
        }
    }

    /// Polls background timeline work (`OpenEvent` completions and `forwarder` panics /
    /// restart timers) in one `select!`-friendly method so `run_session` holds a single
    /// `&mut Timelines` borrow.
    pub(super) async fn next_background(&mut self) -> TimelineBackground {
        let restart_due = rt::until(self.forwarder_restart_at);
        tokio::pin!(restart_due);
        loop {
            tokio::select! {
                opened = self.open_rx.recv() => {
                    if let Some(opened) = opened {
                        return TimelineBackground::Opened(opened);
                    }
                    std::future::pending::<()>().await;
                }
                () = &mut restart_due => {
                    self.forwarder_restart_at = None;
                    return TimelineBackground::ForwarderRestartDue;
                }
                res = async {
                    match self.forwarder.as_mut() {
                        Some(handle) => handle.await,
                        None => std::future::pending().await,
                    }
                } => {
                    self.forwarder = None;
                    if let Err(err) = res
                        && err.is_panic()
                        && self.active.is_some()
                    {
                        return TimelineBackground::ForwarderPanicked;
                    }
                }
            }
        }
    }

    pub(super) fn on_background<'a>(
        &'a mut self,
        event: TimelineBackground,
    ) -> matrix_sdk::BoxFuture<'a, ()> {
        Box::pin(async move {
            match event {
                TimelineBackground::Opened(opened) => self.on_opened(opened).await,
                TimelineBackground::ForwarderPanicked => {
                    const MAX_FORWARDER_RESTARTS: usize = 3;
                    if self.forwarder_restarts < MAX_FORWARDER_RESTARTS {
                        let delay = crate::reply_guard::backoff_for(self.forwarder_restarts);
                        self.forwarder_restarts += 1;
                        tracing::warn!(
                            restart = self.forwarder_restarts,
                            delay_ms = delay.as_millis() as u64,
                            "timeline forwarder panicked; scheduling restart"
                        );
                        self.forwarder_restart_at = Some(Instant::now() + delay);
                    } else {
                        tracing::error!(
                            restarts = self.forwarder_restarts,
                            "timeline forwarder stopped after repeated panics"
                        );
                        let _ = self.events.send(MatrixEvent::ActionFailed(
                            "Live updates stopped for this room; reopen it to try again."
                                .to_owned(),
                        ));
                    }
                }
                TimelineBackground::ForwarderRestartDue => {
                    let restarts = self.forwarder_restarts;
                    let view = self.active.take();
                    self.restore(view).await;
                    self.forwarder_restarts = restarts;
                }
            }
        })
    }

    #[cfg(test)]
    pub(super) async fn next_opened(&mut self) -> Option<OpenedTimeline> {
        self.open_rx.recv().await
    }

    #[cfg(test)]
    pub(super) async fn settle_open(&mut self) {
        while self.room_opener.is_some() {
            if let Some(opened) = self.next_opened().await {
                self.on_opened(opened).await;
            } else {
                break;
            }
        }
    }

    /// Opens every room and thread that something was sent in and that is not open yet.
    #[cfg(test)]
    pub(super) async fn settle_builds(&mut self) {
        while !self.pending_builds.is_empty() {
            let opened = self.next_opened().await.expect("it is told");
            self.on_opened(opened).await;
        }
    }

    fn cancel_open_event(&mut self) {
        if let Some(task) = self.event_opener.take() {
            task.abort();
        }
        self.pending_open_event_gen = None;
    }

    /// How far the room is that the user is to see.
    pub(super) fn view(&self) -> View {
        if self.pending_open_room.is_some() {
            return View::Opening;
        }
        let Some(active) = &self.active else {
            return View::Nothing;
        };
        match &self.paginator {
            Some((of, page)) if *of == active.generation => match page.loading() {
                true => View::Older,
                false => View::Filled,
            },
            _ => View::Open,
        }
    }

    fn cancel_open_room(&mut self) {
        if let Some(task) = self.room_opener.take() {
            task.abort();
        }
        if let Some(pending) = self.pending_open_room.take() {
            let key = threads::key(&pending.room_id, pending.thread.as_deref());
            // If user actions (e.g. Send) were parked behind this cancelled open, keep
            // them alive via a single standalone build so they are never silently dropped.
            if let Some(build) = self.pending_builds.get_mut(&key)
                && !build.actions.is_empty()
                && build.standalone_task.is_none()
            {
                match self.room(&pending.room_id) {
                    Ok(room) => {
                        let task = self.spawn_standalone_build(
                            room,
                            pending.room_id,
                            pending.thread,
                            key.clone(),
                        );
                        if let Some(build) = self.pending_builds.get_mut(&key) {
                            build.standalone_task = Some(task);
                        }
                    }
                    Err(err) => {
                        let reason = format!("{err:#}");
                        if let Some(build) = self.pending_builds.remove(&key) {
                            for action in build.actions {
                                self.fail_parked(action, anyhow!("{reason}"));
                            }
                        }
                    }
                }
            }
        }
    }

    fn spawn_standalone_build(
        &self,
        room: Room,
        room_id: String,
        thread: Option<String>,
        key: String,
    ) -> JoinHandle<()> {
        let open_tx = self.open_tx.clone();
        let late_members = self.late_members.clone();
        rt::spawn(run_guarded_standalone_build(
            open_tx,
            key,
            move |open_tx, key| async move {
                match build_timeline(&room, thread.as_deref(), &late_members).await {
                    Ok(timeline) => {
                        let _ = open_tx.send(OpenedTimeline::Cached {
                            room_id,
                            thread,
                            timeline,
                        });
                    }
                    Err(error) => {
                        let _ = open_tx.send(OpenedTimeline::CachedFailed { key, error });
                    }
                }
            },
        ))
    }

    fn run_pending_actions(&mut self, key: &str, timeline: Arc<Timeline>) {
        let Some(mut build) = self.pending_builds.remove(key) else {
            return;
        };
        if let Some(task) = build.standalone_task.take() {
            task.abort();
        }
        for parked in build.actions {
            match parked {
                Parked::Action { what, work } => self.spawn(what, work(timeline.clone())),
                Parked::Piece(waits) => {
                    let _ = waits.send(Ok(timeline.clone()));
                }
            }
        }
    }

    pub(super) fn flush_open_timeline(&self) {
        if let Some(ctl) = &self.forward_ctl {
            let _ = ctl.send(ForwardCtl::FlushNow);
        }
    }

    fn spawn_forwarder(
        &mut self,
        room: Room,
        timeline: Arc<Timeline>,
        room_id: String,
        generation: u64,
        thread: Option<String>,
        detached: Option<DetachedForward>,
    ) {
        let (ctl_tx, ctl_rx) = unbounded_channel();
        self.forward_ctl = Some(ctl_tx);
        self.forwarder = Some(rt::spawn(forward(
            room,
            timeline,
            room_id,
            generation,
            self.events.clone(),
            thread,
            self.read_marks.clone(),
            detached,
            self.ignored.clone(),
            self.own_refresh.clone(),
            self.own_room_names.clone(),
            self.bridges.clone(),
            self.bridge_fetcher.clone(),
            self.left.clone(),
            self.ended_polls.subscribe(),
            ctl_rx,
        )));
    }

    pub fn close(&mut self) {
        self.cancel_open_event();
        self.cancel_open_room();
        self.active = None;
        self.before_jump = None;
        self.forwarder_restarts = 0;
        self.forwarder_restart_at = None;
        self.forward_ctl = None;
        // What was shown until now was in use until now.
        let now = Instant::now();
        for key in std::mem::take(&mut self.shown) {
            if let Some(cached) = self.cache.iter_mut().find(|cached| cached.key == key) {
                cached.last_used = now;
            }
        }
        if let Some(task) = self.forwarder.take() {
            task.abort();
        }
        drop(self.paginator.take());
        drop(self.forward_paginator.take());
        // The member lists being loaded are left to finish: the UI asks for a room's
        // list right before it opens the room (which closes the one before), asks once,
        // and files the answer under its room.
    }

    /// Waits briefly on shutdown for in-flight file sends to reach the SDK's send queue,
    /// and for the changes commands left running (a message on its way to the queue)
    /// to end: within `wait` in all, and those at most [`ACTIONS_WAIT`]. Lookups are
    /// not waited for.
    pub async fn finish_uploads(&mut self, wait: std::time::Duration) {
        let deadline = Instant::now() + wait;
        self.uploads.finish(wait).await;
        let deadline = deadline.min(Instant::now() + ACTIONS_WAIT);
        let actions = async { while self.actions.join_next().await.is_some() {} };
        let _ = rt::timeout_at(deadline, futures::future::join(actions, self.lanes.empty())).await;
    }

    /// At the end of the session: closes the timelines, and stops a request for the
    /// threads popup too (which, unlike them, is not bound to the open room), what
    /// commands left running, and the unread marks still to be sent. Nothing of the
    /// session goes on after it: a logout clears its stores right after.
    pub async fn stop(&mut self) {
        self.abort_tasks();
        let (uploads, big_uploads) = (&mut self.uploads, &mut self.big_uploads);
        let files = async {
            // Files being sent go no further, and are answered as not sent.
            uploads.stop().await;
            // A big file being sent goes no further: its page keeps it, for another try.
            big_uploads.stop().await;
        };
        // What is being put into a send queue has a moment to get there, all of it the same one.
        futures::future::join(files, self.lanes.stop()).await;
    }

    /// What of [`Self::stop`] needs no wait: the timelines closed, and every task they
    /// started stopped (a task held by its handle alone would run on).
    fn abort_tasks(&mut self) {
        // First, while what waits for a timeline still can be told that the session stopped.
        self.lanes.stop_now();
        self.close();
        for (_, mut build) in self.pending_builds.drain() {
            if let Some(task) = build.standalone_task.take() {
                task.abort();
            }
        }
        self.member_fetches.abort_all();
        if let Some(task) = self.thread_lister.take() {
            task.abort();
        }
        if let Some(task) = self.edit_history.take() {
            task.abort();
        }
        self.actions.abort_all();
        self.lookups.abort_all();
        self.went_listens.abort();
        self.unread_flags.stop();
    }
}

/// A worker that unwinds (a panic) drops its timelines without the wait of `stop`: their
/// tasks stop all the same. What is being written in a lane ends by itself, within the moment
/// that `stop` would wait for it, and answers then.
impl Drop for Timelines {
    fn drop(&mut self) {
        // The timelines hold all the work that owes the app an answer (`Owed`): parked
        // here, in their sets of tasks and in the uploads'. Unwinding from a panic, the app
        // is told first that the worker crashes, so that it leaves those answers to the
        // crash's rescue; this runs before any field of `self` is dropped.
        if std::thread::panicking() {
            let _ = self.events.send(MatrixEvent::WorkerCrashing);
        }
        self.abort_tasks();
    }
}

impl Timelines {
    /// Starts `work` among [`Self::actions`], letting go of those that are done.
    fn spawn_action(&mut self, work: impl Future<Output = ()> + SendOutsideWasm + 'static) {
        while self.actions.try_join_next().is_some() {}
        self.actions.spawn(work);
    }

    /// Starts `work` among [`Self::lookups`], letting go of those that are done.
    fn spawn_lookup(&mut self, work: impl Future<Output = ()> + SendOutsideWasm + 'static) {
        while self.lookups.try_join_next().is_some() {}
        self.lookups.spawn(work);
    }

    /// Message keys arrived from outside the usual ways (a key file): has every open
    /// timeline try again what it could not decrypt. (The SDK retries by itself for
    /// keys it sees arrive; this covers what that may have missed.)
    pub async fn retry_decryption(&mut self) {
        let mut timelines: Vec<Arc<Timeline>> = self
            .cache
            .iter()
            .map(|cached| cached.timeline.clone())
            .collect();
        if let Some(ActiveStream {
            kind: StreamKind::Detached { timeline, .. },
            ..
        }) = &self.active
        {
            timelines.push(timeline.clone());
        }
        self.spawn_lookup(async move {
            for timeline in timelines {
                // Which sessions does not matter: matrix-sdk-ui 0.21.0 retries
                // everything the timeline shows as undecryptable.
                timeline
                    .retry_decryption(std::iter::empty::<String>())
                    .await;
            }
        });
    }

    /// The room a command is for. Every command finds its room here.
    fn room(&self, room_id: &str) -> Result<Room> {
        let id = RoomId::parse(room_id).map_err(|_| anyhow!("invalid room id"))?;
        let room = self
            .client
            .get_room(&id)
            .ok_or_else(|| anyhow!("this room is not known yet"))?;
        // Left here, and brought back looking joined by a sync answer that was on its
        // way (see `super::left`): as gone as it was before that answer came.
        if room.state() == matrix_sdk::RoomState::Joined && self.left.gone(&room) {
            bail!(NOT_IN_THIS_ROOM);
        }
        Ok(room)
    }

    async fn timeline(&mut self, room_id: &str) -> Result<Arc<Timeline>> {
        let key = threads::key(room_id, self.thread.as_deref());
        if let Some(timeline) = self.cached(&key) {
            return Ok(timeline);
        }
        let room = self.room(room_id)?;
        let thread = self.thread.clone();
        let timeline = build_timeline(&room, thread.as_deref(), &self.late_members).await?;
        self.cache_timeline(&room, room_id, thread.as_deref(), timeline.clone());
        Ok(timeline)
    }

    /// Inserts a newly built timeline into [`Self::cache`], preserving eviction rules and
    /// triggering member loading for room-level timelines.
    fn cache_timeline(
        &mut self,
        room: &Room,
        room_id: &str,
        thread: Option<&str>,
        timeline: Arc<Timeline>,
    ) {
        let key = threads::key(room_id, thread);
        if self.cached(&key).is_some() {
            return;
        }
        if thread.is_some() {
            // One thread at a time stays alive besides the one shown; rooms keep their
            // places. The thread shown is not this one when the UI has not yet heard
            // that a jump took it to another thread: what it sends meanwhile for the
            // thread it still shows must not drop the one its forwarder watches (the
            // next command for it would open a second timeline of it).
            let shown = &self.shown;
            self.cache
                .retain(|cached| !threads::is_thread(&cached.key) || shown.contains(&cached.key));
            self.keep(key, timeline);
            return;
        }
        // Sync only delivers the members it thinks are needed, which leaves many
        // senders (bridged users above all) without a name. Fetch the member list once;
        // the timeline then fills in the names of what is already shown.
        // Skipped when the list is already complete, and stopped with the session.
        self.spawn_members_if_needed(room, &timeline);
        self.keep(key, timeline);
        // The open thread's timeline does not take a room's place.
        let rooms = |cache: &VecDeque<Cached>| {
            cache
                .iter()
                .filter(|cached| !threads::is_thread(&cached.key))
                .count()
        };
        while rooms(&self.cache) > KEEP_TIMELINES
            && let Some(oldest) = self
                .cache
                .iter()
                .position(|cached| !threads::is_thread(&cached.key))
        {
            self.cache.remove(oldest);
        }
    }

    /// Starts streaming `timeline` as the active live view for `(room_id, thread)`.
    fn start_live_forwarder(
        &mut self,
        room: Room,
        timeline: Arc<Timeline>,
        room_id: String,
        thread: Option<String>,
        generation: u64,
        need_page: bool,
    ) {
        self.show(&room_id, thread.as_deref());
        self.active = Some(ActiveStream {
            room_id: room_id.clone(),
            thread: thread.clone(),
            generation,
            kind: StreamKind::Live,
        });
        self.request_bridge(&room_id);
        self.spawn_forwarder(room, timeline.clone(), room_id, generation, thread, None);
        if need_page {
            self.spawn_paginate(timeline, None, generation);
        }
    }

    /// The cached timeline named `key` (see `threads::key`), now the most recently used.
    fn cached(&mut self, key: &str) -> Option<Arc<Timeline>> {
        let at = self.cache.iter().position(|cached| cached.key == key)?;
        let mut cached = self.cache.remove(at)?;
        cached.last_used = Instant::now();
        let timeline = cached.timeline.clone();
        self.cache.push_back(cached);
        Some(timeline)
    }

    fn keep(&mut self, key: String, timeline: Arc<Timeline>) {
        self.cache.push_back(Cached {
            key,
            timeline,
            last_used: Instant::now(),
        });
    }

    /// The room `room_id` and, if given, the thread at `thread` in it are what the UI
    /// shows from now on (until [`Self::close`]).
    fn show(&mut self, room_id: &str, thread: Option<&str>) {
        self.shown = vec![room_id.to_owned()];
        if thread.is_some() {
            self.shown.push(threads::key(room_id, thread));
        }
    }

    /// When a cached timeline that is not shown (or a detached slice stashed across a
    /// jump) will have been idle for [`IDLE_TIMELINE`], if there is one.
    fn next_idle(&self) -> Option<Instant> {
        let cached = self
            .cache
            .iter()
            .filter(|cached| !self.shown.contains(&cached.key))
            .map(|cached| cached.last_used + IDLE_TIMELINE)
            .min();
        let stashed = self
            .before_jump
            .as_ref()
            .filter(|saved| {
                matches!(
                    &saved.previous,
                    Some(ActiveStream {
                        kind: StreamKind::Detached { .. },
                        ..
                    })
                )
            })
            .map(|saved| saved.at + IDLE_TIMELINE);
        match (cached, stashed) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Ends when a cached timeline has been idle long enough to be dropped (by
    /// [`Self::drop_idle`]); never while there is none. Borrows nothing: the session loop
    /// makes it anew each time round.
    pub(super) fn idle_due(&self) -> impl Future<Output = ()> + use<> {
        rt::until(self.next_idle())
    }

    /// Drops the cached timelines that have not been used for [`IDLE_TIMELINE`] at `now`
    /// and are not shown, and any pre-jump view stashed for at least that long. A task
    /// still at work with a timeline (a send, a page) keeps it until it is done; the next
    /// command for the room opens a new one.
    pub(super) fn drop_idle(&mut self, now: Instant) {
        let shown = &self.shown;
        self.cache.retain(|cached| {
            shown.contains(&cached.key)
                || now.saturating_duration_since(cached.last_used) < IDLE_TIMELINE
        });
        if self
            .before_jump
            .as_ref()
            .is_some_and(|saved| now.saturating_duration_since(saved.at) >= IDLE_TIMELINE)
        {
            self.before_jump = None;
        }
    }

    fn spawn_members_if_needed(&mut self, room: &Room, timeline: &Arc<Timeline>) {
        if is_joined(room, &self.left) && !room.are_members_synced() {
            while self.member_fetches.try_join_next().is_some() {}
            let (door, timeline) = (self.door.clone(), Arc::downgrade(timeline));
            // Cut short, it leaves the senders waiting for their names: so it is done anew then,
            // unless the timeline is gone by that time.
            self.member_fetches.spawn(async move {
                let load = || async {
                    if let Some(timeline) = timeline.upgrade() {
                        #[expect(
                            clippy::disallowed_methods,
                            reason = "given up at the write fence"
                        )]
                        timeline.fetch_members().await;
                    }
                };
                door.anew_after_the_fence(load).await;
            });
        }
    }

    /// Loads one page of older messages into `self.paginator` and reports completion for
    /// `generation`. Any matching `MatrixCmd::Paginate` until it answers is coalesced.
    fn spawn_paginate(
        &mut self,
        timeline: Arc<Timeline>,
        detached_start: Option<Arc<AtomicBool>>,
        generation: u64,
    ) {
        let live = detached_start.is_none() && !timeline.is_threaded();
        let left = self.left.clone();
        let events = self.events.clone();
        let ctl = self.forward_ctl.clone();
        let paging = Paging::spawn_with(
            async move {
                let timeline_for_capture = Arc::clone(&timeline);
                let timeline_for_page = Arc::clone(&timeline);
                let left_for_page = left.clone();
                paginate_back_with_fence(
                    live,
                    || is_joined(timeline.room(), &left),
                    move || async move {
                        let items = timeline_for_capture.items().await;
                        first_event_id(&items)
                    },
                    move || async move {
                        paging::within(
                            PAGE_BUDGET,
                            page_back(&timeline_for_page, live, &left_for_page),
                        )
                        .await
                    },
                    detached_start,
                    generation,
                )
                .await
            },
            move |(answer, wait_for_diff)| {
                deliver_after_forward_flush(&ctl, &events, answer, wait_for_diff);
            },
        );
        // One of an older generation would never answer this one: nobody waits for it.
        if let Some((_, older)) = self.paginator.replace((generation, paging)) {
            older.task.abort();
        }
    }

    /// Tells the UI that what was loading for `view` stopped, when it cannot be shown again
    /// (see [`Self::restore`]): a page it asked for may have been the one `close` aborted,
    /// and it would wait for that page's answer for good.
    fn tell_reset(&self, view: &ActiveStream) {
        let _ = self.events.send(MatrixEvent::TimelineReset {
            room_id: view.room_id.clone(),
            generation: view.generation,
        });
    }

    /// See [`drafts::StoredDrafts::firsts`].
    pub fn first_drafts(&self) -> drafts::Firsts {
        self.stored_drafts.firsts()
    }

    /// Where the session has drafts.
    pub fn listed_drafts(&self) -> drafts::list::Listed {
        self.stored_drafts.listed.clone()
    }

    /// Tells the UI the stored draft of a room (or of the thread a command is being
    /// handled for) when it is opened for the first time. Runs off the worker loop so
    /// SQLite draft reads never stall commands (`A4-8`).
    fn tell_draft(&mut self, room: &Room, room_id: &str) {
        let thread = self.thread.clone();
        self.tell_draft_for(room, room_id, thread.as_deref());
    }

    fn tell_draft_for(&mut self, room: &Room, room_id: &str, thread: Option<&str>) {
        let Some(first) = self.stored_drafts.tell(room_id, thread) else {
            return;
        };
        let room = room.clone();
        let room_id = room_id.to_owned();
        let thread = thread.map(str::to_owned);
        let events = self.events.clone();
        let listed = self.stored_drafts.listed.clone();
        self.spawn_lookup(async move {
            // One that cannot be read is told later (`StoredDrafts::tell`).
            let there = match first.read(&room, thread.as_deref()).await {
                Ok(text) => !text.trim().is_empty(),
                Err(err) => {
                    tracing::warn!(why = %logsafe::kind_any(&err), "could not load the draft");
                    return;
                }
            };
            let place = (room_id, thread);
            if let Some(text) = first.to_tell() {
                let (room_id, thread) = place.clone();
                let _ = events.send(MatrixEvent::Draft {
                    room_id,
                    thread,
                    text,
                });
            }
            // (A build that kept no list has stored it.)
            if there {
                let client = room.client();
                listed.found(client.state_store(), &place).await;
            }
        });
    }

    /// Tells the user what went wrong, in full; the log only gets what kind of error
    /// it was, as its text can name rooms, people and servers.
    fn fail(&self, what: &'static str, err: anyhow::Error) {
        tracing::warn!(why = %logsafe::kind_any(&err), "{what}");
        let _ = self
            .events
            .send(MatrixEvent::ActionFailed(format!("{what}: {err:#}")));
    }

    /// The timeline cannot be had that something waits for: a toast says why, or, if it is in a
    /// lane, its own answer.
    fn fail_parked(&self, parked: Parked, err: anyhow::Error) {
        match parked {
            Parked::Action { what, .. } => self.fail(what, err),
            Parked::Piece(waits) => {
                tracing::warn!(why = %logsafe::kind_any(&err), "no timeline to send in");
                let _ = waits.send(Err(format!("{err:#}")));
            }
        }
    }

    /// Runs `work` in the background and reports a failure to the user.
    fn spawn<F>(&mut self, what: &'static str, work: F)
    where
        F: Future<Output = Result<()>> + SendOutsideWasm + 'static,
    {
        let events_ok = self.events.clone();
        let events_panic = self.events.clone();
        self.spawn_action(crate::reply_guard::run_or_reply_on_panic(
            "rooms::timeline_action",
            async move {
                if let Err(err) = work.await {
                    tracing::warn!(why = %logsafe::kind_any(&err), "{what}");
                    let _ = events_ok.send(MatrixEvent::ActionFailed(format!("{what}: {err:#}")));
                }
            },
            move || {
                let _ = events_panic.send(MatrixEvent::ActionFailed(format!(
                    "{what}: unexpected error"
                )));
            },
        ));
    }

    /// Looks up the room's live timeline (parking behind any in-flight build for the same
    /// view or spawning one shared off-loop build on cache miss so SQLite contention never
    /// blocks the worker loop).
    async fn with_timeline<F, Fut>(&mut self, room_id: &str, what: &'static str, work: F)
    where
        F: FnOnce(Arc<Timeline>) -> Fut + SendOutsideWasm + 'static,
        Fut: Future<Output = Result<()>> + SendOutsideWasm + 'static,
    {
        let key = threads::key(room_id, self.thread.as_deref());
        if let Some(timeline) = self.cached(&key) {
            self.spawn(what, work(timeline));
            return;
        }
        let work: PendingTimelineWork = Box::new(move |timeline| Box::pin(work(timeline)));
        self.park(room_id, key, Parked::Action { what, work });
    }

    /// Has `parked` wait for the timeline `key` (see `threads::key`) of the room `room_id`, which
    /// is not at hand: for the build under way, or for one that starts now.
    fn park(&mut self, room_id: &str, key: String, parked: Parked) {
        let opening_live = self.pending_open_room.as_ref().is_some_and(|pending| {
            threads::key(&pending.room_id, pending.thread.as_deref()) == key
        });
        if opening_live {
            self.pending_builds
                .entry(key)
                .or_default()
                .actions
                .push_back(parked);
            return;
        }
        if let Some(existing) = self.pending_builds.get_mut(&key) {
            existing.actions.push_back(parked);
            return;
        }
        let room = match self.room(room_id) {
            Ok(room) => room,
            Err(err) => return self.fail_parked(parked, err),
        };
        let task =
            self.spawn_standalone_build(room, room_id.to_owned(), self.thread.clone(), key.clone());
        self.pending_builds.insert(
            key,
            PendingBuild {
                actions: VecDeque::from([parked]),
                standalone_task: Some(task),
            },
        );
    }

    /// Returns the detached timeline when viewing it for `(room_id, self.thread)`,
    /// otherwise the live timeline, plus its `reached_start` flag if detached.
    async fn active_timeline(
        &mut self,
        room_id: &str,
    ) -> Result<(Arc<Timeline>, Option<Arc<AtomicBool>>)> {
        if let Some(ActiveStream {
            room_id: active_room,
            thread,
            kind:
                StreamKind::Detached {
                    timeline,
                    reached_start,
                    ..
                },
            ..
        }) = &self.active
            && active_room == room_id
            && *thread == self.thread
        {
            return Ok((timeline.clone(), Some(reached_start.clone())));
        }
        Ok((self.timeline(room_id).await?, None))
    }

    /// The timeline of an older part of the room `room_id` (or of the thread a command is being
    /// handled for), if the user is looking at one.
    fn shown_detached(&self, room_id: &str) -> Option<Arc<Timeline>> {
        if let Some(ActiveStream {
            room_id: active_room,
            thread,
            kind: StreamKind::Detached { timeline, .. },
            ..
        }) = &self.active
            && active_room == room_id
            && *thread == self.thread
        {
            return Some(timeline.clone());
        }
        None
    }

    /// Runs `work` against whichever timeline (detached or live) the user currently has
    /// open for `(room_id, self.thread)`, building off-loop on cache miss (`A4-8`).
    async fn with_active_timeline<F, Fut>(&mut self, room_id: &str, what: &'static str, work: F)
    where
        F: FnOnce(Arc<Timeline>) -> Fut + SendOutsideWasm + 'static,
        Fut: Future<Output = Result<()>> + SendOutsideWasm + 'static,
    {
        if let Some(timeline) = self.shown_detached(room_id) {
            self.spawn(what, work(timeline));
            return;
        }
        self.with_timeline(room_id, what, work).await;
    }

    async fn open_event(
        &mut self,
        room_id: String,
        event_id: String,
        thread_root: Option<String>,
        generation: u64,
    ) {
        self.cancel_open_event();
        self.request_bridge(&room_id);
        let jump_failed = |reason: String| {
            let _ = self
                .events
                .send(MatrixEvent::JumpFailed { generation, reason });
        };
        let room = match self.room(&room_id) {
            Ok(room) => room,
            Err(err) => return jump_failed(err.to_string()),
        };
        if room.state() != matrix_sdk::RoomState::Joined {
            return jump_failed("Join this room before jumping to a message in it.".to_owned());
        }
        let Ok(parsed_event) = EventId::parse(&event_id) else {
            return jump_failed("That link does not name a valid message.".to_owned());
        };
        if let Some(root) = &thread_root
            && EventId::parse(root).is_err()
        {
            return jump_failed("That link does not name a valid thread.".to_owned());
        }

        // Fast path: if the target event is already in a warm live timeline for this room
        // (or matching thread), switch straight to it without touching `/context`.
        let cache_key = threads::key(&room_id, thread_root.as_deref());
        if let Some(at) = self.cache.iter().position(|cached| cached.key == cache_key) {
            let cached = self.cache[at].timeline.clone();
            if let Some(item) = cached.item_by_event_id(&parsed_event).await {
                if is_ignored_in(&self.ignored, item.sender()) {
                    return jump_failed("That message is from an ignored user.".to_owned());
                }
                if item.content().is_redacted() {
                    return jump_failed("That message was deleted.".to_owned());
                }
                let timeline = self.cached(&cache_key).unwrap_or(cached);
                let previous = self.active.take();
                self.close();
                self.show(&room_id, thread_root.as_deref());
                self.before_jump = Some(BeforeJump {
                    jump_generation: generation,
                    previous,
                    at: Instant::now(),
                });
                self.active = Some(ActiveStream {
                    room_id: room_id.clone(),
                    thread: thread_root.clone(),
                    generation,
                    kind: StreamKind::Live,
                });
                self.tell_draft_for(&room, &room_id, thread_root.as_deref());
                self.request_bridge(&room_id);
                self.spawn_forwarder(room, timeline, room_id, generation, thread_root, None);
                return;
            }
        }

        self.pending_open_event_gen = Some(generation);
        let open_tx = self.open_tx.clone();
        let ignored = self.ignored.clone();
        self.event_opener = Some(rt::spawn(run_guarded_open_event(
            open_tx,
            generation,
            move |open_tx| async move {
                // Check the target event before opening a `TimelineFocus::Event` cache so an
                // ignored, MSC4406-blocked, or missing event fails cleanly without leaving a
                // broken `event_focused` entry behind in the SDK's `EventCache`.
                match room.event(&parsed_event, None).await {
                    Ok(ev) => {
                        if let Some(sender) = ev.sender()
                            && is_ignored_in(&ignored, &sender)
                        {
                            let _ = open_tx.send(OpenedTimeline::Failed {
                                generation,
                                reason: "That message is from an ignored user.".to_owned(),
                            });
                            return;
                        }
                    }
                    Err(err) => {
                        let _ = open_tx.send(OpenedTimeline::Failed {
                            generation,
                            reason: friendly_jump_message(&format!("{err:#}")),
                        });
                        return;
                    }
                }
                let thread_mode = match &thread_root {
                    Some(_) => TimelineEventFocusThreadMode::ForceThread,
                    None => TimelineEventFocusThreadMode::Automatic {
                        hide_threaded_events: true,
                    },
                };
                let outcome = room
                    .timeline_builder()
                    .with_internal_id_prefix(super::next_timeline_prefix())
                    .with_focus(TimelineFocus::Event {
                        target: parsed_event.clone(),
                        num_context_events: PAGE / 2,
                        thread_mode,
                    })
                    .track_read_marker_and_receipts(TimelineReadReceiptTracking::MessageLikeEvents)
                    .build()
                    .await;
                let timeline = match outcome {
                    Ok(timeline) => timeline,
                    Err(err) => {
                        let _ = open_tx.send(OpenedTimeline::Failed {
                            generation,
                            reason: friendly_jump_error(&err),
                        });
                        return;
                    }
                };
                let items = timeline.items().await;
                let target = items
                    .iter()
                    .filter_map(|item| item.as_event())
                    .find(|event| event.event_id() == Some(&parsed_event));
                let Some(target) = target else {
                    let _ = open_tx.send(OpenedTimeline::Failed {
                        generation,
                        reason: "Message could not be found.".to_owned(),
                    });
                    return;
                };
                if is_ignored_in(&ignored, target.sender()) {
                    let _ = open_tx.send(OpenedTimeline::Failed {
                        generation,
                        reason: "That message is from an ignored user.".to_owned(),
                    });
                    return;
                }
                if matches!(
                    target.content().as_msglike().map(|c| &c.kind),
                    Some(MsgLikeKind::Redacted)
                ) {
                    let _ = open_tx.send(OpenedTimeline::Failed {
                        generation,
                        reason: "That message was deleted.".to_owned(),
                    });
                    return;
                }
                let resolved_thread = thread_root.or_else(|| {
                    timeline
                        .is_threaded()
                        .then(|| target.content().thread_root().map(|id| id.to_string()))
                        .flatten()
                });
                #[cfg_attr(
                    target_family = "wasm",
                    expect(
                        clippy::arc_with_non_send_sync,
                        reason = "the browser runs on one thread; the SDK's timeline holds JS handles that are not Send, while natively the Arc is shared between tasks"
                    )
                )]
                let timeline = Arc::new(timeline);
                let _ = open_tx.send(OpenedTimeline::Detached {
                    room_id,
                    thread: resolved_thread,
                    generation,
                    target_event: event_id,
                    timeline,
                });
            },
        )));
    }

    pub(super) async fn on_opened(&mut self, opened: OpenedTimeline) {
        match opened {
            OpenedTimeline::LiveFailed {
                generation,
                key,
                error,
            } => {
                if self
                    .pending_open_room
                    .as_ref()
                    .is_none_or(|pending| pending.generation != generation)
                {
                    return;
                }
                self.pending_open_room = None;
                self.room_opener = None;
                let reason = format!("{error:#}");
                self.fail("Could not open the room", error);
                if let Some(build) = self.pending_builds.remove(&key) {
                    for action in build.actions {
                        self.fail_parked(action, anyhow!("{reason}"));
                    }
                }
            }
            OpenedTimeline::Live {
                room_id,
                thread,
                generation,
                timeline,
                need_page,
            } => {
                let Some(pending) = self
                    .pending_open_room
                    .take_if(|pending| pending.generation == generation)
                else {
                    return;
                };
                self.room_opener = None;
                let key = threads::key(&room_id, thread.as_deref());
                let Ok(room) = self.room(&room_id) else {
                    if let Some(build) = self.pending_builds.remove(&key) {
                        for action in build.actions {
                            self.fail_parked(action, anyhow!("room is no longer available"));
                        }
                    }
                    return;
                };
                if room.state() != matrix_sdk::RoomState::Joined {
                    if let Some(build) = self.pending_builds.remove(&key) {
                        for action in build.actions {
                            self.fail_parked(action, anyhow!("room is no longer joined"));
                        }
                    }
                    return;
                }
                self.cache_timeline(&room, &room_id, thread.as_deref(), timeline.clone());
                self.run_pending_actions(&key, timeline.clone());
                self.start_live_forwarder(
                    room,
                    timeline,
                    room_id,
                    thread,
                    generation,
                    need_page || pending.paginate,
                );
            }
            OpenedTimeline::Cached {
                room_id,
                thread,
                timeline,
            } => {
                let key = threads::key(&room_id, thread.as_deref());
                if let Ok(room) = self.room(&room_id)
                    && room.state() == matrix_sdk::RoomState::Joined
                {
                    self.cache_timeline(&room, &room_id, thread.as_deref(), timeline.clone());
                }
                self.run_pending_actions(&key, timeline);
            }
            OpenedTimeline::CachedFailed { key, error } => {
                if let Some(build) = self.pending_builds.remove(&key) {
                    let reason = format!("{error:#}");
                    let mut actions = build.actions.into_iter();
                    if let Some(first) = actions.next() {
                        self.fail_parked(first, error);
                    }
                    for action in actions {
                        self.fail_parked(action, anyhow!("{reason}"));
                    }
                }
            }
            OpenedTimeline::Failed { generation, reason } => {
                if self.pending_open_event_gen != Some(generation) {
                    return;
                }
                self.pending_open_event_gen = None;
                self.event_opener = None;
                let _ = self
                    .events
                    .send(MatrixEvent::JumpFailed { generation, reason });
            }
            OpenedTimeline::Detached {
                room_id,
                thread,
                generation,
                target_event,
                timeline,
            } => {
                if self.pending_open_event_gen != Some(generation) {
                    return;
                }
                self.pending_open_event_gen = None;
                self.event_opener = None;
                let room = match self.room(&room_id) {
                    Ok(room) if room.state() == matrix_sdk::RoomState::Joined => room,
                    Ok(_) => {
                        let _ = self.events.send(MatrixEvent::JumpFailed {
                            generation,
                            reason: "Join this room before jumping to a message in it.".to_owned(),
                        });
                        return;
                    }
                    Err(err) => {
                        let _ = self.events.send(MatrixEvent::JumpFailed {
                            generation,
                            reason: err.to_string(),
                        });
                        return;
                    }
                };
                let previous = self.active.take();
                self.close();
                let prev_thread = self.thread.take();
                self.thread = thread.clone();
                let live = self.timeline(&room_id).await.ok();
                self.thread = prev_thread;
                // The live timeline behind the slice counts what arrives meanwhile.
                self.show(&room_id, thread.as_deref());
                let reached_start = Arc::new(AtomicBool::new(false));
                let reached_end = Arc::new(AtomicBool::new(false));
                self.before_jump = Some(BeforeJump {
                    jump_generation: generation,
                    previous,
                    at: Instant::now(),
                });
                self.active = Some(ActiveStream {
                    room_id: room_id.clone(),
                    thread: thread.clone(),
                    generation,
                    kind: StreamKind::Detached {
                        target_event: target_event.clone(),
                        timeline: timeline.clone(),
                        reached_start: reached_start.clone(),
                        reached_end: reached_end.clone(),
                    },
                });
                self.spawn_members_if_needed(&room, &timeline);
                self.tell_draft_for(&room, &room_id, thread.as_deref());
                self.request_bridge(&room_id);
                self.spawn_forwarder(
                    room,
                    timeline,
                    room_id,
                    generation,
                    thread,
                    Some(DetachedForward {
                        target_event,
                        reached_start,
                        reached_end,
                        live,
                    }),
                );
            }
        }
    }

    /// Reopens the view that was streaming before a jump when `CancelOpenEvent` arrives
    /// after the jump already switched the worker over. Sends `TimelineReset` ahead of
    /// the new forwarder so the app does not keep stale `reached_start`/`reached_end` or
    /// pagination-in-flight flags from while the old forwarder was stopped.
    ///
    /// A view that cannot be opened again (its room gone or left, its timeline not to be
    /// had) is told so too, as a reset.
    async fn restore(&mut self, previous: Option<ActiveStream>) {
        self.close();
        let Some(view) = previous else {
            return;
        };
        let room = match self.room(&view.room_id) {
            Ok(room) if room.state() == matrix_sdk::RoomState::Joined => room,
            _ => return self.tell_reset(&view),
        };
        let ActiveStream {
            room_id,
            thread,
            generation,
            kind,
        } = view;
        match kind {
            StreamKind::Live => {
                let prev_thread = self.thread.take();
                self.thread = thread.clone();
                let timeline = self.timeline(&room_id).await;
                self.thread = prev_thread;
                let Ok(timeline) = timeline else {
                    return self.tell_reset(&ActiveStream {
                        room_id,
                        thread,
                        generation,
                        kind: StreamKind::Live,
                    });
                };
                let need_page = match &thread {
                    Some(root) => thread_needs_page(&timeline.items().await, root),
                    None => false,
                };
                self.show(&room_id, thread.as_deref());
                self.active = Some(ActiveStream {
                    room_id: room_id.clone(),
                    thread: thread.clone(),
                    generation,
                    kind: StreamKind::Live,
                });
                let _ = self.events.send(MatrixEvent::TimelineReset {
                    room_id: room_id.clone(),
                    generation,
                });
                self.request_bridge(&room_id);
                self.spawn_forwarder(room, timeline.clone(), room_id, generation, thread, None);
                if need_page {
                    self.spawn_paginate(timeline, None, generation);
                }
            }
            StreamKind::Detached {
                target_event,
                timeline,
                reached_start,
                reached_end,
            } => {
                let prev_thread = self.thread.take();
                self.thread = thread.clone();
                let live = self.timeline(&room_id).await.ok();
                self.thread = prev_thread;
                self.show(&room_id, thread.as_deref());
                // The cache may have reloaded while the forwarder was down; start afresh.
                reached_start.store(false, Ordering::Release);
                reached_end.store(false, Ordering::Release);
                self.active = Some(ActiveStream {
                    room_id: room_id.clone(),
                    thread: thread.clone(),
                    generation,
                    kind: StreamKind::Detached {
                        target_event: target_event.clone(),
                        timeline: timeline.clone(),
                        reached_start: reached_start.clone(),
                        reached_end: reached_end.clone(),
                    },
                });
                let _ = self.events.send(MatrixEvent::TimelineReset {
                    room_id: room_id.clone(),
                    generation,
                });
                self.request_bridge(&room_id);
                self.spawn_forwarder(
                    room,
                    timeline,
                    room_id,
                    generation,
                    thread,
                    Some(DetachedForward {
                        target_event,
                        reached_start,
                        reached_end,
                        live,
                    }),
                );
            }
        }
    }

    /// Test convenience wrapper around [`Self::handle_in_session`] that also settles any
    /// off-loop cache-miss `OpenRoom`/`OpenThread` task via `next_opened` + `on_opened`.
    #[cfg(test)]
    pub(super) async fn handle(&mut self, command: MatrixCmd) {
        self.handle_in_session(command).await;
        self.settle_open().await;
    }

    /// What the session loop has no arm for itself ([`super::home::Home::Timelines`]).
    pub async fn handle_in_session(&mut self, command: MatrixCmd) {
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "says so of whatever has no arm here"
        )]
        match command {
            // Polls and stickers have a function of their own, on the heap: the SDK calls
            // in them are large, and everything in this function adds to the stack it
            // needs (twice, where a command is handled inside another).
            command @ (MatrixCmd::SendSticker { .. }
            | MatrixCmd::SendPoll { .. }
            | MatrixCmd::EditPoll { .. }
            | MatrixCmd::VotePoll { .. }
            | MatrixCmd::EndPoll { .. }) => {
                Box::pin(self.handle_poll_or_sticker(command)).await;
            }
            // The same for reactions, deletions and what failed to send: the timeline
            // lookups in them add up.
            command @ (MatrixCmd::ToggleReaction { .. }
            | MatrixCmd::Redact { .. }
            | MatrixCmd::Retry { .. }
            | MatrixCmd::Discard { .. }) => {
                Box::pin(self.handle_change(command)).await;
            }
            // And for files, through the send queue or in slices: the big uploads' wait
            // for a timeline, inline here, was what took a command in a thread past the
            // worker thread's stack (see `the_futures_of_handling_a_command_stay_small`).
            command @ (MatrixCmd::SendFiles { .. }
            | MatrixCmd::TakeFileOut { .. }
            | MatrixCmd::BigUpload(_)) => {
                Box::pin(self.handle_files(command)).await;
            }
            MatrixCmd::OpenRoom {
                room_id,
                generation,
            } => {
                self.close();
                let room = match self.room(&room_id) {
                    Ok(room) => room,
                    Err(err) => return self.fail("Could not open the room", err),
                };
                // An invitation has no readable timeline yet.
                if room.state() != matrix_sdk::RoomState::Joined {
                    return;
                }
                self.tell_draft(&room, &room_id);
                let thread = self.thread.clone();
                let key = threads::key(&room_id, thread.as_deref());
                if let Some(timeline) = self.cached(&key) {
                    let need_page = match &thread {
                        Some(root) => thread_needs_page(&timeline.items().await, root),
                        None => false,
                    };
                    self.start_live_forwarder(
                        room, timeline, room_id, thread, generation, need_page,
                    );
                    return;
                }
                // Cache miss: build the SDK timeline off the worker command loop so
                // SQLite contention on one room cannot stall `Shutdown`/`Send`/room
                // switches (`A4-8`). If a standalone build was already running for this
                // key, abort it and carry its queued actions into `room_opener` (`M3`).
                if let Some(build) = self.pending_builds.get_mut(&key)
                    && let Some(task) = build.standalone_task.take()
                {
                    task.abort();
                }
                self.pending_open_room = Some(PendingOpenRoom {
                    room_id: room_id.clone(),
                    thread: thread.clone(),
                    generation,
                    paginate: false,
                });
                let open_tx = self.open_tx.clone();
                let late_members = self.late_members.clone();
                let fail_key = key.clone();
                self.room_opener = Some(rt::spawn(run_guarded_open_room(
                    open_tx,
                    generation,
                    fail_key,
                    move |open_tx, fail_key| async move {
                        match build_timeline(&room, thread.as_deref(), &late_members).await {
                            Ok(timeline) => {
                                let need_page = match &thread {
                                    Some(root) => thread_needs_page(&timeline.items().await, root),
                                    None => false,
                                };
                                let _ = open_tx.send(OpenedTimeline::Live {
                                    room_id,
                                    thread,
                                    generation,
                                    timeline,
                                    need_page,
                                });
                            }
                            Err(error) => {
                                let _ = open_tx.send(OpenedTimeline::LiveFailed {
                                    generation,
                                    key: fail_key,
                                    error,
                                });
                            }
                        }
                    },
                )));
            }
            // No room is shown any more: nothing is forwarded, loaded or looked up
            // for one. The timelines stay cached for the next time they are opened.
            MatrixCmd::CloseRoom => self.close(),
            MatrixCmd::OpenEvent {
                room_id,
                event_id,
                thread_root,
                generation,
            } => {
                self.open_event(room_id, event_id, thread_root, generation)
                    .await;
            }
            MatrixCmd::ListThreads {
                room_id,
                from,
                mine,
                generation,
            } => self.list_threads(room_id, from, mine, generation),
            MatrixCmd::CancelOpenEvent { generation } => {
                if self.pending_open_event_gen == Some(generation) {
                    self.cancel_open_event();
                } else if let Some(saved) = self
                    .before_jump
                    .take_if(|saved| saved.jump_generation == generation)
                {
                    self.restore(saved.previous).await;
                }
            }
            MatrixCmd::Paginate {
                room_id,
                generation,
            } => {
                // Asking to page the jump's generation means the UI adopted it; drop any
                // stashed pre-jump view right away.
                if self
                    .before_jump
                    .as_ref()
                    .is_some_and(|saved| saved.jump_generation == generation)
                {
                    self.before_jump = None;
                }
                // If this room's cache-miss timeline build is still running off-loop,
                // remember to start the page as soon as `OpenedTimeline::Live` arrives.
                if let Some(pending) = self.pending_open_room.as_mut()
                    && pending.room_id == room_id
                    && pending.thread == self.thread
                    && pending.generation == generation
                {
                    pending.paginate = true;
                    return;
                }
                // Asked for a view that is not the one shown (the UI had not yet heard
                // that it changed): nothing is loaded for it, and it is answered at
                // once, as done, so that nothing asks again. Paged, it would take the
                // place of the shown view's own request, which would then never be
                // answered and leave the UI waiting for older messages for good.
                let shown = self.active.as_ref().is_some_and(|active| {
                    active.room_id == room_id
                        && active.thread == self.thread
                        && active.generation == generation
                });
                if !shown
                    || !self
                        .room(&room_id)
                        .is_ok_and(|room| is_joined(&room, &self.left))
                {
                    let _ = self.events.send(MatrixEvent::Paginated {
                        generation,
                        reached_start: true,
                    });
                    return;
                }
                // One request at a time per open room: the one running answers this
                // one too, until it has answered (see `Paging`). (One of another
                // generation is replaced: see `spawn_paginate`.)
                if self
                    .paginator
                    .as_ref()
                    .is_some_and(|(running, paging)| *running == generation && paging.loading())
                {
                    return;
                }
                match self.active_timeline(&room_id).await {
                    Ok((timeline, detached_start)) => {
                        self.spawn_paginate(timeline, detached_start, generation);
                    }
                    Err(err) => {
                        self.fail("Could not load older messages", err);
                        // The UI waits for an answer to every request; report failure
                        // without claiming the room's start was reached.
                        let _ = self.events.send(MatrixEvent::PaginateFailed {
                            generation,
                            newer: false,
                        });
                    }
                }
            }
            MatrixCmd::PaginateForwards {
                room_id,
                generation,
            } => {
                if self
                    .before_jump
                    .as_ref()
                    .is_some_and(|saved| saved.jump_generation == generation)
                {
                    self.before_jump = None;
                }
                let Some(ActiveStream {
                    room_id: active_room,
                    thread,
                    generation: active_gen,
                    kind:
                        StreamKind::Detached {
                            timeline,
                            reached_end,
                            ..
                        },
                }) = &self.active
                else {
                    let _ = self.events.send(MatrixEvent::PaginatedForwards {
                        generation,
                        reached_end: true,
                    });
                    return;
                };
                if *active_room != room_id
                    || *thread != self.thread
                    || *active_gen != generation
                    || !is_joined(timeline.room(), &self.left)
                {
                    let _ = self.events.send(MatrixEvent::PaginatedForwards {
                        generation,
                        reached_end: true,
                    });
                    return;
                }
                // Only for the view shown (above: one for another is answered at once, as
                // for older messages), the one running answers this one too, until it has
                // answered (see `Paging`).
                if self.forward_paginator.as_ref().is_some_and(Paging::loading) {
                    return;
                }
                let timeline = timeline.clone();
                let reached_end_flag = reached_end.clone();
                let left = self.left.clone();
                let events = self.events.clone();
                let ctl = self.forward_ctl.clone();
                self.forward_paginator = Some(Paging::spawn_with(
                    async move {
                        let page = if is_joined(timeline.room(), &left) {
                            paging::within(PAGE_BUDGET, paging::forwards(&timeline, PAGE)).await
                        } else {
                            Ok(true)
                        };
                        let (answer, reached_end) = forward_answer(generation, page);
                        if let Some(reached_end) = reached_end {
                            reached_end_flag.store(reached_end, Ordering::Release);
                        }
                        answer
                    },
                    move |answer| deliver_after_forward_flush(&ctl, &events, answer, None),
                ));
            }
            MatrixCmd::Send {
                send,
                room_id,
                message,
                reply_to,
            } => {
                self.send_text(send, &room_id, message, reply_to);
            }
            MatrixCmd::Edit {
                send,
                room_id,
                item,
                message,
            } => {
                self.edit_text(send, &room_id, item, message);
            }
            MatrixCmd::Pin {
                room_id,
                event_id,
                pinned,
            } => {
                let room = match self.room(&room_id) {
                    Ok(room) => room,
                    Err(err) => {
                        return self.fail("Could not update pinned message", err);
                    }
                };
                let events = self.events.clone();
                let cache = self.pinned_cache.clone();
                self.spawn_action(async move {
                    match super::moderation::pin(&room, &event_id, pinned, &cache).await {
                        Ok(ids) => {
                            let _ = events.send(MatrixEvent::PinnedEvents { room_id, ids });
                        }
                        Err(err) => {
                            let _ = events.send(MatrixEvent::ActionFailed(err));
                        }
                    }
                });
            }
            MatrixCmd::FetchPinned { room_id } => {
                let room = match self.room(&room_id) {
                    Ok(room) => room,
                    Err(err) => {
                        let _ = self.events.send(MatrixEvent::PinnedList {
                            room_id,
                            items: Vec::new(),
                            error: Some(err.to_string()),
                        });
                        return;
                    }
                };
                let events = self.events.clone();
                let cache = self.pinned_cache.clone();
                let ignored = self.ignored.borrow().clone();
                let events_fail = events.clone();
                let room_id_fail = room_id.clone();
                self.spawn_lookup(async move {
                    crate::reply_guard::run_or_reply_on_panic(
                        "rooms::fetch_pinned",
                        async move {
                            let (items, error) =
                                super::moderation::fetch_pinned(&room, &cache, &ignored).await;
                            let _ = events.send(MatrixEvent::PinnedList {
                                room_id,
                                items,
                                error,
                            });
                        },
                        move || {
                            let _ = events_fail.send(MatrixEvent::PinnedList {
                                room_id: room_id_fail,
                                items: Vec::new(),
                                error: Some("Could not load pinned messages.".to_owned()),
                            });
                        },
                    )
                    .await;
                });
            }
            MatrixCmd::Saved(super::SavedCmd::Fetch { request, items }) => {
                use super::saved::Place;
                let wanted = items
                    .into_iter()
                    .take(super::saved::MAX_FETCH)
                    .map(|(room_id, event_id)| {
                        // A room the account has left is known still, but not for
                        // reading. One that is not known at all may yet come.
                        let place = match self.room(&room_id) {
                            Ok(room) =>
                            {
                                #[expect(
                                    clippy::wildcard_enum_match_arm,
                                    reason = "foreign matrix_sdk::RoomState"
                                )]
                                match room.state() {
                                    matrix_sdk::RoomState::Joined => Place::Joined(room),
                                    matrix_sdk::RoomState::Left | matrix_sdk::RoomState::Banned => {
                                        Place::Left
                                    }
                                    _ => Place::Unknown,
                                }
                            }
                            Err(_) => Place::Unknown,
                        };
                        (room_id, event_id, place)
                    })
                    .collect();
                let fetch = super::saved::fetch(
                    request,
                    wanted,
                    self.pinned_cache.clone(),
                    self.saved_limit.clone(),
                    self.events.clone(),
                );
                self.spawn_lookup(fetch);
            }
            MatrixCmd::Forward {
                from_room_id,
                event_id,
                to_room_id,
                number,
            } => {
                let from_room = match self.room(&from_room_id) {
                    Ok(room) => room,
                    Err(err) => {
                        let _ = self.events.send(MatrixEvent::ForwardResult {
                            to_room_id,
                            to_room_name: String::new(),
                            result: Err(format!("Could not forward that message: {err}")),
                        });
                        return;
                    }
                };
                let to_room = match self.room(&to_room_id) {
                    Ok(room) => room,
                    Err(err) => {
                        let _ = self.events.send(MatrixEvent::ForwardResult {
                            to_room_id,
                            to_room_name: String::new(),
                            result: Err(format!("Could not forward that message: {err}")),
                        });
                        return;
                    }
                };
                let client = self.client.clone();
                let events = self.events.clone();
                let budget = self.media.budget_handle();
                let send = DirectSend::Forward {
                    from_room_id,
                    event_id: event_id.clone(),
                    to_room_id: to_room_id.clone(),
                };
                let this_try = Try::new(send, number);
                let way = this_try.way(&self.door);
                let (events_fail, try_fail) = (events.clone(), this_try.clone());
                let to_room_id_fail = to_room_id.clone();
                self.spawn_action(async move {
                    crate::reply_guard::run_or_reply_on_panic(
                        "rooms::forward_message",
                        async move {
                            let raw_name = super::names::room_name(&to_room).await;
                            let to_room_name = crate::text::sanitize_line(&raw_name);
                            let result = super::moderation::forward_message(
                                &client,
                                &from_room,
                                &to_room,
                                &event_id,
                                budget.as_ref(),
                                way,
                            )
                            .await;
                            let result = this_try.ended(result, &events);
                            let _ = events.send(MatrixEvent::ForwardResult {
                                to_room_id,
                                to_room_name,
                                result,
                            });
                        },
                        move || {
                            let failed = Err("Could not forward that message.".into());
                            let result = try_fail.ended(failed, &events_fail);
                            let _ = events_fail.send(MatrixEvent::ForwardResult {
                                to_room_id: to_room_id_fail,
                                to_room_name: String::new(),
                                result,
                            });
                        },
                    )
                    .await;
                });
            }
            MatrixCmd::RetryDecryption { room_id, event_id } => {
                let events = self.events.clone();
                let timeline = self.active_timeline(&room_id).await;
                match timeline {
                    Ok((timeline, _)) => {
                        let events_fail = events.clone();
                        let room_fail = room_id.clone();
                        let event_fail = event_id.clone();
                        self.spawn_lookup(async move {
                            crate::reply_guard::run_or_reply_on_panic(
                                "rooms::retry_decryption",
                                async move {
                                    let result = decrypt_again(&timeline, &event_id).await;
                                    if let Err(err) = &result {
                                        tracing::warn!(
                                            why = %logsafe::kind_any(err),
                                            "could not retry decryption"
                                        );
                                    }
                                    let _ = events.send(MatrixEvent::DecryptionRetried {
                                        room_id,
                                        event_id,
                                        result: result.map_err(|err| format!("{err:#}")),
                                    });
                                },
                                move || {
                                    let _ = events_fail.send(MatrixEvent::DecryptionRetried {
                                        room_id: room_fail,
                                        event_id: event_fail,
                                        result: Err("Could not retry decryption.".to_owned()),
                                    });
                                },
                            )
                            .await;
                        });
                    }
                    Err(err) => {
                        let _ = events.send(MatrixEvent::DecryptionRetried {
                            room_id,
                            event_id,
                            result: Err(format!("{err:#}")),
                        });
                    }
                }
            }
            MatrixCmd::FetchSource {
                request,
                room_id,
                item,
            } => {
                let events = self.events.clone();
                let room = self.room(&room_id).ok();
                let ignored = self.ignored.clone();
                match self.active_timeline(&room_id).await {
                    Ok((timeline, _)) => {
                        let events_fail = events.clone();
                        self.spawn_lookup(async move {
                            crate::reply_guard::run_or_reply_on_panic(
                                "rooms::fetch_source",
                                async move {
                                    let result = super::source::fetch(
                                        &timeline,
                                        room.as_ref(),
                                        &ignored,
                                        &item,
                                    )
                                    .await
                                    .map(Box::new);
                                    let _ = events.send(MatrixEvent::Source { request, result });
                                },
                                move || {
                                    let _ = events_fail.send(MatrixEvent::Source {
                                        request,
                                        result: Err("Could not load message source.".to_owned()),
                                    });
                                },
                            )
                            .await;
                        });
                    }
                    Err(err) => {
                        let _ = events.send(MatrixEvent::Source {
                            request,
                            result: Err(format!("{err:#}")),
                        });
                    }
                }
            }
            MatrixCmd::FetchEditHistory {
                request,
                room_id,
                item,
            } => {
                if let Some(task) = self.edit_history.take() {
                    task.abort();
                }
                let events = self.events.clone();
                let room = self.room(&room_id).ok();
                match self.active_timeline(&room_id).await {
                    Ok((timeline, _)) => {
                        self.edit_history = Some(rt::spawn(run_guarded_edit_history(
                            request,
                            events,
                            move || async move {
                                super::source::fetch_edit_history(&timeline, room.as_ref(), &item)
                                    .await
                            },
                        )));
                    }
                    Err(_) => {
                        let _ = events.send(MatrixEvent::EditHistory {
                            request,
                            result: Err("This room is not open".to_owned()),
                        });
                    }
                }
            }
            MatrixCmd::EventByTimestamp {
                request,
                room_id,
                ts_ms,
            } => {
                let events = self.events.clone();
                let room = self.room(&room_id).ok();
                let Some(room) = room.filter(|r| r.state() == matrix_sdk::RoomState::Joined) else {
                    let _ = events.send(MatrixEvent::DateEvent {
                        request,
                        room_id,
                        result: Err(super::DateJumpError::Failed),
                    });
                    return;
                };
                let Some(ts) = matrix_sdk::ruma::UInt::new(ts_ms) else {
                    let _ = events.send(MatrixEvent::DateEvent {
                        request,
                        room_id,
                        result: Err(super::DateJumpError::Failed),
                    });
                    return;
                };
                let client = self.client.clone();
                let rid = room.room_id().to_owned();
                let req =
                    matrix_sdk::ruma::api::client::room::get_event_by_timestamp::v1::Request::since(
                        rid,
                        matrix_sdk::ruma::MilliSecondsSinceUnixEpoch(ts),
                    );
                self.spawn_lookup(run_guarded_date_lookup(
                    request,
                    room_id,
                    events,
                    move || async move {
                        use matrix_sdk::ruma::api::error::ErrorKind;
                        let deadline = Instant::now() + DATE_LOOKUP_TIMEOUT;
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        match rt::timeout(remaining, client.send(req)).await {
                            Ok(Ok(resp)) => Ok(resp.event_id.to_string()),
                            Ok(Err(err)) if is_timestamp_unsupported_http(&err) => {
                                event_by_timestamp_messages_fallback(&room, ts_ms, deadline).await
                            }
                            Ok(Err(err))
                                if matches!(
                                    err.client_api_error_kind(),
                                    Some(ErrorKind::NotFound)
                                ) =>
                            {
                                Err(super::DateJumpError::NotFound)
                            }
                            Ok(Err(err)) => {
                                tracing::warn!(
                                    why = %logsafe::kind(&err),
                                    "could not look up event by timestamp"
                                );
                                Err(super::DateJumpError::Failed)
                            }
                            Err(_) => {
                                tracing::warn!(
                                    why = %logsafe::TIMED_OUT,
                                    "could not look up event by timestamp"
                                );
                                Err(super::DateJumpError::Failed)
                            }
                        }
                    },
                ));
            }
            MatrixCmd::Typing { room_id, typing } => {
                if let Ok(room) = self.room(&room_id) {
                    self.spawn_lookup(async move {
                        if let Err(err) = room.typing_notice(typing).await {
                            tracing::debug!(why = %logsafe::kind(&err), "could not send typing notice");
                        }
                    });
                }
            }
            MatrixCmd::MarkRead { room_id, public } => {
                let receipt = receipt_type(public);
                let thread = self
                    .thread
                    .as_deref()
                    .map(|root| threads::key(&room_id, Some(root)));
                if self
                    .room(&room_id)
                    .is_ok_and(|room| is_joined(&room, &self.left))
                    && let Ok(timeline) = self.timeline(&room_id).await
                {
                    // A thread that was read is remembered here as well (see
                    // `ReadMarks`): what its newest reply is now, in the order of the
                    // requests, and only once the receipt went through.
                    let mark = match thread {
                        Some(key) => Some((
                            key,
                            self.read_marks.ticket(),
                            threads::newest_reply(&timeline).await,
                        )),
                        None => None,
                    };
                    let marks = self.read_marks.clone();
                    let flags = self.unread_flags.clone();
                    let left = self.left.clone();
                    let read_here = self.read_here.clone();
                    let root = self.thread.clone();
                    self.spawn_action(async move {
                        if !is_joined(timeline.room(), &left) {
                            return;
                        }
                        let Some((key, ticket, newest)) = mark else {
                            // The room itself: the read marker follows the receipt.
                            let read =
                                mark_room_read(&timeline, receipt, &flags, &left, &read_here);
                            if let Err(err) = read.await {
                                tracing::debug!(why = %logsafe::kind_any(&err), "could not mark the room as read");
                            }
                            return;
                        };
                        note_read(&timeline, root.as_deref(), &read_here).await;
                        match timeline.mark_as_read(receipt).await {
                            // Also when nothing had to be sent: it was read already.
                            Ok(_) => {
                                if !newest.is_empty() {
                                    marks.set(key, ticket, newest);
                                }
                            }
                            Err(err) => {
                                tracing::debug!(why = %logsafe::kind(&err), "could not send read receipt")
                            }
                        }
                    });
                }
            }
            MatrixCmd::SetUnread { room_id, unread } => match self.room(&room_id) {
                Ok(room) => {
                    if is_joined(&room, &self.left) {
                        self.unread_flags.set(room, unread);
                    }
                }
                Err(err) => self.fail("Could not mark the room", err),
            },
            MatrixCmd::MarkRoomsRead { room_ids, public } => {
                let receipt = receipt_type(public);
                // Timelines that are open anyway are used; the others are opened for
                // the moment only, so they do not push the recently used ones out.
                let rooms: Vec<(Room, Option<Arc<Timeline>>)> = room_ids
                    .iter()
                    .filter_map(|room_id| {
                        let room = self.room(room_id).ok()?;
                        let open = self
                            .cache
                            .iter()
                            .find(|cached| cached.key == *room_id)
                            .map(|cached| cached.timeline.clone());
                        Some((room, open))
                    })
                    .collect();
                let flags = self.unread_flags.clone();
                let left = self.left.clone();
                let read_here = self.read_here.clone();
                self.spawn("Could not mark everything as read", async move {
                    let mut failed = 0;
                    for (room, open) in rooms {
                        if !is_joined(&room, &left) {
                            continue;
                        }
                        let done = async {
                            #[cfg_attr(
                                target_family = "wasm",
                                expect(
                                    clippy::arc_with_non_send_sync,
                                    reason = "the browser runs on one thread; the SDK's timeline holds JS handles that are not Send, while natively the Arc is shared between tasks"
                                )
                            )]
                            let timeline = match open {
                                Some(timeline) => timeline,
                                None => Arc::new(room_timeline(&room).await?),
                            };
                            mark_room_read(&timeline, receipt.clone(), &flags, &left, &read_here)
                                .await
                        };
                        if let Err(err) = done.await {
                            tracing::debug!(why = %logsafe::kind_any(&err), "could not mark a room as read");
                            failed += 1;
                        }
                    }
                    if failed > 0 {
                        bail!("{failed} rooms could not be marked");
                    }
                    Ok(())
                });
            }
            // Accepting an invitation.
            MatrixCmd::Join { room_id } => match self.room(&room_id) {
                Ok(room) => {
                    let left = self.left.clone();
                    let direct = self.direct_chats.clone();
                    let events = self.events.clone();
                    self.spawn("Could not join", async move {
                        let join = super::invite::join(&room, &direct);
                        let joined = rt::timeout(super::manage::TASK_BUDGET, join);
                        let late = match joined.await {
                            Ok(Err(not)) => {
                                let told = not.first("join").could_not();
                                let _ = events.send(MatrixEvent::ActionFailed(told));
                                return Ok(());
                            }
                            Ok(Ok(Err(err))) if logsafe::kind(&err).timed_out() => true,
                            Ok(Ok(joined)) => {
                                joined.sdk()?;
                                false
                            }
                            Err(_) => true,
                        };
                        if late && room.state() != matrix_sdk::RoomState::Joined {
                            let told = super::requests::unsure("you joined the room");
                            let _ = events.send(MatrixEvent::ActionFailed(told));
                            return Ok(());
                        }
                        // In it: no longer a room that was left. Only now: until the join
                        // went through, one left here stays as gone as it was.
                        left.clear(room.room_id());
                        Ok(())
                    });
                }
                Err(err) => self.fail("Could not join", err),
            },
            MatrixCmd::FetchAvatar { url } => self.media.fetch_avatar(url),
            MatrixCmd::FetchEmotePicture { url } => self.media.fetch_emote(url),
            MatrixCmd::FetchAnimation {
                key,
                media,
                size,
                viewer,
                job,
            } => self.media.fetch_animation(key, *media, size, viewer, job),
            MatrixCmd::FetchBrowserAnim {
                key,
                media,
                size,
                max_bytes,
            } => self.media.fetch_browser_anim(key, *media, size, max_bytes),
            MatrixCmd::LinkPreview { url } => self.previews.fetch(url),
            MatrixCmd::FetchImage {
                key,
                media,
                size,
                full,
                max_pixels,
            } => self.media.fetch(key, *media, size, full, max_pixels),
            MatrixCmd::SaveFile {
                file,
                to,
                open,
                max_bytes,
            } => self.media.save(file, to, open, max_bytes),
            MatrixCmd::FetchAudio { id, file, dir } => self.media.fetch_audio(id, file, dir),
            MatrixCmd::CancelAudio => self.media.cancel_audio(),
            MatrixCmd::FetchVideo {
                id,
                file,
                max_bytes,
            } => self.media.fetch_video(id, file, max_bytes),
            MatrixCmd::CancelVideo => self.media.cancel_video(),
            MatrixCmd::FetchSpeech { id, file, dir } => self.media.fetch_speech(id, file, dir),
            MatrixCmd::CancelSpeech { id } => self.media.cancel_speech(id),
            MatrixCmd::OpenThread {
                room_id,
                root,
                generation,
            } => {
                let open = MatrixCmd::OpenRoom {
                    room_id,
                    generation,
                };
                self.thread = Some(root);
                Box::pin(self.handle_in_session(open)).await;
                self.thread = None;
            }
            MatrixCmd::InThread { root, command } => {
                self.thread = Some(root);
                Box::pin(self.handle_in_session(*command)).await;
                self.thread = None;
            }
            MatrixCmd::FetchMembers { room_id } => {
                let Ok(room) = self.room(&room_id) else {
                    return;
                };
                if room.state() != matrix_sdk::RoomState::Joined {
                    return;
                }
                while self.member_fetches.try_join_next().is_some() {}
                let (events, door) = (self.events.clone(), self.door.clone());
                self.member_fetches.spawn(async move {
                    if let Some(event) = load_room_members(room, room_id, &door).await {
                        let _ = events.send(event);
                    }
                });
            }
            MatrixCmd::SaveDraft {
                room_id,
                text,
                below_stored,
                tell,
            } => {
                // Awaited here, not in a task of its own: drafts reach the store in
                // the order they were written, and the one the UI sends right before
                // `Shutdown` is on disk before the session loop gets to see that.
                // A failure is told: the UI still has the text, and tries again.
                let saved = match self.room(&room_id) {
                    Ok(room) => {
                        let thread = self.thread.as_deref();
                        let drafts = &mut self.stored_drafts;
                        Box::pin(drafts.save(&room, thread, text, below_stored)).await
                    }
                    Err(err) => Err(err),
                };
                // What it went below, if the UI does not know that yet: it could not be
                // read as the room was opened, or its answer is still on the way.
                if let Some(text) = self.stored_drafts.to_tell(&room_id, self.thread.as_deref()) {
                    let _ = self.events.send(MatrixEvent::Draft {
                        room_id: room_id.clone(),
                        thread: self.thread.clone(),
                        text,
                    });
                }
                let thread = self.thread.clone();
                match saved {
                    Ok(()) if tell => {
                        let _ = self
                            .events
                            .send(MatrixEvent::DraftSaved { room_id, thread });
                    }
                    Ok(()) => {}
                    Err(err) => {
                        tracing::warn!(why = %logsafe::kind_any(&err), "could not save the draft");
                        let _ = self
                            .events
                            .send(MatrixEvent::DraftNotSaved { room_id, thread });
                    }
                }
            }
            MatrixCmd::ForgetDrafts { room_id, threads } => {
                // Told again, should the room come back.
                self.stored_drafts.forget_room(&room_id);
                // The list can lose a room for a moment; its drafts stay then.
                let still_in = self.room(&room_id).is_ok_and(|room| {
                    matches!(
                        room.state(),
                        matrix_sdk::RoomState::Joined
                            | matrix_sdk::RoomState::Invited
                            | matrix_sdk::RoomState::Knocked
                    )
                });
                if !still_in
                    && let Err(err) =
                        drafts::forget(&self.client, &self.stored_drafts.listed, &room_id, &threads)
                            .await
                {
                    tracing::warn!(why = %logsafe::kind_any(&err), "could not remove the drafts of a room");
                }
            }
            command => command.has_no_arm(),
        }
    }

    /// Asks for a page of the room's threads in the background, in place of a request
    /// that may still be running (its answer would be dropped as stale anyway).
    fn list_threads(&mut self, room_id: String, from: Option<String>, mine: bool, generation: u64) {
        if let Some(task) = self.thread_lister.take() {
            task.abort();
        }
        let events = self.events.clone();
        let room = match self.room(&room_id) {
            Ok(room) if room.state() == matrix_sdk::RoomState::Joined => room,
            _ => {
                let _ = events.send(MatrixEvent::ThreadsFailed {
                    room_id,
                    generation,
                });
                return;
            }
        };
        let read = self.read_marks.clone();
        let ignored = self.ignored.borrow().clone();
        self.thread_lister = Some(rt::spawn(run_guarded_list_threads(
            room_id,
            generation,
            events,
            move || async move { threads::list(&room, from, mine, &read, &ignored).await },
        )));
    }

    /// Reactions, deletions, and trying again or discarding what could not be sent;
    /// called from `handle` on the heap (see there).
    async fn handle_change(&mut self, command: MatrixCmd) {
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "only called from handle for reactions, deletions, retries and discards"
        )]
        match command {
            MatrixCmd::ToggleReaction {
                room_id,
                item,
                key,
                shortcode,
            } => {
                let extra = shortcode
                    .as_deref()
                    .and_then(super::emotes::reaction_shortcode);
                let timeline = match self.active_timeline(&room_id).await {
                    Ok((timeline, _)) => timeline,
                    Err(err) => return self.fail("Could not react", err),
                };
                // Taking a reaction back is not queued: it is sent at once, and on a
                // failure the SDK puts it back. The toast says which it was.
                let target = item_id(&item);
                let ours = match &target {
                    Ok(target) => our_reaction(&timeline, target, &key).await,
                    Err(_) => None,
                };
                let what = match ours {
                    Some(_) => "Could not remove the reaction",
                    None => "Could not react",
                };
                let (outbox, left) = (self.outbox.clone(), self.left.clone());
                let door = self.door.clone();
                self.spawn(what, async move {
                    // (It is not given up halfway: the SDK would not put it back then.)
                    if ours == Some(false) {
                        door.check_live(timeline.room())
                            .map_err(|blocked| anyhow!(blocked))?;
                    } else if ours.is_none() {
                        would_go(timeline.room(), &left, &outbox)?;
                    }
                    timeline
                        .toggle_reaction_with_extra_content(&target?, &key, extra)
                        .await
                        .sdk()?;
                    if ours == Some(true) {
                        // Taking back a reaction that failed aborts it, which only wakes
                        // the room's queue: after a failure taken as passing it is
                        // stopped, and what was held up behind it would wait for its pause.
                        tried(&outbox, timeline.room());
                    }
                    Ok(())
                });
            }
            MatrixCmd::Redact {
                room_id,
                item,
                reason,
            } => {
                let cache = self.pinned_cache.clone();
                let (outbox, left) = (self.outbox.clone(), self.left.clone());
                let rid = room_id.clone();
                let clean_reason = reason
                    .as_deref()
                    .map(crate::text::sanitize)
                    .filter(|s| !crate::text::is_blank(s));
                self.with_active_timeline(
                    &room_id,
                    "Could not delete",
                    move |timeline| async move {
                        let target = item_id(&item)?;
                        // The deletion of what is at the server goes through the queue. (What never
                        // went is just taken out.)
                        if matches!(item, ItemRef::Event(_)) {
                            would_go(timeline.room(), &left, &outbox)?;
                        }
                        let failed = matches!(item, ItemRef::Transaction(_))
                            && find_event(&timeline, &target).await.is_some_and(|event| {
                                matches!(
                                    event.send_state(),
                                    Some(EventSendState::SendingFailed { .. })
                                )
                            });
                        timeline
                            .redact(&target, clean_reason.as_deref())
                            .await
                            .sdk()?;
                        if failed {
                            // A message that failed with an error taken as passing left the
                            // room's queue stopped: aborting it only wakes the queue, and what
                            // was held up behind it would wait for its pause.
                            tried(&outbox, timeline.room());
                        }
                        if let ItemRef::Event(id) = item {
                            lock_or_recover(&cache).invalidate_room_event(&rid, &id);
                        }
                        Ok(())
                    },
                )
                .await;
            }
            MatrixCmd::Retry { room_id, item } => {
                let (outbox, left) = (self.outbox.clone(), self.left.clone());
                self.with_active_timeline(
                    &room_id,
                    "Could not retry",
                    move |timeline| async move {
                        let wanted = item_id(&item)?;
                        would_go(timeline.room(), &left, &outbox)?;
                        let mut waits = false;
                        for target in failed_parts(&timeline, &wanted, true).await {
                            waits |= timeline.retry_send(&wanted, target).await.sdk()?;
                        }
                        if !waits {
                            bail!(NOTHING_WAITS);
                        }
                        // The SDK stops a room's queue after a failure it takes as
                        // passing, such as a network error (matrix-sdk 0.21.0; not after
                        // the others): nothing would be tried before its pause is over.
                        tried(&outbox, timeline.room());
                        Ok(())
                    },
                )
                .await;
            }
            MatrixCmd::Discard { room_id, item } => {
                let outbox = self.outbox.clone();
                self.with_active_timeline(
                    &room_id,
                    "Could not discard",
                    move |timeline| async move {
                        let wanted = item_id(&item)?;
                        let mut dropped = false;
                        for target in failed_parts(&timeline, &wanted, false).await {
                            dropped |= timeline.abort_send(&wanted, target).await.sdk()?;
                        }
                        if !dropped {
                            bail!(NOTHING_WAITS);
                        }
                        // Aborting only wakes the room's queue: after a failure taken as
                        // passing it is stopped, and what waits behind would wait for its pause.
                        tried(&outbox, timeline.room());
                        Ok(())
                    },
                )
                .await;
            }
            command => command.has_no_arm(),
        }
    }

    /// Files, through the send queue or (the browser's big ones) in slices; called from
    /// `handle` on the heap (see there).
    async fn handle_files(&mut self, command: MatrixCmd) {
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "only called from handle for files"
        )]
        match command {
            MatrixCmd::SendFiles {
                send,
                room_id,
                files,
                caption,
                reply_to,
                metadata,
                noted,
            } => {
                // Files that waited their turn: their notes go as they go on, or are
                // refused.
                let noted = (!noted.is_empty()).then(|| self.big_uploads.sent_notes(noted));
                let sent = super::upload::Sent {
                    send,
                    files,
                    metadata,
                    caption,
                    thread: self.thread.clone(),
                    reply_to,
                    noted,
                };
                self.send_files(&room_id, sent).await;
            }
            MatrixCmd::TakeFileOut { send, at } => {
                self.uploads.take_out(send, at, &self.lanes).await;
            }
            MatrixCmd::BigUpload(BigUploadCmd::Start {
                upload,
                attempt,
                room_id,
                file,
                caption,
                reply_to,
                metadata,
            }) => match self.timeline(&room_id).await {
                Ok(timeline) => {
                    let start = super::big_upload::Started {
                        upload,
                        attempt,
                        file,
                        caption,
                        thread: self.thread.clone(),
                        reply_to,
                        metadata,
                    };
                    let lanes = self.lanes.clone();
                    let door = self.door.clone();
                    self.big_uploads.start(start, timeline, lanes, door).await;
                }
                Err(err) => {
                    tracing::warn!(why = %logsafe::kind_any(&err), "no timeline for a big upload");
                    self.big_uploads.refuse(
                        upload,
                        attempt,
                        "the room's messages could not be opened",
                    );
                }
            },
            MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload }) => {
                self.big_uploads.cancel(upload, &self.lanes).await;
            }
            MatrixCmd::BigUpload(BigUploadCmd::Waiting { room_id, files }) => {
                self.big_uploads.note_waiting(&room_id, files).await;
            }
            MatrixCmd::BigUpload(BigUploadCmd::Forget { uploads }) => {
                self.big_uploads.forget_waiting(&uploads).await;
            }
            MatrixCmd::BigUpload(BigUploadCmd::Told) => self.big_uploads.told().await,
            MatrixCmd::BigUpload(BigUploadCmd::Keep { uploads }) => {
                self.big_uploads.keep(&uploads).await;
            }
            command => command.has_no_arm(),
        }
    }

    async fn handle_poll_or_sticker(&mut self, command: MatrixCmd) {
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "only called from handle for poll and sticker commands"
        )]
        match command {
            MatrixCmd::SendSticker {
                room_id,
                name,
                url,
                dimensions,
                size,
                mime,
            } => {
                let sticker = sticker_content(&name, url, dimensions, size, mime);
                self.send_sticker(&room_id, sticker);
            }
            MatrixCmd::SendPoll {
                room_id,
                question,
                answers,
                disclosed,
                max_selections,
            } => {
                let poll = poll_start_block(&question, &answers, disclosed, max_selections);
                self.start_poll(&room_id, poll);
            }
            MatrixCmd::EditPoll {
                room_id,
                item,
                question,
                answers,
                disclosed,
                max_selections,
            } => {
                let new = poll_start_block(&question, &answers, disclosed, max_selections);
                self.edit_poll(&room_id, item, new);
            }
            MatrixCmd::VotePoll {
                room_id,
                poll_event_id,
                answers,
            } => {
                self.vote(&room_id, &poll_event_id, answers);
            }
            MatrixCmd::EndPoll {
                room_id,
                poll_event_id,
                number,
            } => {
                let before = self.all_queued_so_far(&room_id);
                let ended = self.ended_polls.clone();
                let send = DirectSend::PollEnd {
                    room_id: room_id.clone(),
                    poll_event_id: poll_event_id.clone(),
                };
                let this_try = Try::new(send, number);
                let way = this_try.way(&self.door);
                let events = self.events.clone();
                self.with_active_timeline(
                    &room_id,
                    "Could not end poll",
                    move |timeline| async move {
                        let poll_id = EventId::parse(&poll_event_id)
                            .map_err(|_| anyhow!("invalid poll event id"))?;
                        let end = polls::end(&timeline, &poll_id, before, way).await;
                        match this_try.ended(end, &events) {
                            Ok(()) => ended.add(poll_event_id),
                            // (Not as an error of this, which would be "could not" for all.)
                            Err(text) => {
                                let _ = events.send(MatrixEvent::ActionFailed(text));
                            }
                        }
                        Ok(())
                    },
                )
                .await;
            }
            command => command.has_no_arm(),
        }
    }
}

/// Tries once more to read a message that could not be decrypted: fetches its key
/// from the key backup (if this device can use the backup) and has the SDK decrypt
/// again.
///
/// The SDK asks the user's other devices for a missing key by itself, once per
/// session; matrix-sdk 0.21.0 offers no way to ask them again.
async fn decrypt_again(timeline: &Timeline, event_id: &str) -> Result<super::Retried> {
    use matrix_sdk_ui::timeline::EncryptedMessage;

    use super::Retried;
    let event_id = EventId::parse(event_id).map_err(|_| anyhow!("invalid event id"))?;
    let Some(found) = timeline.item_by_event_id(&event_id).await else {
        return Err(anyhow!("this message is no longer loaded"));
    };
    let session_id = match found.content().as_unable_to_decrypt() {
        // Readable by now.
        None => return Ok(Retried::Decrypted),
        Some(EncryptedMessage::MegolmV1AesSha2 { session_id, .. }) => session_id.clone(),
        Some(_) => return Err(anyhow!("this kind of encryption is not supported")),
    };
    let room = timeline.room();
    let backups = room.client().encryption().backups();
    // `Ok(false)`: this device has no access to a backup. An error is usual too: the
    // backup does not have this key.
    if let Err(err) = backups.download_room_key(room.room_id(), &session_id).await {
        tracing::debug!(why = %logsafe::kind(&err), "no key from the backup");
    }
    timeline.retry_decryption([session_id]).await;
    // The answer shows in the timeline; it takes a moment.
    for _ in 0..15 {
        rt::sleep(std::time::Duration::from_millis(200)).await;
        match timeline.item_by_event_id(&event_id).await {
            Some(now) if now.content().as_unable_to_decrypt().is_some() => {}
            Some(_) => return Ok(Retried::Decrypted),
            // Decrypted into something that is not a message of its own, or dropped
            // from what the timeline holds: not ours to call a success.
            None => return Ok(Retried::Gone),
        }
    }
    Ok(Retried::StillLocked)
}

/// The user tried something in `room` again, or took it back: what waits there need not wait for the
/// end of a pause any more.
fn tried(outbox: &Outbox, room: &Room) {
    outbox.tell(super::outbox::Input::TryAgain(room.room_id().to_owned()));
}

/// Why nothing is sent in a room that was left, or that we are not in yet.
pub(super) const NOT_IN_THIS_ROOM: &str = "you are not in this room any more";

/// What `Retry` and `Discard` say when what failed has gone out or gone since.
const NOTHING_WAITS: &str = "nothing waits to be sent here any more";

/// What of the item `wanted` could not be sent: the item itself (only with `message`),
/// our edit of it, our deletion of it, our reactions to it. Empty when the item is not
/// in the timeline.
async fn failed_parts(
    timeline: &Timeline,
    wanted: &TimelineEventItemId,
    message: bool,
) -> Vec<SendTarget> {
    let failed = |state: Option<&EventSendState>| {
        matches!(state, Some(EventSendState::SendingFailed { .. }))
    };
    let own = timeline.room().own_user_id().to_owned();
    let Some(event) = find_event(timeline, wanted).await else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    if message && failed(event.send_state()) {
        parts.push(SendTarget::Event);
    }
    if failed(event.edit_send_state()) {
        parts.push(SendTarget::Edit);
    }
    if failed(event.redaction_send_state()) {
        parts.push(SendTarget::Redaction);
    }
    for (key, senders) in event.reactions().iter() {
        if senders
            .get(&own)
            .is_some_and(|info| failed(info.send_state.as_ref()))
        {
            parts.push(SendTarget::Reaction { key: key.clone() });
        }
    }
    parts
}

/// Our reaction with `key` to the item `target`, as far as the timeline shows: `None`
/// where there is none (toggling adds one), else whether it could not be sent
/// (toggling takes it back).
async fn our_reaction(
    timeline: &Timeline,
    target: &TimelineEventItemId,
    key: &str,
) -> Option<bool> {
    let own = timeline.room().own_user_id().to_owned();
    let event = find_event(timeline, target).await?;
    let info = event.reactions().get(key)?.get(&own)?;
    Some(matches!(
        info.send_state,
        Some(EventSendState::SendingFailed { .. })
    ))
}

/// The item `id` of `timeline`, local echo or not, if it is there.
async fn find_event(timeline: &Timeline, id: &TimelineEventItemId) -> Option<EventTimelineItem> {
    timeline
        .items()
        .await
        .iter()
        .filter_map(|item| item.as_event())
        .find(|event| event.identifier() == *id)
        .cloned()
}

fn item_id(item: &ItemRef) -> Result<TimelineEventItemId> {
    Ok(match item {
        ItemRef::Event(id) => TimelineEventItemId::EventId(
            EventId::parse(id).map_err(|_| anyhow!("invalid event id"))?,
        ),
        ItemRef::Transaction(id) => {
            TimelineEventItemId::TransactionId(OwnedTransactionId::from(id.as_str()))
        }
    })
}

/// The `m.sticker` event for a sticker of a pack: the picture's address as the pack
/// gives it, the name as the text that stands for the picture, and what the pack says
/// about the file.
fn sticker_content(
    name: &str,
    url: String,
    dimensions: Option<(u32, u32)>,
    size: Option<u64>,
    mime: Option<String>,
) -> Result<matrix_sdk::ruma::events::sticker::StickerEventContent> {
    let mxc: matrix_sdk::ruma::OwnedMxcUri = url.into();
    if !mxc.is_valid() {
        bail!("invalid sticker mxc URL");
    }
    let mut info = matrix_sdk::ruma::events::room::ImageInfo::new();
    if let Some((w, h)) = dimensions {
        info.width = Some(w.into());
        info.height = Some(h.into());
    }
    if let Some(sz) = size.and_then(|s| matrix_sdk::ruma::UInt::try_from(s).ok()) {
        info.size = Some(sz);
    }
    if let Some(m) = mime {
        info.mimetype = Some(m);
    }
    let body = crate::text::sanitize_line(name);
    Ok(matrix_sdk::ruma::events::sticker::StickerEventContent::new(
        body, info, mxc,
    ))
}

fn poll_start_block(
    question: &str,
    answers: &[String],
    disclosed: bool,
    max_selections: u32,
) -> Result<(
    matrix_sdk::ruma::events::poll::unstable_start::UnstablePollStartContentBlock,
    String,
)> {
    use matrix_sdk::ruma::events::poll::start::PollKind;
    use matrix_sdk::ruma::events::poll::unstable_start::{
        UnstablePollAnswer, UnstablePollAnswers, UnstablePollStartContentBlock,
    };

    let clean_question = crate::text::sanitize_line(question.trim());
    if clean_question.is_empty() {
        bail!("poll question cannot be empty");
    }
    let clean_answers: Vec<String> = answers
        .iter()
        .map(|s| crate::text::sanitize_line(s.trim()))
        .filter(|s| !s.is_empty())
        .collect();
    if clean_answers.len() < 2 {
        bail!("a poll needs at least two answers");
    }
    if clean_answers.len() > 20 {
        bail!("a poll can have at most 20 answers");
    }
    let cap = max_selections.clamp(1, clean_answers.len() as u32);
    let poll_answers: Vec<UnstablePollAnswer> = clean_answers
        .iter()
        .enumerate()
        .map(|(i, text)| UnstablePollAnswer::new(format!("a{}", i + 1), text.clone()))
        .collect();
    let wrapped = UnstablePollAnswers::try_from(poll_answers)
        .map_err(|err| anyhow!("invalid poll answers: {err}"))?;
    let mut block = UnstablePollStartContentBlock::new(clean_question.clone(), wrapped);
    block.kind = if disclosed {
        PollKind::Disclosed
    } else {
        PollKind::Undisclosed
    };
    block.max_selections = cap.into();
    let lines = clean_answers
        .iter()
        .enumerate()
        .map(|(i, ans)| format!("{}. {ans}", i + 1))
        .collect::<Vec<_>>()
        .join("\n");
    Ok((block, format!("{clean_question}\n{lines}")))
}

async fn end_poll_fallback(timeline: &Timeline, poll_id: &EventId) -> String {
    let items = timeline.items().await;
    for item in items.iter() {
        let Some(event) = item.as_event() else {
            continue;
        };
        if event.event_id() != Some(poll_id) {
            continue;
        }
        if let TimelineItemContent::MsgLike(msg) = event.content()
            && let MsgLikeKind::Poll(poll) = &msg.kind
        {
            let results = poll.results();
            let counts: Vec<(&str, usize)> = results
                .answers
                .iter()
                .map(|a| {
                    let c = results.votes.get(&a.id).map_or(0, Vec::len);
                    (a.text.as_str(), c)
                })
                .collect();
            let top = counts.iter().map(|(_, c)| *c).max().unwrap_or(0);
            if top == 0 {
                return "The poll has ended with no votes.".to_owned();
            }
            let winners: Vec<&str> = counts
                .into_iter()
                .filter(|(_, c)| *c == top)
                .map(|(t, _)| t)
                .collect();
            return match winners.as_slice() {
                [one] => format!("Poll ended. Top answer: {one}"),
                many => format!("Poll ended. Top answers: {}", many.join(", ")),
            };
        }
    }
    "Poll ended.".to_owned()
}

const MAX_COMPLETION_MEMBERS: usize = 50_000;

/// How long the server gets for that. The list of a big room can take it more than half a minute, and
/// the SDK tries three times, for a minute each.
const COMPLETION_MEMBERS_WITHIN: Duration = Duration::from_secs(200);

/// Who is in the open `room`, for the completion of names. The app asks once each time a room is
/// opened, so what the write fence cuts short is asked again here.
async fn load_room_members(room: Room, room_id: String, door: &Door) -> Option<MatrixEvent> {
    let loaded = door.load_members_whenever(&room, COMPLETION_MEMBERS_WITHIN);
    if let Err(unsaid) = loaded.await {
        tracing::warn!(why = %unsaid.why(), "could not load room members");
        return None;
    }
    let raw_members = match room.members_no_sync(RoomMemberships::JOIN).await {
        Ok(members) => members,
        Err(err) => {
            tracing::warn!(why = %logsafe::kind(&err), "could not load room members");
            return None;
        }
    };
    let own = room.own_user_id().to_owned();
    let can_mention_room = room
        .power_levels()
        .await
        .is_ok_and(|pls| pls.user_can_trigger_room_notification(&own));
    let mut members: Vec<crate::complete::Member> = raw_members
        .into_iter()
        .take(MAX_COMPLETION_MEMBERS)
        .map(|member| {
            let user_id = crate::text::sanitize_line(member.user_id().as_str());
            let name = crate::text::sanitize_line(member.name());
            crate::complete::Member {
                display_name: if name.is_empty() {
                    user_id.clone()
                } else {
                    name
                },
                user_id,
            }
        })
        .collect();
    // In the order of their names: the app finds who goes by a name in them without
    // sorting them itself (a big room's thousands, on the thread that draws).
    members.sort_unstable_by(|a, b| a.display_name.cmp(&b.display_name));
    Some(MatrixEvent::RoomMembers {
        room_id,
        members,
        can_mention_room,
    })
}

pub(super) fn content(message: &Outgoing) -> Result<RoomMessageEventContent> {
    Ok(match message {
        Outgoing::Text {
            plain,
            html: None,
            mentions,
        } => apply_mentions(RoomMessageEventContent::text_plain(plain), mentions),
        Outgoing::Text {
            plain,
            html: Some(html),
            mentions,
        } => apply_mentions(RoomMessageEventContent::text_html(plain, html), mentions),
        Outgoing::Emote {
            plain,
            html: None,
            mentions,
        } => apply_mentions(RoomMessageEventContent::emote_plain(plain), mentions),
        Outgoing::Emote {
            plain,
            html: Some(html),
            mentions,
        } => apply_mentions(RoomMessageEventContent::emote_html(plain, html), mentions),
        Outgoing::Notice {
            plain,
            html: None,
            mentions,
        } => apply_mentions(RoomMessageEventContent::notice_plain(plain), mentions),
        Outgoing::Notice {
            plain,
            html: Some(html),
            mentions,
        } => apply_mentions(RoomMessageEventContent::notice_html(plain, html), mentions),
        Outgoing::Rejected(reason) => bail!("{reason}"),
    })
}

fn apply_mentions(
    mut content: RoomMessageEventContent,
    mentions: &Option<Mentions>,
) -> RoomMessageEventContent {
    if let Some(mentions) = mentions {
        content = content.add_mentions(mentions.clone());
    }
    content
}

fn content_without_relation(message: &Outgoing) -> Result<RoomMessageEventContentWithoutRelation> {
    Ok(content(message)?.into())
}

/// Builds either a room's live timeline or a thread's timeline off the worker loop.
///
/// The room's list of members is looked at beside it: what is asked for the room next knows
/// whether that is whole, and the first message need not wait for it.
async fn build_timeline(
    room: &Room,
    thread: Option<&str>,
    late_members: &super::late_members::LateMembers,
) -> Result<Arc<Timeline>> {
    // (On the heap, as the build itself is: see `room_timeline`.)
    let compared = Box::pin(late_members.compare(room));
    let build = async {
        match thread {
            Some(root) => threads::open(room, root).await,
            None => room_timeline(room).await,
        }
    };
    let ((), timeline) = tokio::join!(compared, build);
    let timeline = timeline?;
    #[cfg_attr(
        target_family = "wasm",
        expect(
            clippy::arc_with_non_send_sync,
            reason = "the browser runs on one thread; the SDK's timeline holds JS handles that are not Send, while natively the Arc is shared between tasks"
        )
    )]
    Ok(Arc::new(timeline))
}

/// The timeline of a room as the app shows it.
async fn room_timeline(room: &Room) -> Result<Timeline> {
    let build = room
        .timeline_builder()
        .with_internal_id_prefix(super::next_timeline_prefix())
        .with_focus(TimelineFocus::Live {
            // Replies in a thread are shown in the thread (see `threads`).
            hide_threaded_events: true,
        })
        .track_read_marker_and_receipts(TimelineReadReceiptTracking::MessageLikeEvents)
        .build();
    // On the heap: the SDK's build is a future of some 13 KB, which every command that
    // waits for a timeline would carry otherwise, in its own future and, in a build
    // without optimisation, again on the stack for each place in `Timelines::handle`
    // that waits (see `the_futures_of_handling_a_command_stay_small`).
    Box::pin(build)
        .await
        .sdk_context("could not open the room's messages")
}

fn receipt_type(public: bool) -> ReceiptType {
    if public {
        ReceiptType::Read
    } else {
        ReceiptType::ReadPrivate
    }
}

/// Whether the account is still joined to `room` (neither left/invited in the SDK nor
/// already marked left here while a stale sync catches up).
pub(super) fn is_joined(room: &Room, left: &super::left::LeftRooms) -> bool {
    room.state() == matrix_sdk::RoomState::Joined && !left.gone(room)
}

/// Before something is put into the send queue of `room`, or tried again there: whether it would ever
/// go out. If not, it would wait there without a word, so the user is told why instead.
fn would_go(room: &Room, left: &super::left::LeftRooms, outbox: &Outbox) -> anyhow::Result<()> {
    if !is_joined(room, left) {
        bail!(NOT_IN_THIS_ROOM);
    }
    match outbox.broken_for_good() {
        Some(why) => bail!(why),
        None => Ok(()),
    }
}

/// Remembers that what `timeline` shows, of a room or its thread `root`, was read here: the
/// receipt comes back from the server later, if it gets there at all.
async fn note_read(timeline: &Timeline, root: Option<&str>, read_here: &super::notify::ReadHere) {
    if let Some(newest) = timeline.latest_event_id().await {
        read_here.read(timeline.room().room_id(), root, newest);
    }
}

/// Marks a room as read up to its newest message: the receipt (public or private),
/// the read marker (`m.fully_read`, which only the user's own clients see: it is
/// where the "new" line of the next visit comes from) and the "marked as unread"
/// flag, which is taken back. Each is only sent if it changes something, and each
/// is tried whatever became of the others. Nothing is sent once the account is no
/// longer joined to the room (a left room answers receipts with 403).
async fn mark_room_read(
    timeline: &Timeline,
    receipt: ReceiptType,
    flags: &UnreadFlags,
    left: &super::left::LeftRooms,
    read_here: &super::notify::ReadHere,
) -> Result<()> {
    if !is_joined(timeline.room(), left) {
        return Ok(());
    }
    // In line behind a mark that is still on its way to the server.
    flags.set(timeline.room().clone(), false);
    // A timeline opened just for this (see `MarkRoomsRead`) may hold nothing yet:
    // the room list keeps a single event per room, and that one may not be a
    // message. Without a newest event the SDK sends no receipt and says nothing, so
    // fetch a page first; and if there still is none, say so rather than report a
    // room as read that the server goes on counting as unread.
    if timeline.latest_event_id().await.is_none() {
        if let Err(err) = paging::backwards(timeline, PAGE).await {
            tracing::debug!(why = %logsafe::kind(&err), "could not load messages to mark as read");
        }
        if !is_joined(timeline.room(), left) {
            return Ok(());
        }
        if timeline.latest_event_id().await.is_none() {
            // If no visible timeline item exists (e.g. a server that omits ignored events
            // from timeline pagination), fall back to the room's latest event or raw history
            // so marking as read still clears server unread counts.
            let room = timeline.room();
            if let Some(event_id) = fallback_latest_event_id(room).await {
                use matrix_sdk::ruma::events::receipt::ReceiptThread;
                if !is_joined(room, left) {
                    return Ok(());
                }
                read_here.read(room.room_id(), None, event_id.clone());
                let r = room
                    .send_single_receipt(receipt, ReceiptThread::Unthreaded, event_id.clone())
                    .await;
                if !is_joined(room, left) {
                    return Ok(());
                }
                let m = room
                    .send_single_receipt(
                        ReceiptType::FullyRead,
                        ReceiptThread::Unthreaded,
                        event_id,
                    )
                    .await;
                r.sdk()?;
                m.sdk()?;
                return Ok(());
            }
            bail!("no message to mark as read");
        }
    }
    if !is_joined(timeline.room(), left) {
        return Ok(());
    }
    note_read(timeline, None, read_here).await;
    let receipt = timeline.mark_as_read(receipt).await;
    if !is_joined(timeline.room(), left) {
        return Ok(());
    }
    let marker = timeline.mark_as_read(ReceiptType::FullyRead).await;
    receipt.sdk()?;
    marker.sdk()?;
    Ok(())
}

/// Total deadline shared between `/timestamp_to_event` and any backward `/messages` fallback.
const DATE_LOOKUP_TIMEOUT: Duration = Duration::from_secs(15);
/// Page size and maximum backward pages when falling back to `/messages` on servers without
/// Matrix v1.6 `timestamp_to_event` (e.g. Continuwuity 26.9.4).
const DATE_FALLBACK_PAGE_LIMIT: u32 = 100;
const MAX_DATE_FALLBACK_PAGES: usize = 30;

fn is_timestamp_unsupported_http(err: &matrix_sdk::HttpError) -> bool {
    use matrix_sdk::ruma::api::error::{ErrorKind, FromHttpResponseError};
    if let matrix_sdk::HttpError::Cached(inner) = err {
        return is_timestamp_unsupported_http(inner);
    }
    matches!(err.client_api_error_kind(), Some(ErrorKind::Unrecognized))
        || err.as_client_api_error().is_some_and(|api| {
            matches!(api.status_code.as_u16(), 404 | 405) && api.error_kind().is_none()
        })
        || matches!(
            err,
            matrix_sdk::HttpError::Api(boxed)
                if matches!(boxed.as_ref(), FromHttpResponseError::Deserialization(_))
        )
}

fn date_event_info(raw_json: &str) -> Option<(String, u64, bool)> {
    let val: serde_json::Value = serde_json::from_str(raw_json).ok()?;
    let event_id = val.get("event_id")?.as_str()?.to_owned();
    let ts = val.get("origin_server_ts")?.as_u64()?;
    let ty = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let is_message_like = matches!(
        ty,
        "m.room.message"
            | "m.room.encrypted"
            | "m.sticker"
            | "m.poll.start"
            | "org.matrix.msc3381.poll.start"
    );
    Some((event_id, ts, is_message_like))
}

struct DateFallbackScan {
    ts_ms: u64,
    best_msg: Option<(u64, String)>,
    best_any: Option<(u64, String)>,
}

impl DateFallbackScan {
    fn new(ts_ms: u64) -> Self {
        Self {
            ts_ms,
            best_msg: None,
            best_any: None,
        }
    }

    fn record(slot: &mut Option<(u64, String)>, ev_ts: u64, event_id: String) {
        if slot.as_ref().is_none_or(|(prev_ts, _)| ev_ts <= *prev_ts) {
            *slot = Some((ev_ts, event_id));
        }
    }

    /// Scans every event on one backward `/messages` page, tolerating out-of-order
    /// federated timestamps. Returns `true` only when a non-empty timestamped page had
    /// zero events with `origin_server_ts >= ts_ms`.
    fn scan_page<'a>(&mut self, raw_events: impl IntoIterator<Item = &'a str>) -> bool {
        let mut saw_timestamp = false;
        let mut saw_ge_ts = false;
        for raw_json in raw_events {
            let Some((event_id, ev_ts, is_message_like)) = date_event_info(raw_json) else {
                continue;
            };
            saw_timestamp = true;
            if ev_ts >= self.ts_ms {
                saw_ge_ts = true;
                if is_message_like {
                    Self::record(&mut self.best_msg, ev_ts, event_id.clone());
                }
                Self::record(&mut self.best_any, ev_ts, event_id);
            }
        }
        saw_timestamp && !saw_ge_ts
    }

    fn finish(self) -> Option<String> {
        self.best_msg.or(self.best_any).map(|(_, id)| id)
    }
}

async fn event_by_timestamp_messages_fallback(
    room: &Room,
    ts_ms: u64,
    deadline: Instant,
) -> std::result::Result<String, super::DateJumpError> {
    let mut from: Option<String> = None;
    let mut scan = DateFallbackScan::new(ts_ms);

    for _page in 0..MAX_DATE_FALLBACK_PAGES {
        if room.state() != matrix_sdk::RoomState::Joined {
            return Err(super::DateJumpError::Failed);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            tracing::warn!(
                why = %logsafe::TIMED_OUT,
                "could not look up event by timestamp via messages fallback"
            );
            return Err(super::DateJumpError::Failed);
        }
        let mut options = matrix_sdk::room::MessagesOptions::backward();
        options.limit = matrix_sdk::ruma::UInt::from(DATE_FALLBACK_PAGE_LIMIT);
        options.from = from.clone();

        let resp = match rt::timeout(remaining, room.messages(options)).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => {
                tracing::warn!(
                    why = %logsafe::kind(&err),
                    "could not look up event by timestamp via messages fallback"
                );
                return Err(super::DateJumpError::Failed);
            }
            Err(_) => {
                tracing::warn!(
                    why = %logsafe::TIMED_OUT,
                    "could not look up event by timestamp via messages fallback"
                );
                return Err(super::DateJumpError::Failed);
            }
        };

        let all_older = scan.scan_page(resp.chunk.iter().map(|event| event.raw().json().get()));
        if all_older || resp.chunk.is_empty() || resp.end.is_none() || resp.end == from {
            return scan.finish().ok_or(super::DateJumpError::NotFound);
        }
        from = resp.end;
    }

    Err(super::DateJumpError::Unsupported)
}

/// Finds the newest event id in `room` when its timeline holds no visible message items.
async fn fallback_latest_event_id(room: &Room) -> Option<matrix_sdk::ruma::OwnedEventId> {
    if room.state() != matrix_sdk::RoomState::Joined {
        return None;
    }
    if let Some(id) = std::ops::Deref::deref(room).latest_event().event_id() {
        return Some(id);
    }
    let options = matrix_sdk::room::MessagesOptions::backward();
    match room.messages(options).await {
        Ok(page) => page
            .chunk
            .iter()
            .find_map(|event| event.event_id().map(ToOwned::to_owned)),
        Err(err) => {
            tracing::debug!(why = %logsafe::kind(&err), "could not query room messages to mark as read");
            None
        }
    }
}

/// Sets and takes back "marked as unread" (`m.marked_unread` in a room's account
/// data). One request after the other, in the order they were asked for: marking a
/// room and opening it right away must not reach the server the other way round.
///
/// What the SDK knows of the flag is what the last sync said, which lags behind
/// what was sent from here a moment ago. So what was last sent is remembered for a
/// while as a second witness, and a request is only skipped when nothing speaks
/// against the room being that way already.
/// Aborts the unread-flags background task when the last [`UnreadFlags`] clone drops,
/// guaranteeing unwind cleanup even if [`UnreadFlags::stop`] was never called (`A4-1`).
struct UnreadTaskGuard(rt::AbortHandle);

impl Drop for UnreadTaskGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Clone)]
struct UnreadFlags {
    queue: UnboundedSender<(Room, bool)>,
    /// The task that sends them; stopped with the session or when the last clone drops.
    task: Arc<UnreadTaskGuard>,
}

impl UnreadFlags {
    /// For this long what we sent is remembered next to what the last sync said.
    const TRUST_SENT: std::time::Duration = std::time::Duration::from_secs(30);

    /// Ends when the last copy of the handle is dropped, or at [`Self::stop`].
    fn start(events: crate::matrix::MatrixEventTx, left: super::left::LeftRooms) -> Self {
        Self::start_within(events, left, super::requests::STEP)
    }

    /// [`Self::start`], where each request may take `budget` in all: a server that asks
    /// for minutes of patience holds up the marks behind it no longer than that.
    fn start_within(
        events: crate::matrix::MatrixEventTx,
        left: super::left::LeftRooms,
        budget: std::time::Duration,
    ) -> Self {
        use matrix_sdk::ruma::events::marked_unread::MarkedUnreadEventContent;
        let (queue, mut wanted) = tokio::sync::mpsc::unbounded_channel::<(Room, bool)>();
        let task = rt::spawn(async move {
            let mut sent: std::collections::HashMap<
                matrix_sdk::ruma::OwnedRoomId,
                (bool, crate::time::Instant),
            > = Default::default();
            let mut panics = 0usize;
            while let Some((room, unread)) = wanted.recv().await {
                let step = async {
                    if !is_joined(&room, &left) {
                        return;
                    }
                    sent.retain(|_, (_, at)| at.elapsed() < Self::TRUST_SENT);
                    let synced = room.is_marked_unread();
                    // Skipping is only to spare the server a request that changes
                    // nothing, so it needs both witnesses to agree: the last sync, and
                    // what was last sent from here if the sync may not have caught up
                    // with it. When they differ (our own request still on its way back,
                    // or another client changed the flag meanwhile) the request goes
                    // out: once too often does no harm, once too rarely leaves the room
                    // marked the wrong way.
                    let ours = sent.get(room.room_id()).map(|(ours, _)| *ours);
                    if !Self::needs_request(synced, ours, unread) {
                        return;
                    }
                    let request = room.set_account_data(MarkedUnreadEventContent::new(unread));
                    let failed = match rt::timeout(budget, request).await {
                        Ok(Ok(_)) => {
                            let at = crate::time::Instant::now();
                            sent.insert(room.room_id().to_owned(), (unread, at));
                            None
                        }
                        Ok(Err(err)) => {
                            tracing::warn!(why = %logsafe::kind(&err), "could not change the unread mark");
                            Some(err.to_string())
                        }
                        Err(_) => {
                            tracing::warn!(why = %logsafe::TIMED_OUT, "could not change the unread mark");
                            Some(super::requests::TOO_SLOW.to_owned())
                        }
                    };
                    // Only the mark itself is worth a word: taking one back is a side
                    // effect of reading, which went fine.
                    if let Some(why) = failed.filter(|_| unread) {
                        let _ = events.send(MatrixEvent::ActionFailed(format!(
                            "Could not mark the room as unread: {why}"
                        )));
                    }
                };
                if crate::reply_guard::run_guarded_step("rooms::unread_flags", &mut panics, step)
                    .await
                    == crate::reply_guard::StepOutcome::Exhausted
                {
                    break;
                }
            }
        });
        Self {
            queue,
            task: Arc::new(UnreadTaskGuard(task.abort_handle())),
        }
    }

    fn set(&self, room: Room, unread: bool) {
        let _ = self.queue.send((room, unread));
    }

    /// At the end of the session: the marks not sent yet are not sent any more.
    fn stop(&self) {
        self.task.0.abort();
    }

    /// Whether asking for `wanted` changes anything, given what the last sync said
    /// and what was last sent from here (if that is recent).
    fn needs_request(synced: bool, ours: Option<bool>, wanted: bool) -> bool {
        synced != wanted || ours.is_some_and(|ours| ours != wanted)
    }
}

fn friendly_jump_error(err: &matrix_sdk_ui::timeline::Error) -> String {
    friendly_jump_message(&format!("{err:#}"))
}

fn friendly_jump_message(msg: &str) -> String {
    // Check ignored-sender markers before 404/403: Tuwunel returns HTTP 404 with
    // `M_SENDER_IGNORED` ("You have ignored the user that sent this event"), Continuwuity
    // 26.9 HTTP 403/M_UNKNOWN with `SENDER_IGNORED` ("You have ignored this sender"), and
    // 26.11 HTTP 404/M_NOT_FOUND with only the words ("You have ignored the sender of this
    // event."). Every wording so far starts with "You have ignored".
    if msg.contains("SENDER_IGNORED") || msg.contains("You have ignored") {
        "That message is from an ignored user.".to_owned()
    } else if msg.contains("404") || msg.contains("M_NOT_FOUND") {
        "Message could not be found.".to_owned()
    } else if msg.contains("403") || msg.contains("M_FORBIDDEN") {
        "You do not have permission to view that message.".to_owned()
    } else {
        format!("Could not open the message: {msg}")
    }
}

fn countable_live_event(
    item: &TimelineItem,
    ignored: &IgnoredSet,
) -> Option<(OwnedEventId, OwnedUserId)> {
    let event = item.as_event()?;
    if event.is_own() || ignored.contains(event.sender()) {
        return None;
    }
    let TimelineItemContent::MsgLike(content) = event.content() else {
        return None;
    };
    if matches!(content.kind, MsgLikeKind::Redacted) {
        return None;
    }
    Some((event.event_id()?.to_owned(), event.sender().to_owned()))
}

/// Counts new remote messages appended to the tail of a live timeline while
/// the user is looking at a detached `/context` slice.
struct LiveTailCounter {
    items: Vector<Arc<TimelineItem>>,
    seen: HashSet<OwnedEventId>,
    counted: HashMap<OwnedEventId, OwnedUserId>,
}

impl LiveTailCounter {
    fn new(items: Vector<Arc<TimelineItem>>) -> Self {
        let seen = items
            .iter()
            .filter_map(|item| item.as_event()?.event_id().map(ToOwned::to_owned))
            .collect();
        Self {
            items,
            seen,
            counted: HashMap::new(),
        }
    }

    fn record_seen_item(seen: &mut HashSet<OwnedEventId>, item: &TimelineItem) {
        if let Some(id) = item.as_event().and_then(|event| event.event_id()) {
            seen.insert(id.to_owned());
        }
    }

    fn record_tail(&mut self, item: &TimelineItem, ignored: &IgnoredSet) {
        if let Some((id, sender)) = countable_live_event(item, ignored) {
            if self.seen.insert(id.clone()) {
                self.counted.insert(id, sender);
            }
        } else {
            Self::record_seen_item(&mut self.seen, item);
        }
    }

    fn apply_diffs(
        &mut self,
        diffs: Vec<VectorDiff<Arc<TimelineItem>>>,
        ignored: &IgnoredSet,
    ) -> Option<u32> {
        let prev = self.counted.len();
        let saw_reset = diffs
            .iter()
            .any(|diff| matches!(diff, VectorDiff::Clear | VectorDiff::Reset { .. }));
        if saw_reset {
            for diff in diffs {
                diff.apply(&mut self.items);
            }
            for item in &self.items {
                Self::record_seen_item(&mut self.seen, item);
            }
        } else {
            for diff in diffs {
                match &diff {
                    VectorDiff::PushBack { value } => self.record_tail(value, ignored),
                    VectorDiff::Append { values } => {
                        for value in values {
                            self.record_tail(value, ignored);
                        }
                    }
                    VectorDiff::Insert { index, value } => {
                        if !self
                            .items
                            .iter()
                            .skip(*index)
                            .any(|item| item.as_event().is_some())
                        {
                            self.record_tail(value, ignored);
                        } else {
                            Self::record_seen_item(&mut self.seen, value);
                        }
                    }
                    VectorDiff::PushFront { value } => {
                        Self::record_seen_item(&mut self.seen, value);
                    }
                    VectorDiff::Set { value, .. } => {
                        if let Some(id) = value.as_event().and_then(|event| event.event_id()) {
                            if self.counted.contains_key(id)
                                && countable_live_event(value, ignored).is_none()
                            {
                                self.counted.remove(id);
                            }
                            self.seen.insert(id.to_owned());
                        }
                    }
                    VectorDiff::PopFront
                    | VectorDiff::PopBack
                    | VectorDiff::Remove { .. }
                    | VectorDiff::Truncate { .. }
                    | VectorDiff::Clear
                    | VectorDiff::Reset { .. } => {}
                }
                diff.apply(&mut self.items);
            }
        }
        (self.counted.len() != prev).then_some(self.counted.len() as u32)
    }

    fn recheck_ignored(&mut self, ignored: &IgnoredSet) -> Option<u32> {
        let prev = self.counted.len();
        self.counted.retain(|_, sender| !ignored.contains(sender));
        (self.counted.len() != prev).then_some(self.counted.len() as u32)
    }
}

#[allow(clippy::too_many_arguments)]
async fn prepare_messages(
    room: &Room,
    items: &Vector<Arc<TimelineItem>>,
    own: &UserId,
    ignored: &watch::Receiver<IgnoredSet>,
    own_room_names: &super::people::OwnRoomNames,
    bridge: &super::bridge::RoomBridge,
    bridges: &super::bridge::BridgeStates,
    readers: &mut super::receipts::Names,
    dedup: &mut super::convert::EventDedup,
    reuse: &mut super::convert::Reuse,
    requests: &mut super::asked::Requests,
) -> Vec<crate::model::Message> {
    // The set is taken out of the channel first: holding the borrow over a conversion of
    // the whole room would hold the channel's lock, and a change of the list would wait.
    let ignored = IgnoredSet::clone(&ignored.borrow());
    let mut messages = reuse.convert(items, own, &ignored);
    super::bridge::clear_known_bridge_shields(room, &mut messages, items, bridge, bridges).await;
    mark_held(&mut messages);
    let own_name = super::people::room_own_display_name(room, own_room_names).await;
    super::convert::apply_own_display_name(&mut messages, own_name.as_deref());
    readers
        .annotate(room, &mut messages, items, own, &ignored)
        .await;
    dedup.dedup(&mut messages);
    requests.annotate(room, items, &mut messages);
    // Namesakes the SDK does not know of, among what is loaded.
    crate::model::mark_namesakes(&mut messages);
    as_written::in_order(&mut messages, items);
    messages
}

/// Marks our messages still on their way as held up when something in the room could
/// not be sent: a failure blocks the room's send queue (one the server refused) or
/// stops it (one taken as passing), so nothing after it goes out until it is tried
/// again or discarded. Done on the whole list after [`Reuse`](super::convert::Reuse):
/// whether a message is held depends on other items, and a message `Reuse` hands back
/// unchanged must still follow them. Only what is loaded is seen.
///
/// The same goes for our changes to messages: those on their way wait only if something failed.
fn mark_held(messages: &mut [crate::model::Message]) {
    let blocked = messages.iter().any(crate::model::Message::failed_any);
    for message in messages {
        message.held = blocked && message.own && message.state == crate::model::SendState::Sending;
        if !blocked {
            message.waits = crate::model::ChangesWaiting::default();
        }
    }
}

/// Whether an opened thread timeline needs its first backwards page loaded: the SDK's
/// `ThreadEventCache` starts empty (or with only live replies synced since it was made)
/// until a backwards page loads `/relations` and the root event.
fn thread_needs_page(items: &Vector<Arc<TimelineItem>>, root: &str) -> bool {
    thread_page_needed(
        items.iter().filter_map(|item| {
            item.as_event()
                .map(|event| event.event_id().map(|id| id.as_str()))
        }),
        root,
        usize::from(PAGE),
    )
}

fn thread_page_needed<'a>(
    event_ids: impl IntoIterator<Item = Option<&'a str>>,
    root: &str,
    page: usize,
) -> bool {
    let mut events = 0usize;
    for id in event_ids {
        if id == Some(root) {
            return false;
        }
        events += 1;
        if events >= page {
            return false;
        }
    }
    true
}

/// Whether the oldest message of a live timeline (`thread`: of that thread) is loaded.
fn start_loaded(items: &Vector<Arc<TimelineItem>>, thread: Option<&str>) -> bool {
    match thread {
        // A thread's timeline has no start marker. Its first message is the last thing
        // loaded, when there is nothing older left.
        Some(root) => items
            .iter()
            .filter_map(|item| item.as_event()?.event_id())
            .any(|id| id == root),
        None => items.iter().any(|item| item.is_timeline_start()),
    }
}

/// Loads a page of older messages of `timeline`, a live one if `live`: whether the start
/// was reached.
///
/// A live timeline shows only the last 20 items of what comes into it while it is empty
/// (after a clear, or while its first page waits for the server), and a page that ends at
/// the start shows no more of them (matrix-sdk-ui 0.21.0; its skip count is for live
/// timelines only). Asked once more, one that still hides some shows the next of them and
/// says it is not at the start, so the UI pages on; one that hides none says the start
/// again, from what the event cache knows, without asking the server. A page of one that
/// was empty is asked once more after an error too: what came in meanwhile may be hidden
/// the same way, and the UI, told the start for the error, would not ask for it.
///
/// Stops at once (reporting the start) if the account is no longer joined to the room:
/// paginating a left or forgotten room gets 403 Forbidden from servers such as Tuwunel.
async fn page_back(
    timeline: &Timeline,
    live: bool,
    left: &super::left::LeftRooms,
) -> Result<bool, PageError> {
    if !is_joined(timeline.room(), left) {
        return Ok(true);
    }
    let was_empty = live && timeline.items().await.is_empty();
    let answer = match paging::backwards(timeline, PAGE).await {
        Err(err) if was_empty => {
            if !is_joined(timeline.room(), left) {
                return Ok(true);
            }
            tracing::debug!(why = %logsafe::kind(&err), "the first page failed, asked once more");
            paging::backwards(timeline, PAGE).await
        }
        answer => answer,
    };
    // The start, said of a live timeline, is asked once more, also after a retry: what
    // came in meanwhile can still be hidden.
    match answer {
        Ok(true) if live => {
            if !is_joined(timeline.room(), left) {
                return Ok(true);
            }
            paging::backwards(timeline, PAGE).await
        }
        answer => answer,
    }
}

/// What the UI is told of a page of newer messages of a detached slice, and what the
/// slice's end flag becomes (`None`: as it was). A failure is not the end: it used to be,
/// and the slice then stayed short of the newer messages until it was opened again.
fn forward_answer(generation: u64, page: Result<bool, PageError>) -> (MatrixEvent, Option<bool>) {
    match page {
        Ok(reached_end) => (
            MatrixEvent::PaginatedForwards {
                generation,
                reached_end,
            },
            Some(reached_end),
        ),
        Err(err) => {
            tracing::warn!(why = %logsafe::kind(&err), "could not load newer messages");
            (
                MatrixEvent::PaginateFailed {
                    generation,
                    newer: true,
                },
                None,
            )
        }
    }
}

/// Coalescing timer and reset flags for timeline diffs inside [`forward`].
#[derive(Default)]
struct TimelineDue {
    last_emit: Option<Instant>,
    at: Option<Instant>,
    saw_clear: bool,
    had_start: bool,
}

impl TimelineDue {
    /// Notes newly applied diff batches at `now`. Returns `true` when the snapshot
    /// should go out immediately (idle for at least [`TIMELINE_SETTLE`]); otherwise
    /// schedules [`Self::at`] for the end of the current settle window.
    fn note(&mut self, now: Instant, saw_clear: bool, had_start_before: bool) -> bool {
        if self.at.is_none() {
            self.had_start = had_start_before;
        }
        self.saw_clear |= saw_clear;
        if self
            .last_emit
            .is_none_or(|last| now.saturating_duration_since(last) >= TIMELINE_SETTLE)
        {
            true
        } else {
            let target = self
                .last_emit
                .map_or(now + TIMELINE_SETTLE, |last| last + TIMELINE_SETTLE);
            self.at.get_or_insert(target);
            false
        }
    }

    fn pending(&self) -> bool {
        self.at.is_some()
    }

    /// Consumes pending diff flags and records the emission timestamp `now`.
    fn take_emitted(&mut self, now: Instant) -> (bool, bool) {
        self.last_emit = Some(now);
        self.at = None;
        (
            std::mem::take(&mut self.saw_clear),
            std::mem::take(&mut self.had_start),
        )
    }
}

fn apply_diff_batches<T: Clone>(items: &mut Vector<T>, batches: Vec<Vec<VectorDiff<T>>>) -> bool {
    let mut saw_clear = false;
    for diffs in batches {
        saw_clear |= diffs
            .iter()
            .any(|diff| matches!(diff, VectorDiff::Clear | VectorDiff::Reset { .. }));
        for diff in diffs {
            diff.apply(items);
        }
    }
    saw_clear
}

/// Panic-guarded wrapper for `spawn_standalone_build`.
async fn run_guarded_standalone_build<F, Fut>(
    open_tx: UnboundedSender<OpenedTimeline>,
    key: String,
    work: F,
) where
    F: FnOnce(UnboundedSender<OpenedTimeline>, String) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let tx_fail = open_tx.clone();
    let key_fail = key.clone();
    crate::reply_guard::run_or_reply_on_panic(
        "rooms::standalone_build",
        work(open_tx, key),
        move || {
            let _ = tx_fail.send(OpenedTimeline::CachedFailed {
                key: key_fail,
                error: anyhow!("timeline setup stopped unexpectedly"),
            });
        },
    )
    .await;
}

/// Panic-guarded wrapper for cache-miss `room_opener`.
async fn run_guarded_open_room<F, Fut>(
    open_tx: UnboundedSender<OpenedTimeline>,
    generation: u64,
    key: String,
    work: F,
) where
    F: FnOnce(UnboundedSender<OpenedTimeline>, String) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let tx_fail = open_tx.clone();
    let key_fail = key.clone();
    crate::reply_guard::run_or_reply_on_panic("rooms::open_room", work(open_tx, key), move || {
        let _ = tx_fail.send(OpenedTimeline::LiveFailed {
            generation,
            key: key_fail,
            error: anyhow!("opening the room stopped unexpectedly"),
        });
    })
    .await;
}

/// Panic-guarded wrapper for `event_opener`.
async fn run_guarded_open_event<F, Fut>(
    open_tx: UnboundedSender<OpenedTimeline>,
    generation: u64,
    work: F,
) where
    F: FnOnce(UnboundedSender<OpenedTimeline>) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let tx_fail = open_tx.clone();
    crate::reply_guard::run_or_reply_on_panic("rooms::open_event", work(open_tx), move || {
        let _ = tx_fail.send(OpenedTimeline::Failed {
            generation,
            reason: "Could not jump to that message.".to_owned(),
        });
    })
    .await;
}

/// Panic-guarded wrapper for `FetchEditHistory`.
async fn run_guarded_edit_history<F, Fut>(
    request: u64,
    events: crate::matrix::MatrixEventTx,
    work: F,
) where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<super::EditHistory, String>>,
{
    let events_fail = events.clone();
    crate::reply_guard::run_or_reply_on_panic(
        "rooms::edit_history",
        async move {
            let result = work().await;
            let _ = events.send(MatrixEvent::EditHistory { request, result });
        },
        move || {
            let _ = events_fail.send(MatrixEvent::EditHistory {
                request,
                result: Err("Could not load edit history.".to_owned()),
            });
        },
    )
    .await;
}

/// Panic-guarded wrapper for `EventByTimestamp`.
async fn run_guarded_date_lookup<F, Fut>(
    request: u64,
    room_id: String,
    events: crate::matrix::MatrixEventTx,
    work: F,
) where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<String, super::DateJumpError>>,
{
    let events_fail = events.clone();
    let room_fail = room_id.clone();
    crate::reply_guard::run_or_reply_on_panic(
        "rooms::event_by_timestamp",
        async move {
            let result = work().await;
            let _ = events.send(MatrixEvent::DateEvent {
                request,
                room_id,
                result,
            });
        },
        move || {
            let _ = events_fail.send(MatrixEvent::DateEvent {
                request,
                room_id: room_fail,
                result: Err(super::DateJumpError::Failed),
            });
        },
    )
    .await;
}

/// Panic-guarded wrapper for `ListThreads`.
async fn run_guarded_list_threads<F, Fut>(
    room_id: String,
    generation: u64,
    events: crate::matrix::MatrixEventTx,
    work: F,
) where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Option<(Vec<crate::model::ThreadInfo>, Option<String>)>>,
{
    let events_fail = events.clone();
    let room_fail = room_id.clone();
    crate::reply_guard::run_or_reply_on_panic(
        "rooms::list_threads",
        async move {
            let event = match work().await {
                Some((threads, next)) => MatrixEvent::Threads(threads::ThreadPage {
                    room_id,
                    generation,
                    threads,
                    next,
                }),
                None => MatrixEvent::ThreadsFailed {
                    room_id,
                    generation,
                },
            };
            let _ = events.send(event);
        },
        move || {
            let _ = events_fail.send(MatrixEvent::ThreadsFailed {
                room_id: room_fail,
                generation,
            });
        },
    )
    .await;
}

/// Identifies the earliest real timeline event visible before a live back-page started,
/// so [`forward`] can tell when that page's own events have actually reached the timeline
/// stream (rather than releasing `Paginated` on an unrelated `PushBack`, receipt, or
/// virtual `TimelineStart` item).
#[derive(Clone, PartialEq, Eq)]
struct PageEffectFence {
    before_first_event: Option<String>,
}

/// Hand-written: never print event or transaction IDs in logs/`Debug`.
impl std::fmt::Debug for PageEffectFence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageEffectFence")
            .field("has_before", &self.before_first_event.is_some())
            .finish()
    }
}

/// Returns a stable identifier for the earliest real event item in `items`, skipping
/// virtual items such as `TimelineStart` or date dividers. Prefers `transaction_id()`
/// when present so an unsent local echo's server ack does not change the identifier and
/// prematurely release a deferred pagination fence.
fn first_event_id(items: &Vector<Arc<TimelineItem>>) -> Option<String> {
    items.iter().find_map(|item| {
        let ev = item.as_event()?;
        ev.transaction_id()
            .map(|id| format!("txn:{id}"))
            .or_else(|| ev.event_id().map(ToString::to_string))
    })
}

/// Runs one back-page step for `generation`, capturing the first real event item BEFORE
/// paging so a joined live timeline can fence `Paginated` on that page's own diff effect.
async fn paginate_back_with_fence<F, Fut, G, Gut>(
    live: bool,
    joined_after: impl Fn() -> bool,
    capture_first_event: G,
    run_page_back: F,
    detached_start: Option<Arc<AtomicBool>>,
    generation: u64,
) -> (MatrixEvent, Option<PageEffectFence>)
where
    G: FnOnce() -> Gut,
    Gut: std::future::Future<Output = Option<String>>,
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<bool, PageError>>,
{
    let before_first_event = if live {
        capture_first_event().await
    } else {
        None
    };
    match run_page_back().await {
        Ok(reached_start) => {
            if let Some(flag) = detached_start {
                flag.store(reached_start, Ordering::Release);
            }
            (
                MatrixEvent::Paginated {
                    generation,
                    reached_start,
                },
                (live && joined_after()).then_some(PageEffectFence { before_first_event }),
            )
        }
        // All caches were cleared after a panic: the timeline starts afresh, and
        // its reset reaches the UI on its own, perhaps before this answer, which
        // must not then say the start of what is loaded anew was reached.
        Err(PageError::Panicked { cleared: true }) => (
            MatrixEvent::Paginated {
                generation,
                reached_start: false,
            },
            None,
        ),
        Err(err) => {
            tracing::warn!(why = %logsafe::kind(&err), "could not load older messages");
            (
                MatrixEvent::PaginateFailed {
                    generation,
                    newer: false,
                },
                None,
            )
        }
    }
}

/// Control messages sent into the active [`forward`] task (pagination ordering, browser
/// refocus).
enum ForwardCtl {
    /// Drain ready diffs, flush any pending `Timeline` snapshot immediately, then emit
    /// `event` (`Paginated` / `PaginatedForwards`) strictly AFTER that snapshot. When
    /// `wait_for_diff` carries a [`PageEffectFence`] (a joined live back-page whose diffs
    /// arrive asynchronously from `matrix-sdk-ui`'s `room_event_cache_updates_task`) and
    /// the earliest real event item has not yet changed from `before_first_event`, wait
    /// until a diff changes that earliest real event or [`LIVE_PAGE_DIFF_WAIT`] elapses.
    FlushAndEmit {
        event: MatrixEvent,
        wait_for_diff: Option<PageEffectFence>,
    },
    /// Drain ready diffs and flush any held `Timeline` snapshot right away (e.g. on
    /// `NudgeSync` / browser refocus).
    FlushNow,
}

/// Routes a pagination answer through the open room's [`forward`] task so any held
/// `Timeline` snapshot flushes before the answer reaches the UI, falling back to direct
/// emission if the forwarder has already exited.
fn deliver_after_forward_flush(
    ctl: &Option<UnboundedSender<ForwardCtl>>,
    events: &crate::matrix::MatrixEventTx,
    answer: MatrixEvent,
    wait_for_diff: Option<PageEffectFence>,
) {
    if let Some(ctl) = ctl {
        if let Err(tokio::sync::mpsc::error::SendError(ForwardCtl::FlushAndEmit {
            event: answer,
            ..
        })) = ctl.send(ForwardCtl::FlushAndEmit {
            event: answer,
            wait_for_diff,
        }) {
            let _ = events.send(answer);
        }
    } else {
        let _ = events.send(answer);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ForwardDeadline {
    Settle,
    DeferredPage,
    Both,
}

fn next_forward_deadline(
    due_at: Option<Instant>,
    deferred_at: Option<Instant>,
) -> Option<(Instant, ForwardDeadline)> {
    match (due_at, deferred_at) {
        (Some(a), Some(b)) if a < b => Some((a, ForwardDeadline::Settle)),
        (Some(a), Some(b)) if b < a => Some((b, ForwardDeadline::DeferredPage)),
        (Some(a), Some(_)) => Some((a, ForwardDeadline::Both)),
        (Some(a), None) => Some((a, ForwardDeadline::Settle)),
        (None, Some(b)) => Some((b, ForwardDeadline::DeferredPage)),
        (None, None) => None,
    }
}

enum DiffPinEvent<T, P> {
    Diffs {
        batches: Vec<Vec<VectorDiff<T>>>,
        closed: bool,
    },
    Flush(ForwardDeadline),
    Pinned(P),
    Ctl(ForwardCtl),
    ChangesClosed,
}

/// `first` and the batches ready after it (at most `MAX_DRAIN_DIFF_BATCHES`), and
/// whether the changes ended. Ready at its first poll, it never waits: it runs inside a
/// branch of [`next_diff_or_pin`]'s `select!`, itself a branch of the forward loop's, and
/// a wait there would let another branch win and drop the batches taken.
async fn drain_ready_diffs<T, S>(
    changes: &mut std::pin::Pin<&mut S>,
    first: Option<Vec<VectorDiff<T>>>,
) -> (Vec<Vec<VectorDiff<T>>>, bool)
where
    S: futures::Stream<Item = Vec<VectorDiff<T>>>,
{
    let mut batches = match first {
        Some(batch) => vec![batch],
        None => Vec::new(),
    };
    let mut closed = false;
    while batches.len() < MAX_DRAIN_DIFF_BATCHES {
        match crate::wakers::next_now(changes.as_mut()).await {
            Some(Some(more)) => batches.push(more),
            Some(None) => {
                closed = true;
                break;
            }
            None => break,
        }
    }
    (batches, closed)
}

/// Polls the timeline diff stream (draining all immediately ready batches with
/// `wakers::next_now`), the coalescing/deferred-pagination flush deadline, `pin_stream`
/// (disabling the pin arm once `pin_stream` terminates so an ended stream never
/// busy-spins), the optional off-startup initial pin load, and the forwarder control
/// channel (`ForwardCtl`).
async fn next_diff_or_pin<T, S, P, PS>(
    changes: &mut std::pin::Pin<&mut S>,
    flush_deadline: Option<(Instant, ForwardDeadline)>,
    pin_stream: &mut std::pin::Pin<&mut PS>,
    pin_open: &mut bool,
    initial_pins: &mut Option<tokio::sync::oneshot::Receiver<P>>,
    ctl: &mut UnboundedReceiver<ForwardCtl>,
    ctl_open: &mut bool,
) -> DiffPinEvent<T, P>
where
    S: futures::Stream<Item = Vec<VectorDiff<T>>>,
    PS: futures::Stream<Item = P>,
{
    let flush = rt::until(flush_deadline.map(|(at, _)| at));
    let flush_kind = flush_deadline.map(|(_, kind)| kind);
    tokio::pin!(flush);
    loop {
        tokio::select! {
            diffs = changes.next() => match diffs {
                Some(first) => {
                    let (batches, closed) = drain_ready_diffs(changes, Some(first)).await;
                    return DiffPinEvent::Diffs { batches, closed };
                }
                None => return DiffPinEvent::ChangesClosed,
            },
            () = &mut flush => {
                return DiffPinEvent::Flush(flush_kind.unwrap_or(ForwardDeadline::Both));
            }
            pinned = pin_stream.next(), if *pin_open => {
                let Some(ids) = pinned else {
                    *pin_open = false;
                    continue;
                };
                return DiffPinEvent::Pinned(ids);
            }
            loaded = async {
                match initial_pins {
                    Some(rx) => rx.await.ok(),
                    None => std::future::pending().await,
                }
            }, if initial_pins.is_some() => {
                *initial_pins = None;
                if let Some(ids) = loaded {
                    return DiffPinEvent::Pinned(ids);
                }
            }
            cmd = ctl.recv(), if *ctl_open => {
                let Some(cmd) = cmd else {
                    *ctl_open = false;
                    continue;
                };
                return DiffPinEvent::Ctl(cmd);
            }
        }
    }
}

/// Outcome of handling one [`DiffPinEvent`] inside [`run_forward_loop`].
struct ForwardStepOutcome<P> {
    flush_snapshot: Option<(bool, bool)>,
    emit_after: Vec<MatrixEvent>,
    pinned: Option<P>,
    exit: bool,
}

#[allow(clippy::too_many_arguments)]
async fn handle_forward_stream_event<T, S, P>(
    event: DiffPinEvent<T, P>,
    changes: &mut std::pin::Pin<&mut S>,
    items: &mut Vector<T>,
    due: &mut TimelineDue,
    deferred_emit: &mut Option<(MatrixEvent, PageEffectFence, Instant)>,
    has_start: impl Fn(&Vector<T>) -> bool,
    first_event: impl Fn(&Vector<T>) -> Option<String>,
    now: Instant,
    live_page_wait: Duration,
) -> ForwardStepOutcome<P>
where
    T: Clone,
    S: futures::Stream<Item = Vec<VectorDiff<T>>>,
{
    match event {
        DiffPinEvent::Diffs { batches, closed } => {
            let had_start = has_start(items);
            let saw_clear = apply_diff_batches(items, batches);
            let mut emit_after = Vec::new();
            let release_deferred = deferred_emit.as_ref().is_some_and(|(_, fence, _)| {
                closed || first_event(items) != fence.before_first_event
            });
            let flush_snapshot = if release_deferred {
                // The async event-cache diffs for this live back-page changed the front
                // event item (or the stream closed): flush the updated Timeline right
                // away, then release the deferred `Paginated` strictly after it.
                let _ = due.note(now, saw_clear, had_start);
                if let Some((pending_answer, _, _)) = deferred_emit.take() {
                    emit_after.push(pending_answer);
                }
                Some(due.take_emitted(now))
            } else {
                (due.note(now, saw_clear, had_start) || closed).then(|| due.take_emitted(now))
            };
            ForwardStepOutcome {
                flush_snapshot,
                emit_after,
                pinned: None,
                exit: closed,
            }
        }
        DiffPinEvent::Flush(deadline) => {
            let release_deferred = matches!(
                deadline,
                ForwardDeadline::DeferredPage | ForwardDeadline::Both
            ) || deferred_emit.as_ref().is_some_and(|(_, _, at)| now >= *at);
            let flush_due = matches!(deadline, ForwardDeadline::Settle | ForwardDeadline::Both)
                || release_deferred;
            let flush_snapshot = (flush_due && due.pending()).then(|| due.take_emitted(now));
            let emit_after = if release_deferred {
                deferred_emit
                    .take()
                    .map(|(ev, _, _)| ev)
                    .into_iter()
                    .collect()
            } else {
                Vec::new()
            };
            ForwardStepOutcome {
                flush_snapshot,
                emit_after,
                pinned: None,
                exit: false,
            }
        }
        DiffPinEvent::ChangesClosed => {
            let flush_snapshot = due.pending().then(|| due.take_emitted(now));
            let emit_after = deferred_emit
                .take()
                .map(|(ev, _, _)| ev)
                .into_iter()
                .collect();
            ForwardStepOutcome {
                flush_snapshot,
                emit_after,
                pinned: None,
                exit: true,
            }
        }
        DiffPinEvent::Pinned(ids) => ForwardStepOutcome {
            flush_snapshot: None,
            emit_after: Vec::new(),
            pinned: Some(ids),
            exit: false,
        },
        DiffPinEvent::Ctl(ctl) => {
            let (batches, closed) = drain_ready_diffs(changes, None).await;
            let mut should_flush = due.pending();
            if !batches.is_empty() {
                let had_start = has_start(items);
                let saw_clear = apply_diff_batches(items, batches);
                let _ = due.note(now, saw_clear, had_start);
                should_flush = true;
            }
            let flush_snapshot = should_flush.then(|| due.take_emitted(now));
            let mut emit_after = Vec::new();
            // A newer answer releases the one deferred before it (answers keep their
            // order); a plain flush (NudgeSync, refocus) releases it only once its page's
            // diffs are in, else it waits for them or its backstop as before.
            let release_prev = match &ctl {
                ForwardCtl::FlushAndEmit { .. } => true,
                ForwardCtl::FlushNow => deferred_emit.as_ref().is_some_and(|(_, fence, _)| {
                    closed || first_event(items) != fence.before_first_event
                }),
            };
            if release_prev && let Some((prev, _, _)) = deferred_emit.take() {
                emit_after.push(prev);
            }
            match ctl {
                ForwardCtl::FlushAndEmit {
                    event,
                    wait_for_diff,
                } => {
                    let need_wait = wait_for_diff.and_then(|fence| {
                        (!closed && first_event(items) == fence.before_first_event).then_some(fence)
                    });
                    if let Some(fence) = need_wait {
                        *deferred_emit = Some((event, fence, now + live_page_wait));
                    } else {
                        emit_after.push(event);
                    }
                }
                ForwardCtl::FlushNow => {}
            }
            ForwardStepOutcome {
                flush_snapshot,
                emit_after,
                pinned: None,
                exit: closed,
            }
        }
    }
}

/// Room-specific callbacks used by [`run_forward_loop`], keeping production [`forward`]
/// and forwarder unit tests on the exact same event loop.
trait ForwardHooks {
    type Item: Clone;
    type PinId: ToString + SendOutsideWasm + 'static;
    type LiveDiff;
    type Typing: Clone;

    fn is_joined(&self) -> bool;
    fn has_start(&self, items: &Vector<Self::Item>) -> bool;
    fn first_event(&self, items: &Vector<Self::Item>) -> Option<String>;

    async fn emit_snapshot(
        &mut self,
        items: &Vector<Self::Item>,
        diff_flush: Option<(bool, bool)>,
        events: &crate::matrix::MatrixEventTx,
    ) -> bool;

    async fn on_ignored_changed(
        &mut self,
        items: &Vector<Self::Item>,
        pending_flush: Option<(bool, bool)>,
        events: &crate::matrix::MatrixEventTx,
    ) -> bool;

    async fn on_own_refresh(
        &mut self,
        items: &Vector<Self::Item>,
        pending_flush: Option<(bool, bool)>,
        events: &crate::matrix::MatrixEventTx,
    ) -> bool;

    /// Ready when a timeline can say more than the last one sent, though nothing in it has
    /// changed. It is dropped and asked for again on every turn of the loop.
    async fn more_to_say(&mut self) {
        std::future::pending().await
    }

    async fn on_live_diffs(
        &mut self,
        _diffs: Self::LiveDiff,
        _events: &crate::matrix::MatrixEventTx,
    ) -> bool {
        true
    }

    async fn on_typing(
        &mut self,
        _users: Self::Typing,
        _events: &crate::matrix::MatrixEventTx,
    ) -> bool {
        true
    }
}

/// Closes `ctl`, emits any already-deferred pagination answer, and drains every queued
/// `ForwardCtl::FlushAndEmit` so a forwarder exit (room left, stream closed, watch closed)
/// can never drop a pagination answer and wedge `loading_older`.
fn drain_ctl_on_exit(
    ctl: &mut UnboundedReceiver<ForwardCtl>,
    deferred_emit: &mut Option<(MatrixEvent, PageEffectFence, Instant)>,
    events: &crate::matrix::MatrixEventTx,
) {
    ctl.close();
    if let Some((ev, _, _)) = deferred_emit.take() {
        let _ = events.send(ev);
    }
    while let Ok(msg) = ctl.try_recv() {
        if let ForwardCtl::FlushAndEmit { event, .. } = msg {
            let _ = events.send(event);
        }
    }
}

/// Core event loop shared by [`forward`] and forwarder unit tests: spawns any uncached
/// initial pin load off the start-up path, coalesces timeline diffs, fences live
/// pagination answers on front-event changes, flushes deferred and queued answers on
/// every exit path, and handles ignore-list, profile/bridge, live-tail, and typing updates.
#[allow(clippy::too_many_arguments)]
async fn run_forward_loop<H, S, PS, LS, PinLoad, PinFut, I, R>(
    mut hooks: H,
    room_id: String,
    events: crate::matrix::MatrixEventTx,
    mut items: Vector<H::Item>,
    changes: S,
    pin_stream: PS,
    cached_pins: Option<Vec<H::PinId>>,
    load_initial_pins: PinLoad,
    mut ignored: watch::Receiver<I>,
    mut own_refresh: watch::Receiver<R>,
    live_changes: Option<LS>,
    mut typing: Option<tokio::sync::broadcast::Receiver<H::Typing>>,
    mut ctl: UnboundedReceiver<ForwardCtl>,
    live_page_wait: Duration,
) where
    H: ForwardHooks,
    S: futures::Stream<Item = Vec<VectorDiff<H::Item>>>,
    PS: futures::Stream<Item = Vec<H::PinId>>,
    LS: futures::Stream<Item = H::LiveDiff> + Unpin,
    PinLoad: FnOnce() -> PinFut,
    PinFut: std::future::Future<Output = Option<Vec<H::PinId>>> + SendOutsideWasm + 'static,
{
    let mut deferred_emit: Option<(MatrixEvent, PageEffectFence, Instant)> = None;
    'run: {
        if !hooks.is_joined() {
            break 'run;
        }
        // Initial pins: read cached state immediately and never block the loop's start-up
        // (or `ForwardCtl` pagination answers) on a network `load_pinned_events()` GET that
        // could retry 5xx for up to 15 minutes. When cached pins are `None`, emit an initial
        // empty list and fetch asynchronously with a short timeout; dropping `_initial_pin_task`
        // cancels the fetch when the room closes.
        let mut _initial_pin_task = rt::JoinSet::new();
        let (mut last_pinned, mut initial_pin_rx) = match cached_pins {
            Some(ids) => (ids.into_iter().map(|id| id.to_string()).collect(), None),
            None => {
                let (tx, rx) = tokio::sync::oneshot::channel();
                let fut = load_initial_pins();
                _initial_pin_task.spawn(async move {
                    if let Ok(Some(ids)) = rt::timeout(INITIAL_PIN_LOAD_TIMEOUT, fut).await {
                        let _ = tx.send(ids);
                    }
                });
                (Vec::new(), Some(rx))
            }
        };
        if events
            .send(MatrixEvent::PinnedEvents {
                room_id: room_id.clone(),
                ids: last_pinned.clone(),
            })
            .is_err()
        {
            break 'run;
        }
        // The timeline's changes poll its skip count (where its window starts), the pins
        // a room's info: eyeball subscribers, which keep a waker on every poll that finds
        // nothing new until their value changes. Polled on every turn of this loop
        // (typing, a refresh, a flush), they kept one more each time for as long as the
        // room was open; each is polled only when it woke (`wakers::Woken`). What
        // remains: the skip count is polled on each poll of the changes, so it keeps one
        // or two for each batch they bring, until it changes or the timeline goes (the
        // top of `wakers` says more).
        let changes = crate::wakers::Woken::new(changes);
        let pin_stream = crate::wakers::Woken::new(pin_stream);
        let mut live_changes = live_changes.map(crate::wakers::Woken::new);
        pin_mut!(changes);
        pin_mut!(pin_stream);
        let mut pin_open = true;
        let mut ctl_open = true;
        let mut due = TimelineDue::default();

        loop {
            let flush_deadline =
                next_forward_deadline(due.at, deferred_emit.as_ref().map(|(_, _, at)| *at));
            tokio::select! {
                stream_event = next_diff_or_pin(
                    &mut changes,
                    flush_deadline,
                    &mut pin_stream,
                    &mut pin_open,
                    &mut initial_pin_rx,
                    &mut ctl,
                    &mut ctl_open,
                ) => {
                    if !hooks.is_joined() {
                        if let Some((ev, _, _)) = deferred_emit.take() {
                            let _ = events.send(ev);
                        }
                        if let DiffPinEvent::Ctl(ForwardCtl::FlushAndEmit { event, .. }) = stream_event {
                            let _ = events.send(event);
                        }
                        break 'run;
                    }
                    let step = handle_forward_stream_event(
                        stream_event,
                        &mut changes,
                        &mut items,
                        &mut due,
                        &mut deferred_emit,
                        |items| hooks.has_start(items),
                        |items| hooks.first_event(items),
                        Instant::now(),
                        live_page_wait,
                    )
                    .await;
                    if let Some((saw_clear, had_start)) = step.flush_snapshot
                        && hooks.is_joined()
                        && !hooks
                            .emit_snapshot(&items, Some((saw_clear, had_start)), &events)
                            .await
                    {
                        break 'run;
                    }
                    for after in step.emit_after {
                        if events.send(after).is_err() {
                            break 'run;
                        }
                    }
                    if let Some(ids) = step.pinned {
                        let next: Vec<String> = ids.into_iter().map(|id| id.to_string()).collect();
                        if next != last_pinned {
                            last_pinned = next.clone();
                            if events
                                .send(MatrixEvent::PinnedEvents {
                                    room_id: room_id.clone(),
                                    ids: next,
                                })
                                .is_err()
                            {
                                break 'run;
                            }
                        }
                    }
                    if step.exit {
                        break 'run;
                    }
                }
                changed = ignored.changed() => {
                    if changed.is_err() || !hooks.is_joined() {
                        break 'run;
                    }
                    let pending_flush = due.pending().then(|| due.take_emitted(Instant::now()));
                    if !hooks.on_ignored_changed(&items, pending_flush, &events).await {
                        break 'run;
                    }
                }
                changed = own_refresh.changed() => {
                    if changed.is_err() || !hooks.is_joined() {
                        break 'run;
                    }
                    let pending_flush = due.pending().then(|| due.take_emitted(Instant::now()));
                    if !hooks.on_own_refresh(&items, pending_flush, &events).await {
                        break 'run;
                    }
                }
                () = hooks.more_to_say() => {
                    if !hooks.is_joined() {
                        break 'run;
                    }
                    let pending_flush = due.pending().then(|| due.take_emitted(Instant::now()));
                    if !hooks.emit_snapshot(&items, pending_flush, &events).await {
                        break 'run;
                    }
                }
                diffs = async {
                    match live_changes.as_mut() {
                        Some(stream) => stream.next().await,
                        None => std::future::pending().await,
                    }
                } => {
                    let Some(diffs) = diffs else {
                        live_changes = None;
                        continue;
                    };
                    if !hooks.on_live_diffs(diffs, &events).await {
                        break 'run;
                    }
                }
                users = async {
                    match typing.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    let users = match users {
                        Ok(users) => users,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => break 'run,
                    };
                    if !hooks.on_typing(users, &events).await {
                        break 'run;
                    }
                }
            }
        }
    }
    drain_ctl_on_exit(&mut ctl, &mut deferred_emit, &events);
}

struct RoomForwardHooks {
    room: Room,
    timeline: Arc<Timeline>,
    room_id: String,
    generation: u64,
    thread: Option<String>,
    in_thread: bool,
    own: OwnedUserId,
    read_marks: threads::ReadMarks,
    detached: Option<DetachedForward>,
    live_counter: Option<LiveTailCounter>,
    ignored: watch::Receiver<IgnoredSet>,
    own_room_names: super::people::OwnRoomNames,
    bridges: super::bridge::BridgeStates,
    bridge: super::bridge::RoomBridge,
    bridge_fetcher: Option<super::bridge::BridgeFetcher>,
    seen_lag: u64,
    left: super::left::LeftRooms,
    readers: super::receipts::Names,
    dedup: super::convert::EventDedup,
    reuse: super::convert::Reuse,
    requests: super::asked::Requests,
    ended_polls: polls::EndedRx,
    found: to_send::Found,
    read_threads: threads::ReadThreads,
    asked: HashSet<OwnedEventId>,
    reply_fetches: rt::JoinSet<()>,
    clear_paginators: rt::JoinSet<()>,
}

impl RoomForwardHooks {
    fn snapshot(
        &self,
        items: &Vector<Arc<TimelineItem>>,
        unread: HashSet<String>,
        mut messages: Vec<crate::model::Message>,
    ) -> MatrixEvent {
        threads::annotate(&mut messages, self.in_thread, &unread);
        MatrixEvent::Timeline {
            room_id: self.room_id.clone(),
            generation: self.generation,
            messages,
            reached_start: match &self.detached {
                Some(d) => d.reached_start.load(Ordering::Acquire),
                None => start_loaded(items, self.thread.as_deref()),
            },
            detached: self.detached.as_ref().map(|d| DetachedTimeline {
                target_event: d.target_event.clone(),
                thread_root: self.thread.clone(),
                reached_end: d.reached_end.load(Ordering::Acquire),
            }),
        }
    }

    async fn unread(&mut self, items: &Vector<Arc<TimelineItem>>) -> HashSet<String> {
        if self.in_thread {
            HashSet::new()
        } else {
            let ignored = IgnoredSet::clone(&self.ignored.borrow());
            threads::unread(
                &self.room,
                items,
                &self.read_marks,
                &ignored,
                &mut self.read_threads,
            )
            .await
        }
    }

    fn fetch_replies(&mut self, items: &Vector<Arc<TimelineItem>>) {
        while self.reply_fetches.try_join_next().is_some() {}
        if !is_joined(&self.room, &self.left) {
            return;
        }
        for event in items.iter().filter_map(|item| item.as_event()) {
            let unavailable = event
                .content()
                .as_msglike()
                .and_then(|content| content.in_reply_to.as_ref())
                .is_some_and(|reply| matches!(reply.event, TimelineDetails::Unavailable));
            if let (true, Some(event_id)) = (unavailable, event.event_id())
                && self.asked.insert(event_id.to_owned())
            {
                let timeline = self.timeline.clone();
                let event_id = event_id.to_owned();
                self.reply_fetches.spawn(async move {
                    if let Err(err) = timeline.fetch_details_for_event(&event_id).await {
                        tracing::debug!(why = %logsafe::kind(&err), "could not fetch the replied-to message");
                    }
                });
            }
        }
    }

    async fn apply_diff_flush(
        &mut self,
        items: &Vector<Arc<TimelineItem>>,
        saw_clear: bool,
        had_start: bool,
        events: &crate::matrix::MatrixEventTx,
    ) -> bool {
        // The SDK cleared the timeline, or the start that was loaded is gone (a
        // clear with local echoes comes as removals): the interface forgets that
        // the start was reached, which the timeline after this cannot tell it,
        // since one that is not at the start says nothing of what came before.
        // A sync that missed messages comes as a clear and the latest messages
        // in one batch, so the timeline after it is not empty.
        let reset = saw_clear || (had_start && !start_loaded(items, self.thread.as_deref()));
        // A slice around an event that the SDK reloads (it does so for every room
        // when the ignore list changes) is back to its first window, with gaps on
        // both sides again: what the pages had reached is forgotten, or the
        // timeline after the reset would say start and end were still reached.
        if reset && let Some(d) = &self.detached {
            d.reached_start.store(false, Ordering::Release);
            d.reached_end.store(false, Ordering::Release);
        }
        if reset
            && events
                .send(MatrixEvent::TimelineReset {
                    room_id: self.room_id.clone(),
                    generation: self.generation,
                })
                .is_err()
        {
            return false;
        }
        while self.clear_paginators.try_join_next().is_some() {}
        if saw_clear
            && items.is_empty()
            && self.detached.is_none()
            && is_joined(&self.room, &self.left)
        {
            // Ignoring or unignoring someone makes the SDK clear the room's event cache;
            // load a page immediately so the open chat recovers instead of waiting blank.
            let timeline = self.timeline.clone();
            let events = events.clone();
            let left_clear = self.left.clone();
            let in_thread = self.in_thread;
            let generation = self.generation;
            self.clear_paginators.spawn(async move {
                if let Ok(true) = page_back(&timeline, !in_thread, &left_clear).await {
                    let _ = events.send(MatrixEvent::Paginated {
                        generation,
                        reached_start: true,
                    });
                }
            });
        }
        // What was made before a clear or a reset is not used after it. It would
        // be right (the same item is the same message), but nothing is assumed
        // of a timeline that started over, and it is rare.
        if saw_clear {
            self.reuse.forget();
            let next = self.bridges.for_room(&self.room).await;
            if next.networks != self.bridge.networks
                && events
                    .send(MatrixEvent::RoomBridges {
                        room_id: self.room_id.clone(),
                        networks: next.networks.clone(),
                    })
                    .is_err()
            {
                return false;
            }
            self.bridge = next;
        }
        self.fetch_replies(items);
        true
    }

    async fn send_snapshot(
        &mut self,
        items: &Vector<Arc<TimelineItem>>,
        events: &crate::matrix::MatrixEventTx,
    ) -> bool {
        let marks = self.unread(items).await;
        let mut messages = prepare_messages(
            &self.room,
            items,
            &self.own,
            &self.ignored,
            &self.own_room_names,
            &self.bridge,
            &self.bridges,
            &mut self.readers,
            &mut self.dedup,
            &mut self.reuse,
            &mut self.requests,
        )
        .await;
        self.ended_polls.mark(&mut messages);
        let found = self.found.look(items);
        // (The timeline first: from then on the app calls none of them by its number.)
        events.send(self.snapshot(items, marks, messages)).is_ok()
            && (found.is_empty() || events.send(MatrixEvent::MessagesFound(found)).is_ok())
    }
}

impl ForwardHooks for RoomForwardHooks {
    type Item = Arc<TimelineItem>;
    type PinId = OwnedEventId;
    type LiveDiff = Vec<VectorDiff<Arc<TimelineItem>>>;
    type Typing = Vec<OwnedUserId>;

    fn is_joined(&self) -> bool {
        is_joined(&self.room, &self.left)
    }

    fn has_start(&self, items: &Vector<Self::Item>) -> bool {
        self.detached.is_none() && start_loaded(items, self.thread.as_deref())
    }

    fn first_event(&self, items: &Vector<Self::Item>) -> Option<String> {
        first_event_id(items)
    }

    async fn emit_snapshot(
        &mut self,
        items: &Vector<Self::Item>,
        diff_flush: Option<(bool, bool)>,
        events: &crate::matrix::MatrixEventTx,
    ) -> bool {
        if let Some((saw_clear, had_start)) = diff_flush
            && !self
                .apply_diff_flush(items, saw_clear, had_start, events)
                .await
        {
            return false;
        }
        self.send_snapshot(items, events).await
    }

    async fn on_ignored_changed(
        &mut self,
        items: &Vector<Self::Item>,
        pending_flush: Option<(bool, bool)>,
        events: &crate::matrix::MatrixEventTx,
    ) -> bool {
        if !self.emit_snapshot(items, pending_flush, events).await {
            return false;
        }
        let new_count = {
            let ignored_set = self.ignored.borrow();
            self.live_counter
                .as_mut()
                .and_then(|counter| counter.recheck_ignored(&ignored_set))
        };
        if let Some(count) = new_count
            && events
                .send(MatrixEvent::DetachedNew {
                    generation: self.generation,
                    count,
                })
                .is_err()
        {
            return false;
        }
        true
    }

    async fn on_own_refresh(
        &mut self,
        items: &Vector<Self::Item>,
        pending_flush: Option<(bool, bool)>,
        events: &crate::matrix::MatrixEventTx,
    ) -> bool {
        let lag = self.bridges.lag_epoch();
        if lag != self.seen_lag {
            self.seen_lag = lag;
            if let Some(fetcher) = &self.bridge_fetcher {
                fetcher.request(&self.room_id);
            }
        }
        let next = self.bridges.for_room(&self.room).await;
        if next.networks != self.bridge.networks
            && events
                .send(MatrixEvent::RoomBridges {
                    room_id: self.room_id.clone(),
                    networks: next.networks.clone(),
                })
                .is_err()
        {
            return false;
        }
        self.bridge = next;
        self.emit_snapshot(items, pending_flush, events).await
    }

    async fn more_to_say(&mut self) {
        tokio::select! {
            () = self.requests.found() => {}
            () = self.ended_polls.changed() => {}
        }
    }

    async fn on_live_diffs(
        &mut self,
        diffs: Self::LiveDiff,
        events: &crate::matrix::MatrixEventTx,
    ) -> bool {
        let new_count = {
            let ignored_set = self.ignored.borrow();
            self.live_counter
                .as_mut()
                .and_then(|counter| counter.apply_diffs(diffs, &ignored_set))
        };
        if let Some(count) = new_count
            && events
                .send(MatrixEvent::DetachedNew {
                    generation: self.generation,
                    count,
                })
                .is_err()
        {
            return false;
        }
        true
    }

    async fn on_typing(
        &mut self,
        users: Self::Typing,
        events: &crate::matrix::MatrixEventTx,
    ) -> bool {
        let users: Vec<_> = users
            .iter()
            .filter(|u| !is_ignored_in(&self.ignored, u))
            .collect();
        // Named as their messages are: two people of the same name are told
        // apart by their IDs.
        let mut names = Vec::with_capacity(users.len());
        for user in users {
            names.push(super::search::member_name(&self.room, user).await);
        }
        events
            .send(MatrixEvent::Typing {
                generation: self.generation,
                names,
            })
            .is_ok()
    }
}

/// Sends the whole timeline to the UI whenever it changes, and who is typing.
/// `thread`: the timeline is not the room's but that of the thread starting at this event.
#[allow(clippy::too_many_arguments)]
async fn forward(
    room: Room,
    timeline: Arc<Timeline>,
    room_id: String,
    generation: u64,
    events: crate::matrix::MatrixEventTx,
    thread: Option<String>,
    read_marks: threads::ReadMarks,
    detached: Option<DetachedForward>,
    ignored: watch::Receiver<IgnoredSet>,
    mut own_refresh: watch::Receiver<u64>,
    own_room_names: super::people::OwnRoomNames,
    bridges: super::bridge::BridgeStates,
    bridge_fetcher: Option<super::bridge::BridgeFetcher>,
    left: super::left::LeftRooms,
    ended_polls: polls::EndedRx,
    ctl: UnboundedReceiver<ForwardCtl>,
) {
    if !is_joined(&room, &left) {
        return;
    }
    let in_thread = thread.is_some();
    let own = room.own_user_id().to_owned();
    let (items, changes) = timeline.subscribe().await;
    let (live_counter, live_changes) = match detached.as_ref().and_then(|d| d.live.as_ref()) {
        Some(live) => {
            let (live_items, changes) = live.subscribe().await;
            (
                Some(LiveTailCounter::new(live_items)),
                Some(Box::pin(changes)),
            )
        }
        None => (None, None),
    };
    let (_typing_guard, typing) = room.subscribe_to_typing_notifications();
    // Mark current own_refresh seen before reading bridge state so any fetch completion
    // racing with `for_room` below still triggers `own_refresh.changed()` on first poll.
    let _ = own_refresh.borrow_and_update();
    let seen_lag = bridges.lag_epoch();
    let bridge = bridges.for_room(&room).await;
    let mut hooks = RoomForwardHooks {
        room: room.clone(),
        timeline,
        room_id: room_id.clone(),
        generation,
        thread,
        in_thread,
        own,
        read_marks,
        detached,
        live_counter,
        ignored: ignored.clone(),
        own_room_names,
        bridges,
        bridge,
        bridge_fetcher,
        seen_lag,
        left,
        readers: super::receipts::Names::default(),
        dedup: super::convert::EventDedup::default(),
        reuse: super::convert::Reuse::default(),
        requests: super::asked::Requests::default(),
        ended_polls,
        found: to_send::Found::default(),
        read_threads: threads::ReadThreads::default(),
        asked: HashSet::new(),
        reply_fetches: rt::JoinSet::new(),
        clear_paginators: rt::JoinSet::new(),
    };
    hooks.fetch_replies(&items);
    if !hooks.send_snapshot(&items, &events).await {
        return;
    }
    super::manage::emit_room_power(&events, &room).await;
    if events
        .send(MatrixEvent::RoomBridges {
            room_id: room_id.clone(),
            networks: hooks.bridge.networks.clone(),
        })
        .is_err()
    {
        return;
    }
    let cached_pins = room.pinned_event_ids();
    let pin_stream = room.pinned_event_ids_stream();
    let pin_room = room;
    run_forward_loop(
        hooks,
        room_id,
        events,
        items,
        changes,
        pin_stream,
        cached_pins,
        move || async move { pin_room.load_pinned_events().await.ok().flatten() },
        ignored,
        own_refresh,
        live_changes,
        Some(typing),
        ctl,
        LIVE_PAGE_DIFF_WAIT,
    )
    .await;
}

#[cfg(test)]
pub(super) mod measure;

#[cfg(test)]
pub(super) mod reuse;

#[cfg(test)]
mod failed;

#[cfg(test)]
mod order;

#[cfg(test)]
mod stopped;

#[cfg(test)]
pub(super) mod tests;
