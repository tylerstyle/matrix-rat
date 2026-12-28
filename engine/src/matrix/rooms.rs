//! Per-room work: timelines, sending, reactions, receipts, invites.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use futures::{StreamExt, pin_mut};
use matrix_sdk::ruma::api::client::receipt::create_receipt::v3::ReceiptType;
use matrix_sdk::ruma::events::poll::unstable_response::UnstablePollResponseEventContent;
use matrix_sdk::ruma::events::poll::unstable_start::{
    NewUnstablePollStartEventContent, UnstablePollStartEventContent,
};
use matrix_sdk::ruma::events::room::message::{
    RoomMessageEventContent, RoomMessageEventContentWithoutRelation,
};
use matrix_sdk::ruma::events::{AnyMessageLikeEventContent, Mentions};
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

use super::lanes::{Answer, Lanes, Turn, Why};
use super::paging::{self, PageError, Paging};
use super::safety::{IgnoredSet, is_ignored_in};
use super::{BigUploadCmd, DetachedTimeline, MatrixCmd, MatrixEvent, SdkResult, drafts, threads};
use crate::format::Outgoing;
use crate::locks::lock_or_recover;
use crate::logsafe;
use crate::model::ItemRef;
use crate::rt::{self, JoinHandle};
use crate::time::Instant;

mod polls;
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

/// The timeline that something in a lane is sent through.
enum Wanted {
    Here(Arc<Timeline>),
    /// It is being built. (Dropped only at the end of the session.)
    Opening(oneshot::Receiver<Result<Arc<Timeline>, String>>),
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
    /// What is sent, room by room, in the order it was written in.
    lanes: Lanes,
    /// What became of the messages that went out lately.
    went: to_send::Went,
    /// Has [`Self::went`] told.
    went_listens: rt::JoinHandle<()>,
    /// How far the user has read, for what is announced late.
    read_here: super::notify::ReadHere,
    /// Has a room's send queue started once more, by the session loop.
    queues: super::send_retry::Asks,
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
        let lanes = Lanes::new(events.clone(), late_members.clone(), left.clone());
        let (went, went_listens) = to_send::Went::listen(&client);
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
            read_here: Default::default(),
            // (Nobody listens before `with_queues`.)
            queues: unbounded_channel().0,
            ended_polls: polls::Ended::default(),
            events,
        }
    }

    /// The worker's write fence: the big uploads write nothing to the store while it
    /// is up.
    pub(super) fn with_write_fence(mut self, fence: Arc<AtomicBool>) -> Self {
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
        self.lanes.set_late_members(late_members.clone());
        self.late_members = late_members;
        self
    }

    pub(super) fn with_unfenced(mut self, unfenced: super::Unfenced) -> Self {
        self.lanes.set_unfenced(unfenced);
        self
    }

    pub(super) fn with_queues(mut self, queues: super::send_retry::Asks) -> Self {
        self.queues = queues;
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
/// tasks stop all the same. The uploads' tasks stop as their sets are dropped, and a file
/// being sent is answered as not sent then.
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
            let members = timeline.clone();
            while self.member_fetches.try_join_next().is_some() {}
            self.member_fetches
                .spawn(async move { members.fetch_members().await });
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
        self.spawn_lookup(async move {
            // One that cannot be read is told later (`StoredDrafts::tell`).
            if let Err(err) = first.read(&room, thread.as_deref()).await {
                tracing::warn!(why = %logsafe::kind_any(&err), "could not load the draft");
            } else if let Some(text) = first.to_tell() {
                let _ = events.send(MatrixEvent::Draft {
                    room_id,
                    thread,
                    text,
                });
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

    /// Whatever is written in an open room goes through here or [`Self::with_active_timeline`],
    /// but for files (`upload`, `big_upload`), which take a while to be ready: the room's list of
    /// members is looked at right before (`late_members`).
    ///
    /// Looks up the room's live timeline (parking behind any in-flight build for the same
    /// view or spawning one shared off-loop build on cache miss so SQLite contention never
    /// blocks the worker loop).
    async fn with_timeline<F, Fut>(&mut self, room_id: &str, what: &'static str, work: F)
    where
        F: FnOnce(Arc<Timeline>) -> Fut + SendOutsideWasm + 'static,
        Fut: Future<Output = Result<()>> + SendOutsideWasm + 'static,
    {
        let key = threads::key(room_id, self.thread.as_deref());
        let late_members = self.late_members.clone();
        if let Some(timeline) = self.cached(&key) {
            self.spawn(what, after_a_look(late_members, timeline, work));
            return;
        }
        let work: PendingTimelineWork =
            Box::new(move |timeline| Box::pin(after_a_look(late_members, timeline, work)));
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

    /// Sends something in the room `room_id`, through its live timeline (or the one of the thread
    /// a command is being handled for): `work` runs when everything that was sent there before it
    /// is in the send queue, and the timeline is there. It gives `answer`, which says why if it
    /// does not get to run.
    fn in_lane<F, Fut>(&mut self, room_id: &str, answer: Answer, work: F)
    where
        F: FnOnce(Turn, Arc<Timeline>, Answer) -> Fut + SendOutsideWasm + 'static,
        Fut: Future<Output = ()> + SendOutsideWasm + 'static,
    {
        self.in_lane_through(None, room_id, answer, work);
    }

    /// [`Self::in_lane`], through the timeline the user looks at (see [`Self::shown_detached`]).
    fn in_lane_shown<F, Fut>(&mut self, room_id: &str, answer: Answer, work: F)
    where
        F: FnOnce(Turn, Arc<Timeline>, Answer) -> Fut + SendOutsideWasm + 'static,
        Fut: Future<Output = ()> + SendOutsideWasm + 'static,
    {
        self.in_lane_through(self.shown_detached(room_id), room_id, answer, work);
    }

    fn in_lane_through<F, Fut>(
        &mut self,
        detached: Option<Arc<Timeline>>,
        room_id: &str,
        answer: Answer,
        work: F,
    ) where
        F: FnOnce(Turn, Arc<Timeline>, Answer) -> Fut + SendOutsideWasm + 'static,
        Fut: Future<Output = ()> + SendOutsideWasm + 'static,
    {
        let refused = self.enter_lane(
            detached,
            room_id,
            1,
            answer,
            move |turn, timeline, answer| async move {
                match timeline {
                    Ok(timeline) => work(turn, timeline, answer).await,
                    Err(why) => answer.refuse(why),
                }
            },
        );
        // It says why, as it goes.
        drop(refused);
    }

    /// Puts `work` into the lane of the room `room_id`. It gets the timeline `detached`, or the
    /// live one (or the thread's, see [`Self::in_lane`]) once that is there, or why it is not.
    /// `answer` comes back at once if the room takes nothing, and says why. (`messages` is how many
    /// it is to the user.)
    fn enter_lane<F, Fut>(
        &mut self,
        detached: Option<Arc<Timeline>>,
        room_id: &str,
        messages: usize,
        mut answer: Answer,
        work: F,
    ) -> Option<Answer>
    where
        F: FnOnce(Turn, Result<Arc<Timeline>, String>, Answer) -> Fut + SendOutsideWasm + 'static,
        Fut: Future<Output = ()> + SendOutsideWasm + 'static,
    {
        // All asked before a timeline is opened for something that is not sent then.
        let room = match self.room(room_id) {
            Ok(room) if is_joined(&room, &self.left) => room.room_id().to_owned(),
            Ok(_) => {
                answer.not_sent(Why::Because(NOT_IN_THIS_ROOM.to_owned()));
                return Some(answer);
            }
            Err(err) => {
                answer.not_sent(Why::Because(format!("{err:#}")));
                return Some(answer);
            }
        };
        if let Some(why) = self.lanes.refuses(&room) {
            answer.not_sent(why);
            return Some(answer);
        }
        let root = self.thread.clone();
        let key = threads::key(room_id, root.as_deref());
        let timeline = match detached.or_else(|| self.cached(&key)) {
            Some(timeline) => Wanted::Here(timeline),
            None => {
                let (opens, opened) = oneshot::channel();
                self.park(room_id, key, Parked::Piece(opens));
                Wanted::Opening(opened)
            }
        };
        self.lanes.push(
            &room,
            root,
            messages,
            answer,
            move |mut turn, answer| async move {
                let timeline = match timeline {
                    Wanted::Here(timeline) => Ok(timeline),
                    Wanted::Opening(opened) => match turn.ready(opened).await {
                        Some(Ok(opened)) => opened,
                        // The session stopped, which the answer says.
                        Some(Err(_)) | None => return,
                    },
                };
                work(turn, timeline, answer).await;
            },
        );
        None
    }

    /// Puts `content`, which has no text to give back, into the lane of the room `room_id`: through
    /// the timeline `detached`, or the live one. The words are those of [`Self::told_alone`].
    fn alone_in_lane(
        &mut self,
        detached: Option<Arc<Timeline>>,
        room_id: &str,
        (failed, what): (&'static str, &'static str),
        content: Result<AnyMessageLikeEventContent>,
    ) {
        let answer = self.told_alone(failed, what);
        let content = match content {
            Ok(content) => content,
            Err(err) => return answer.refuse(format!("{err:#}")),
        };
        self.in_lane_through(
            detached,
            room_id,
            answer,
            move |mut turn, timeline, mut answer| async move {
                let queue = timeline.send(content);
                let queued = turn.write(timeline.room(), &mut answer, queue).await;
                tell_alone(queued.map(|queued| queued.sdk().map(|_| ())), answer);
            },
        );
    }

    /// Told once everything that was sent in the room `room_id` until now is in the send queue, or
    /// will not be. (Dropped where that cannot be said: the session stopped, or too much waits.)
    fn all_queued_so_far(&self, room_id: &str) -> oneshot::Receiver<()> {
        let (tell, told) = oneshot::channel();
        if let Ok(room) = self.room(room_id) {
            let nothing = Answer::elsewhere(self.events.clone());
            self.lanes.push(
                room.room_id(),
                None,
                0,
                nothing,
                move |_turn, _answer| async move {
                    let _ = tell.send(());
                },
            );
        }
        told
    }

    /// The answer of something that has no text to give back. `failed` begins what is said if it
    /// is not sent ("Could not vote"), `what` names it ("your vote").
    fn told_alone(&self, failed: &'static str, what: &'static str) -> Answer {
        Answer::new(self.events.clone(), move |why| match why {
            Why::Stopped => MatrixEvent::NotSent(format!(
                "{failed}: the connection stopped before it was sent"
            )),
            Why::Unsure => MatrixEvent::NotSent(format!(
                "It is not known whether {what} was sent. Look before you send it again"
            )),
            Why::Because(why) => MatrixEvent::ActionFailed(format!("{failed}: {why}")),
        })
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
            let late_members = self.late_members.clone();
            self.spawn(what, after_a_look(late_members, timeline, work));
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
            command @ (MatrixCmd::SendFiles { .. } | MatrixCmd::BigUpload(_)) => {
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
                // Answered either way: until the send queue holds the message, its text is still
                // the draft of its conversation (`App::draft_not_sent`).
                let answer = Answer::new(self.events.clone(), move |why| match why {
                    Why::Stopped => MatrixEvent::TextNotSent {
                        send,
                        reason: super::STOPPED.to_owned(),
                    },
                    Why::Unsure => MatrixEvent::TextUnsure(send),
                    Why::Because(why) => MatrixEvent::TextNotSent {
                        send,
                        reason: format!("Could not send: {why}"),
                    },
                });
                let thread = self.thread.clone();
                self.in_lane(
                    &room_id,
                    answer,
                    move |mut turn, timeline, mut answer| async move {
                        let (thread, reply_to) = (thread.as_deref(), reply_to.as_deref());
                        let made = to_send::message(&timeline, thread, &message, reply_to);
                        let queued = match turn.load("the message you answer", made).await {
                            Some(Ok(message)) => {
                                let queue = timeline.send(message.into());
                                turn.write(timeline.room(), &mut answer, queue)
                                    .await
                                    .map(|queued| queued.sdk())
                            }
                            Some(Err(err)) => Some(Err(err)),
                            None => None,
                        };
                        match queued {
                            Some(Ok(_)) => answer.give(MatrixEvent::TextQueued(send)),
                            Some(Err(err)) => {
                                tracing::warn!(why = %logsafe::kind_any(&err), "could not send");
                                answer.refuse(format!("{err:#}"));
                            }
                            None => {}
                        }
                    },
                );
            }
            MatrixCmd::Edit {
                room_id,
                item,
                message,
            } => {
                let answer = self.told_alone("Could not edit", "your change");
                let went = self.went.clone();
                self.in_lane_shown(
                    &room_id,
                    answer,
                    move |mut turn, timeline, mut answer| async move {
                        let changed = match content_without_relation(&message) {
                            Ok(new) => {
                                let new = to_send::New::Message(new);
                                change(&mut turn, &timeline, &went, &mut answer, &item, new).await
                            }
                            Err(err) => Some(Err(err)),
                        };
                        tell_alone(changed, answer);
                    },
                );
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
            } => {
                let from_room = match self.room(&from_room_id) {
                    Ok(room) => room,
                    Err(err) => {
                        let _ = self.events.send(MatrixEvent::ForwardResult {
                            to_room_id,
                            to_room_name: String::new(),
                            result: Err(err.to_string()),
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
                            result: Err(err.to_string()),
                        });
                        return;
                    }
                };
                let client = self.client.clone();
                let events = self.events.clone();
                let budget = self.media.budget_handle();
                let late_members = self.late_members.clone();
                let events_fail = events.clone();
                let to_room_id_fail = to_room_id.clone();
                self.spawn_action(async move {
                    crate::reply_guard::run_or_reply_on_panic(
                        "rooms::forward_message",
                        async move {
                            let raw_name = super::room_display_name(&to_room);
                            let to_room_name = crate::text::sanitize_line(&raw_name);
                            late_members.before_sending(&to_room).await;
                            let result = super::moderation::forward_message(
                                &client,
                                &from_room,
                                &to_room,
                                &event_id,
                                budget.as_ref(),
                            )
                            .await;
                            let _ = events.send(MatrixEvent::ForwardResult {
                                to_room_id,
                                to_room_name,
                                result,
                            });
                        },
                        move || {
                            let _ = events_fail.send(MatrixEvent::ForwardResult {
                                to_room_id: to_room_id_fail,
                                to_room_name: String::new(),
                                result: Err("Could not forward that message.".to_owned()),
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
                let events = self.events.clone();
                self.member_fetches.spawn(async move {
                    if let Some(event) = load_room_members(room, room_id).await {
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
                    && let Err(err) = drafts::forget(&self.client, &room_id, &threads).await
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
                let queues = self.queues.clone();
                self.spawn(what, async move {
                    timeline
                        .toggle_reaction_with_extra_content(&target?, &key, extra)
                        .await
                        .sdk()?;
                    if ours == Some(true) {
                        // Taking back a reaction that failed aborts it, which only wakes
                        // the room's queue: after a failure taken as passing it is
                        // stopped, and what was held up behind it would wait for ever.
                        start_queue(&queues, &timeline);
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
                let queues = self.queues.clone();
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
                            // was held up behind it would wait for ever.
                            start_queue(&queues, &timeline);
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
                let queues = self.queues.clone();
                self.with_active_timeline(
                    &room_id,
                    "Could not retry",
                    move |timeline| async move {
                        let wanted = item_id(&item)?;
                        let mut tried = false;
                        for target in failed_parts(&timeline, &wanted, true).await {
                            tried |= timeline.retry_send(&wanted, target).await.sdk()?;
                        }
                        if !tried {
                            bail!(NOTHING_WAITS);
                        }
                        // The SDK stops a room's queue after a failure it takes as
                        // passing, such as a network error (matrix-sdk 0.21.0; not after
                        // the others); nothing would be tried again without this.
                        start_queue(&queues, &timeline);
                        Ok(())
                    },
                )
                .await;
            }
            MatrixCmd::Discard { room_id, item } => {
                let queues = self.queues.clone();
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
                        // passing it is stopped, and what waits behind would stay there.
                        start_queue(&queues, &timeline);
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
                let messages = files.len();
                let batch = self.uploads.batch(super::upload::Sent {
                    send,
                    files,
                    metadata,
                    caption,
                    thread: self.thread.clone(),
                    reply_to,
                    noted: noted.clone(),
                });
                let answer = batch.answer();
                let work = |turn, timeline, answer| batch.run(turn, timeline, answer);
                if let Some(refused) = self.enter_lane(None, &room_id, messages, answer, work) {
                    // The app is told once their notes are gone.
                    if let Some(noted) = noted {
                        noted.forget_all().await;
                    }
                    drop(refused);
                }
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
                    self.big_uploads.start(start, timeline, lanes).await;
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
                self.big_uploads.cancel(upload).await;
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
                let words = ("Could not send sticker", "the sticker");
                self.alone_in_lane(None, &room_id, words, sticker.map(Into::into));
            }
            MatrixCmd::SendPoll {
                room_id,
                question,
                answers,
                disclosed,
                max_selections,
            } => {
                let poll = poll_start_block(&question, &answers, disclosed, max_selections);
                let poll = poll.map(|(block, fallback)| {
                    let poll = NewUnstablePollStartEventContent::plain_text(fallback, block);
                    UnstablePollStartEventContent::New(poll).into()
                });
                let words = ("Could not start poll", "the poll");
                self.alone_in_lane(None, &room_id, words, poll);
            }
            MatrixCmd::EditPoll {
                room_id,
                item,
                question,
                answers,
                disclosed,
                max_selections,
            } => {
                let answer = self.told_alone("Could not edit poll", "your change of the poll");
                let went = self.went.clone();
                self.in_lane_shown(
                    &room_id,
                    answer,
                    move |mut turn, timeline, mut answer| async move {
                        let new = poll_start_block(&question, &answers, disclosed, max_selections);
                        let changed = match new {
                            Ok((block, fallback)) => {
                                let new = to_send::New::Poll { fallback, block };
                                change(&mut turn, &timeline, &went, &mut answer, &item, new).await
                            }
                            Err(err) => Some(Err(err)),
                        };
                        tell_alone(changed, answer);
                    },
                );
            }
            MatrixCmd::VotePoll {
                room_id,
                poll_event_id,
                answers,
            } => {
                let vote = EventId::parse(&poll_event_id)
                    .map(|poll| UnstablePollResponseEventContent::new(answers, poll).into())
                    .map_err(|_| anyhow!("invalid poll event id"));
                let shown = self.shown_detached(&room_id);
                let words = ("Could not vote", "your vote");
                self.alone_in_lane(shown, &room_id, words, vote);
            }
            MatrixCmd::EndPoll {
                room_id,
                poll_event_id,
            } => {
                let before = self.all_queued_so_far(&room_id);
                let ended = self.ended_polls.clone();
                let late_members = self.late_members.clone();
                self.with_active_timeline(
                    &room_id,
                    "Could not end poll",
                    move |timeline| async move {
                        let poll_id = EventId::parse(&poll_event_id)
                            .map_err(|_| anyhow!("invalid poll event id"))?;
                        polls::end(&timeline, &poll_id, before, &late_members).await?;
                        ended.add(poll_event_id);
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

/// Changes `item`, a message of ours that `timeline` shows, into `new`: in the send queue where it
/// waits there still, else with a message about it. `None` if the session stopped before that was
/// done, which `answer` says.
async fn change(
    turn: &mut Turn,
    timeline: &Timeline,
    went: &to_send::Went,
    answer: &mut Answer,
    item: &ItemRef,
    new: to_send::New,
) -> Option<Result<()>> {
    let mut gone = false;
    loop {
        let made = to_send::change(timeline, went, item, new.clone(), gone);
        let written = match turn.load("the message you changed", made).await? {
            Ok(to_send::Change::Sent(change)) => {
                let queue = timeline.send(change);
                let queued = turn.write(timeline.room(), answer, queue).await?;
                return Some(queued.sdk().map(|_| ()));
            }
            Ok(to_send::Change::Waits(handle, new)) => {
                turn.write(timeline.room(), answer, handle.edit(new))
                    .await?
            }
            Err(err) => return Some(Err(err)),
        };
        match written.sdk() {
            Ok(true) => return Some(Ok(())),
            // It went out in the meantime, and so the change was not written.
            Ok(false) => {
                answer.nothing_written();
                gone = true;
            }
            Err(err) => return Some(Err(err)),
        }
    }
}

/// Answers for something that has no text to give back ([`Timelines::told_alone`]): nothing if it
/// is `queued`.
fn tell_alone(queued: Option<Result<()>>, answer: Answer) {
    match queued {
        Some(Ok(())) => answer.done(),
        Some(Err(err)) => {
            tracing::warn!(why = %logsafe::kind_any(&err), "could not send");
            answer.refuse(format!("{err:#}"));
        }
        // The answer knows.
        None => {}
    }
}

/// `work`, once the list of members was looked at that what it writes is encrypted for.
async fn after_a_look<Fut>(
    late_members: super::late_members::LateMembers,
    timeline: Arc<Timeline>,
    work: impl FnOnce(Arc<Timeline>) -> Fut,
) -> Result<()>
where
    Fut: Future<Output = Result<()>>,
{
    late_members.before_queueing(timeline.room()).await;
    work(timeline).await
}

/// Has the send queue of the timeline's room started by the session loop, after something in
/// it was tried again or taken back: not while the session is paused, nor before the room list
/// is up to date (see `send_retry::Starter`).
fn start_queue(queues: &super::send_retry::Asks, timeline: &Timeline) {
    let _ = queues.send(vec![timeline.room().room_id().to_owned()]);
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

async fn load_room_members(room: Room, room_id: String) -> Option<MatrixEvent> {
    let raw_members = if room.are_members_synced() {
        room.members_no_sync(RoomMemberships::JOIN).await
    } else {
        room.members(RoomMemberships::JOIN).await
    };
    let raw_members = match raw_members {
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
    messages
}

/// Marks our messages still on their way as held up when something in the room could
/// not be sent: a failure blocks the room's send queue (one the server refused) or
/// stops it (one taken as passing), so nothing after it goes out until it is tried
/// again or discarded. Done on the whole list after [`Reuse`](super::convert::Reuse):
/// whether a message is held depends on other items, and a message `Reuse` hands back
/// unchanged must still follow them. Only what is loaded is seen.
fn mark_held(messages: &mut [crate::model::Message]) {
    let blocked = messages.iter().any(crate::model::Message::failed_any);
    for message in messages {
        message.held = blocked && message.own && message.state == crate::model::SendState::Sending;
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
        events.send(self.snapshot(items, marks, messages)).is_ok()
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
pub(super) mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use super::ForwardHooks;

    /// The "marked as unread" requests go out one after the other; one that a
    /// server answers with "slow down, for ten minutes" ends after its budget, says so,
    /// and the next goes out. Before, the SDK waited the ten minutes (and then again), and
    /// every mark behind it with it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_mark_the_server_holds_back_does_not_hold_up_the_next() {
        use serde_json::json;

        use super::{MatrixEvent, UnreadFlags};
        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;

        let rooms = json!({ "join": {
            "!slow:localhost": fake::joined(false, vec![]),
            "!fast:localhost": fake::joined(false, vec![]),
        } });
        let server = fake::Server::answering(
            rooms,
            Box::new(|request| {
                (request.method == "PUT"
                    && request.path.contains("account_data")
                    && request.path.contains("slow"))
                .then(|| {
                    fake::Reply::Status(
                        429,
                        r#"{"errcode":"M_LIMIT_EXCEEDED","error":"slow down","retry_after_ms":600000}"#
                            .to_owned(),
                    )
                })
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let room = |id: &str| {
            client
                .get_room(<&matrix_sdk::ruma::RoomId>::try_from(id).unwrap())
                .unwrap()
        };
        let (events, mut told) = crate::matrix::matrix_event_channel();
        let flags = UnreadFlags::start_within(events, LeftRooms::default(), Duration::from_secs(1));
        flags.set(room("!slow:localhost"), true);
        flags.set(room("!fast:localhost"), true);

        let marks = |server: &fake::Server, room: &str| {
            server
                .requests()
                .iter()
                .filter(|request| {
                    request.method == "PUT"
                        && request.path.contains("account_data")
                        && request.path.contains(room)
                })
                .count()
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            while marks(&server, "fast") == 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the next mark goes out after the budget of the one held back");
        assert_eq!(marks(&server, "slow"), 1, "no second try within the budget");
        match told.try_recv() {
            Ok(MatrixEvent::ActionFailed(text)) => {
                assert_eq!(
                    text,
                    "Could not mark the room as unread: the server did not answer in time"
                );
            }
            other => panic!("{other:?}"),
        }
        flags.stop();
    }

    /// A page of newer messages of a detached slice that could not be loaded is told as
    /// such, and leaves the slice's end as it was; before, it marked the end, and the
    /// slice stayed short of the newer messages until it was opened again.
    #[test]
    fn a_failed_page_of_newer_messages_is_not_the_end_of_the_slice() {
        use super::{MatrixEvent, PageError, forward_answer};

        let (failed, end) = forward_answer(7, Err(PageError::TimedOut));
        assert!(matches!(
            failed,
            MatrixEvent::PaginateFailed {
                generation: 7,
                newer: true
            }
        ));
        assert_eq!(end, None);
        let (loaded, end) = forward_answer(7, Ok(false));
        assert!(matches!(
            loaded,
            MatrixEvent::PaginatedForwards {
                generation: 7,
                reached_end: false
            }
        ));
        assert_eq!(end, Some(false));
    }

    /// A page of older messages with no answer within its budget fails, where the
    /// browser used to wait for good, and is told as a failed page: never as the start
    /// of the room (which a failure was: older history stayed out of reach until the
    /// room was opened again, and an empty room opened offline said "No messages yet.").
    /// No diff of the timeline follows it, so its answer waits for none, and a slice's
    /// start stays as it was.
    #[tokio::test]
    async fn a_page_of_older_messages_with_no_answer_in_its_budget_fails_and_is_not_the_start() {
        use super::{MatrixEvent, PageError, paging};

        let began = crate::time::Instant::now();
        let silent = paging::within(Duration::from_millis(50), std::future::pending()).await;
        assert!(began.elapsed() < Duration::from_secs(2));
        assert!(matches!(silent, Err(PageError::TimedOut)));

        for live in [true, false] {
            let start = Arc::new(AtomicBool::new(true));
            let began = crate::time::Instant::now();
            let (answer, fence) = super::paginate_back_with_fence(
                live,
                || true,
                || async { Some("$e1".to_owned()) },
                || paging::within(Duration::from_millis(50), std::future::pending()),
                (!live).then(|| Arc::clone(&start)),
                7,
            )
            .await;
            assert!(began.elapsed() < Duration::from_secs(2));
            assert!(
                matches!(
                    answer,
                    MatrixEvent::PaginateFailed {
                        generation: 7,
                        newer: false
                    }
                ),
                "{answer:?}"
            );
            assert_eq!(fence, None, "no diff follows a failed page");
            assert!(start.load(Ordering::Acquire), "the slice's start as it was");
        }
    }

    /// The picker's choice becomes an `m.sticker` event: the pack's address and what
    /// it says about the file, with the name, made safe, as the event's text.
    #[test]
    fn a_sticker_of_a_pack_becomes_a_sticker_event() {
        use matrix_sdk::ruma::events::sticker::StickerMediaSource;

        let url = "mxc://example.org/crab";
        let content = super::sticker_content(
            "Waving crab",
            url.to_owned(),
            Some((128, 96)),
            Some(4096),
            Some("image/gif".to_owned()),
        )
        .unwrap();
        assert_eq!(content.body, "Waving crab");
        assert!(matches!(&content.source, StickerMediaSource::Plain(sent) if sent.as_str() == url));
        let sent = serde_json::to_value(&content).unwrap();
        assert_eq!(sent["body"], "Waving crab");
        assert_eq!(sent["url"], url);
        assert_eq!(sent["info"]["w"], 128);
        assert_eq!(sent["info"]["h"], 96);
        assert_eq!(sent["info"]["size"], 4096);
        assert_eq!(sent["info"]["mimetype"], "image/gif");

        // A pack that says nothing about the file, or a size no event can hold: the
        // sticker goes without them.
        let bare =
            super::sticker_content("crab", url.to_owned(), None, Some(u64::MAX), None).unwrap();
        assert!(bare.info.width.is_none() && bare.info.height.is_none());
        assert!(bare.info.size.is_none() && bare.info.mimetype.is_none());

        // The name is the pack's, which someone else may have written.
        let hostile = super::sticker_content(
            "crab\u{1b}[2J\r\nsecond\u{202e}",
            url.to_owned(),
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(hostile.body, "crab[2J second");

        // What is no `mxc://` address is not sent.
        for bad in ["", "mxc://", "https://example.org/crab", "example.org/crab"] {
            assert!(
                super::sticker_content("crab", bad.to_owned(), None, None, None).is_err(),
                "{bad}"
            );
        }
    }

    /// A4-2: When `pin_stream` terminates (`None`), `next_diff_or_pin` disables the pin
    /// branch instead of re-polling `Ready(None)` in a 100% CPU busy loop.
    #[tokio::test]
    async fn finite_pin_stream_ending_does_not_busy_spin() {
        use std::pin::Pin;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::task::{Context, Poll};

        use futures::stream;
        use matrix_sdk_ui::eyeball_im::VectorDiff;

        struct CountingPinStream {
            polls: Arc<AtomicUsize>,
            yielded: bool,
            ended: bool,
        }

        impl futures::Stream for CountingPinStream {
            type Item = Vec<String>;

            fn poll_next(
                mut self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
            ) -> Poll<Option<Self::Item>> {
                assert!(
                    !self.ended,
                    "CountingPinStream must never be polled again after returning None"
                );
                self.polls.fetch_add(1, Ordering::SeqCst);
                if !self.yielded {
                    self.yielded = true;
                    Poll::Ready(Some(vec!["$p1".to_owned()]))
                } else {
                    self.ended = true;
                    Poll::Ready(None)
                }
            }
        }

        let polls = Arc::new(AtomicUsize::new(0));
        let changes = stream::pending::<Vec<VectorDiff<u32>>>();
        futures::pin_mut!(changes);
        let pin_stream = CountingPinStream {
            polls: Arc::clone(&polls),
            yielded: false,
            ended: false,
        };
        futures::pin_mut!(pin_stream);
        let mut pin_open = true;
        let mut initial_pins: Option<tokio::sync::oneshot::Receiver<Vec<String>>> = None;
        let (_ctl_tx, mut ctl_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut ctl_open = true;

        let first = super::next_diff_or_pin(
            &mut changes,
            None,
            &mut pin_stream,
            &mut pin_open,
            &mut initial_pins,
            &mut ctl_rx,
            &mut ctl_open,
        )
        .await;
        assert!(
            matches!(first, super::DiffPinEvent::Pinned(ref ids) if ids == &["$p1"]),
            "expected initial pin update"
        );
        assert!(pin_open);

        // Next call sees `None` from `pin_stream`, flips `pin_open = false`, and parks on
        // the pending `changes` stream without spinning (if `pin_open` were broken,
        // `CountingPinStream` would panic immediately instead of hanging `cargo test`).
        let parked = tokio::time::timeout(
            Duration::from_millis(30),
            super::next_diff_or_pin(
                &mut changes,
                None,
                &mut pin_stream,
                &mut pin_open,
                &mut initial_pins,
                &mut ctl_rx,
                &mut ctl_open,
            ),
        )
        .await;
        assert!(
            parked.is_err(),
            "expected loop to park once pin_stream ended"
        );
        assert!(!pin_open, "pin_open must flip false when pin_stream ends");
        assert_eq!(
            polls.load(Ordering::SeqCst),
            2,
            "ended pin_stream must never be polled again after returning None"
        );
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum TestForwardItem {
        Event(String),
        VirtualStart,
    }

    struct TestForwardHooks {
        room_id: String,
        generation: u64,
        joined: Arc<AtomicBool>,
        snapshots: Option<tokio::sync::mpsc::UnboundedSender<Vec<TestForwardItem>>>,
        ignored_flushes: Arc<std::sync::atomic::AtomicUsize>,
        own_refresh_flushes: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl TestForwardHooks {
        fn new(generation: u64) -> Self {
            Self {
                room_id: "!r:example.org".to_owned(),
                generation,
                joined: Arc::new(AtomicBool::new(true)),
                snapshots: None,
                ignored_flushes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                own_refresh_flushes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }
        }

        fn send_timeline(
            &self,
            items: &matrix_sdk_ui::eyeball_im::Vector<TestForwardItem>,
            events: &crate::matrix::MatrixEventTx,
        ) -> bool {
            if let Some(tx) = &self.snapshots {
                let _ = tx.send(items.iter().cloned().collect());
            }
            let messages = items
                .iter()
                .filter_map(|item| match item {
                    TestForwardItem::Event(id) => Some(crate::model::Message {
                        id: id.clone(),
                        body: id.clone(),
                        ..crate::model::Message::default()
                    }),
                    TestForwardItem::VirtualStart => None,
                })
                .collect();
            events
                .send(crate::matrix::MatrixEvent::Timeline {
                    room_id: self.room_id.clone(),
                    generation: self.generation,
                    messages,
                    reached_start: self.has_start(items),
                    detached: None,
                })
                .is_ok()
        }
    }

    impl super::ForwardHooks for TestForwardHooks {
        type Item = TestForwardItem;
        type PinId = String;
        type LiveDiff = ();
        type Typing = ();

        fn is_joined(&self) -> bool {
            self.joined.load(Ordering::Acquire)
        }

        fn has_start(&self, items: &matrix_sdk_ui::eyeball_im::Vector<Self::Item>) -> bool {
            items
                .iter()
                .any(|item| matches!(item, TestForwardItem::VirtualStart))
        }

        fn first_event(
            &self,
            items: &matrix_sdk_ui::eyeball_im::Vector<Self::Item>,
        ) -> Option<String> {
            items.iter().find_map(|item| match item {
                TestForwardItem::Event(id) => Some(id.clone()),
                TestForwardItem::VirtualStart => None,
            })
        }

        async fn emit_snapshot(
            &mut self,
            items: &matrix_sdk_ui::eyeball_im::Vector<Self::Item>,
            _diff_flush: Option<(bool, bool)>,
            events: &crate::matrix::MatrixEventTx,
        ) -> bool {
            self.send_timeline(items, events)
        }

        async fn on_ignored_changed(
            &mut self,
            items: &matrix_sdk_ui::eyeball_im::Vector<Self::Item>,
            pending_flush: Option<(bool, bool)>,
            events: &crate::matrix::MatrixEventTx,
        ) -> bool {
            if pending_flush.is_some() {
                self.ignored_flushes.fetch_add(1, Ordering::SeqCst);
            }
            self.send_timeline(items, events)
        }

        async fn on_own_refresh(
            &mut self,
            items: &matrix_sdk_ui::eyeball_im::Vector<Self::Item>,
            pending_flush: Option<(bool, bool)>,
            events: &crate::matrix::MatrixEventTx,
        ) -> bool {
            if pending_flush.is_some() {
                self.own_refresh_flushes.fetch_add(1, Ordering::SeqCst);
            }
            self.send_timeline(items, events)
        }
    }

    /// The timeline's changes (the open one's and the live one's) and the pins keep a
    /// waker on every poll that finds nothing (eyeball's `Subscriber` behind them): the
    /// turns of the loop for something else (a refresh of names here; typing in a busy
    /// room) must not reach them, and what they bring afterwards still comes through.
    #[tokio::test]
    async fn the_forward_loop_leaves_the_timeline_no_waker_for_turns_it_did_not_wake() {
        use crate::wakers::testing::keeper;
        use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
        use tokio::sync::mpsc::unbounded_channel;
        use tokio::sync::watch;

        let (diffs, changes) = keeper::<Vec<VectorDiff<TestForwardItem>>>();
        let (pins, pin_stream) = keeper::<Vec<String>>();
        let (live, live_changes) = keeper::<()>();
        let (snap_tx, mut snap_rx) = unbounded_channel::<Vec<TestForwardItem>>();
        let (_ctl_tx, ctl_rx) = unbounded_channel();
        let (events_tx, _events_rx) = crate::matrix::matrix_event_channel();
        let (_ignored_tx, ignored_rx) = watch::channel(0u64);
        let (own_tx, own_rx) = watch::channel(0u64);
        let mut hooks = TestForwardHooks::new(1);
        hooks.snapshots = Some(snap_tx);
        let forwarder = tokio::spawn(super::run_forward_loop(
            hooks,
            "!r:example.org".to_owned(),
            events_tx,
            Vector::new(),
            changes,
            pin_stream,
            Some(Vec::<String>::new()),
            || async { None },
            ignored_rx,
            own_rx,
            Some(live_changes),
            None,
            ctl_rx,
            super::LIVE_PAGE_DIFF_WAIT,
        ));

        for turn in 1..=50u64 {
            own_tx.send(turn).unwrap();
            assert!(snap_rx.recv().await.is_some(), "the refresh was told");
            assert!(
                diffs.kept() <= 1,
                "the timeline's changes kept {} wakers after {turn} turns",
                diffs.kept()
            );
            assert!(
                pins.kept() <= 1,
                "the pins kept {} wakers after {turn} turns",
                pins.kept()
            );
            assert!(
                live.kept() <= 1,
                "the live timeline's changes kept {} wakers after {turn} turns",
                live.kept()
            );
        }

        diffs.give(vec![VectorDiff::PushBack {
            value: TestForwardItem::Event("$late".to_owned()),
        }]);
        let late = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(items) = snap_rx.recv().await {
                if items.contains(&TestForwardItem::Event("$late".to_owned())) {
                    return true;
                }
            }
            false
        })
        .await;
        assert_eq!(late, Ok(true), "what the timeline brought was not told");
        forwarder.abort();
    }

    /// 500 back-to-back diffs (including mixed Insert/Remove/Reset) driven through
    /// `run_forward_loop` are drained without waiting and coalesced over
    /// `TIMELINE_SETTLE` into < 10 snapshots with the exact final timeline state,
    /// flushing on `Flush` and `ChangesClosed`.
    #[tokio::test]
    async fn forward_coalesces_500_diff_burst_into_few_snapshots_with_exact_final_state() {
        use futures::stream;
        use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
        use tokio::sync::mpsc::unbounded_channel;
        use tokio::sync::watch;

        async fn run_burst(yield_each: bool) -> Vec<Vec<TestForwardItem>> {
            let (diff_tx, diff_rx) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
            let (snap_tx, mut snap_rx) = unbounded_channel::<Vec<TestForwardItem>>();
            let (_ctl_tx, ctl_rx) = unbounded_channel();
            let (events_tx, _events_rx) = crate::matrix::matrix_event_channel();
            let (_ignored_tx, ignored_rx) = watch::channel(0u64);
            let (_own_tx, own_rx) = watch::channel(0u64);

            let mut hooks = TestForwardHooks::new(1);
            hooks.snapshots = Some(snap_tx);
            let forwarder =
                tokio::spawn(async move {
                    let changes = stream::unfold(diff_rx, |mut rx| async move {
                        rx.recv().await.map(|v| (v, rx))
                    });
                    super::run_forward_loop(
                        hooks,
                        "!r:example.org".to_owned(),
                        events_tx,
                        Vector::new(),
                        changes,
                        stream::pending::<Vec<String>>(),
                        Some(Vec::<String>::new()),
                        || async { None },
                        ignored_rx,
                        own_rx,
                        None::<stream::Pending<()>>,
                        None,
                        ctl_rx,
                        super::LIVE_PAGE_DIFF_WAIT,
                    )
                    .await;
                });

            for i in 0..500u32 {
                diff_tx
                    .send(vec![VectorDiff::PushBack {
                        value: TestForwardItem::Event(format!("$e{i}")),
                    }])
                    .unwrap();
                if yield_each {
                    tokio::task::yield_now().await;
                }
            }
            // Mixed Insert / Remove burst at the tail to verify exact ordering.
            diff_tx
                .send(vec![
                    VectorDiff::Insert {
                        index: 0,
                        value: TestForwardItem::Event("$tmp".to_owned()),
                    },
                    VectorDiff::Remove { index: 0 },
                ])
                .unwrap();
            // Consumer pauses 50 ms before draining, then stream closes.
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(diff_tx);
            forwarder.await.unwrap();

            let mut snapshots = Vec::new();
            while let Ok(snap) = snap_rx.try_recv() {
                snapshots.push(snap);
            }
            snapshots
        }

        let expected: Vec<TestForwardItem> = (0..500u32)
            .map(|i| TestForwardItem::Event(format!("$e{i}")))
            .collect();

        // 1. Queued burst (drained without waiting).
        let queued = run_burst(false).await;
        assert!(
            !queued.is_empty() && queued.len() < 10,
            "expected < 10 snapshots for 500 queued diffs, got {}",
            queued.len()
        );
        assert_eq!(queued.last().unwrap(), &expected);

        // 2. Yielded per-diff burst (`TimelineDue` settle window coalescing).
        let yielded = run_burst(true).await;
        assert!(
            !yielded.is_empty() && yielded.len() < 10,
            "expected < 10 snapshots for 500 yielded diffs, got {}",
            yielded.len()
        );
        assert_eq!(yielded.last().unwrap(), &expected);
    }

    /// When `Paginated` arrives 5 ms after a held diff (well inside the 20 ms
    /// `TIMELINE_SETTLE` window), routing it through `ForwardCtl::FlushAndEmit` in
    /// `run_forward_loop` flushes the held `Timeline` snapshot strictly BEFORE `Paginated`
    /// reaches the UI. Also verifies direct post-settle ready-diff flushing and
    /// `ChangesClosed` flushing.
    #[tokio::test]
    async fn held_timeline_snapshot_flushes_strictly_before_paginated_answer() {
        use futures::stream;
        use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
        use tokio::sync::mpsc::unbounded_channel;
        use tokio::sync::watch;

        let (diff_tx, diff_rx) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
        let (ctl_tx, ctl_rx) = unbounded_channel();
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let (_ignored_tx, ignored_rx) = watch::channel(0u64);
        let (_own_tx, own_rx) = watch::channel(0u64);

        let forwarder = tokio::spawn(async move {
            let changes =
                stream::unfold(
                    diff_rx,
                    |mut rx| async move { rx.recv().await.map(|v| (v, rx)) },
                );
            super::run_forward_loop(
                TestForwardHooks::new(1),
                "!r:example.org".to_owned(),
                events_tx,
                Vector::new(),
                changes,
                stream::pending::<Vec<String>>(),
                Some(Vec::<String>::new()),
                || async { None },
                ignored_rx,
                own_rx,
                None::<stream::Pending<()>>,
                None,
                ctl_rx,
                super::LIVE_PAGE_DIFF_WAIT,
            )
            .await;
        });

        // Initial cached pins emit on start-up.
        let init_pins = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            init_pins,
            crate::matrix::MatrixEvent::PinnedEvents { .. }
        ));

        // 1. First diff emits immediately (starts the 20 ms settle window).
        diff_tx
            .send(vec![VectorDiff::PushBack {
                value: TestForwardItem::Event("$e1".to_owned()),
            }])
            .unwrap();
        let first = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            first,
            crate::matrix::MatrixEvent::Timeline { ref messages, .. } if messages.len() == 1
        ));

        // 2. Second diff lands right after (held inside 20 ms settle window).
        diff_tx
            .send(vec![VectorDiff::PushBack {
                value: TestForwardItem::Event("$e2".to_owned()),
            }])
            .unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;

        // 3. `Paginated` arrives 5 ms after the held diff -> MUST flush Timeline(len=2) FIRST!
        ctl_tx
            .send(super::ForwardCtl::FlushAndEmit {
                event: crate::matrix::MatrixEvent::Paginated {
                    generation: 1,
                    reached_start: false,
                },
                wait_for_diff: None,
            })
            .unwrap();

        let second = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let third = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(
                second,
                crate::matrix::MatrixEvent::Timeline { ref messages, .. } if messages.len() == 2
            ),
            "held Timeline snapshot must arrive BEFORE Paginated, got {second:?}"
        );
        assert!(
            matches!(
                third,
                crate::matrix::MatrixEvent::Paginated {
                    generation: 1,
                    reached_start: false,
                }
            ),
            "expected Paginated immediately after flushed Timeline, got {third:?}"
        );

        // 4. Deterministic step: after the settle window expires (`due.pending() == false`),
        // call `handle_forward_stream_event(DiffPinEvent::Ctl)` directly with a ready diff
        // already buffered in `changes`. It MUST flush the drained diff's Timeline snapshot
        // strictly before the Paginated answer.
        {
            let (d_tx, d_rx) = unbounded_channel::<Vec<VectorDiff<u32>>>();
            let direct_changes =
                stream::unfold(
                    d_rx,
                    |mut rx| async move { rx.recv().await.map(|v| (v, rx)) },
                );
            futures::pin_mut!(direct_changes);
            let mut items: Vector<u32> = Vector::new();
            let mut due = super::TimelineDue::default();
            let mut deferred = None;
            let t0 = crate::time::Instant::now();
            assert!(due.note(t0, false, false));
            let _ = due.take_emitted(t0);
            let t1 = t0 + super::TIMELINE_SETTLE + Duration::from_millis(10);
            d_tx.send(vec![VectorDiff::PushBack { value: 3 }]).unwrap();
            let step = super::handle_forward_stream_event::<u32, _, Vec<String>>(
                super::DiffPinEvent::Ctl(super::ForwardCtl::FlushAndEmit {
                    event: crate::matrix::MatrixEvent::Paginated {
                        generation: 1,
                        reached_start: true,
                    },
                    wait_for_diff: None,
                }),
                &mut direct_changes,
                &mut items,
                &mut due,
                &mut deferred,
                |_| false,
                |items| items.front().map(ToString::to_string),
                t1,
                super::LIVE_PAGE_DIFF_WAIT,
            )
            .await;
            assert!(
                step.flush_snapshot.is_some(),
                "ready diff drained on post-settle FlushAndEmit must flush Timeline first"
            );
            assert_eq!(items.iter().copied().collect::<Vec<_>>(), vec![3]);
            assert!(matches!(
                step.emit_after.as_slice(),
                [crate::matrix::MatrixEvent::Paginated {
                    generation: 1,
                    reached_start: true,
                }]
            ));
        }

        // 5. ChangesClosed with a held diff flushes that final diff before exiting.
        diff_tx
            .send(vec![VectorDiff::PushBack {
                value: TestForwardItem::Event("$e4".to_owned()),
            }])
            .unwrap();
        drop(diff_tx);
        forwarder.await.unwrap();
        let fourth = events_rx
            .try_recv()
            .expect("ChangesClosed must flush held diff");
        assert!(matches!(
            fourth,
            crate::matrix::MatrixEvent::Timeline { ref messages, .. } if messages.len() == 3
        ));
    }

    /// A live back-page's `PageEffectFence` waits specifically for a change to the earliest
    /// real event item (skipping virtual items like `TimelineStart`):
    /// - an unrelated `PushBack` after `Ctl` (even past the 20 ms settle window) does NOT
    ///   release `Paginated`;
    /// - an unrelated `PushBack` already held in the settle window when `Ctl` arrives
    ///   flushes its `Timeline` while keeping `Paginated` deferred;
    /// - a ready virtual `TimelineStart` on the final page still defers `Paginated` until
    ///   the page's async `PushFront` events land 20 ms later;
    /// - page diffs that already changed the earliest event BEFORE `Ctl` release `Paginated`
    ///   immediately without waiting `LIVE_PAGE_DIFF_WAIT`;
    /// - an empty page that produces no front-event change still releases after the safety
    ///   backstop without wedging.
    #[tokio::test]
    async fn live_page_fence_waits_for_front_event_ignores_unrelated_diffs_handles_final_page_and_pre_ctl_diffs()
     {
        use futures::stream;
        use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
        use tokio::sync::mpsc::unbounded_channel;
        use tokio::sync::watch;

        let (diff_tx, diff_rx) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
        let (ctl_tx, ctl_rx) = unbounded_channel();
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let (_ignored_tx, ignored_rx) = watch::channel(0u64);
        let (_own_tx, own_rx) = watch::channel(0u64);

        let mut initial_items = Vector::new();
        initial_items.push_back(TestForwardItem::Event("$e5".to_owned()));

        let forwarder = tokio::spawn(async move {
            let changes =
                stream::unfold(
                    diff_rx,
                    |mut rx| async move { rx.recv().await.map(|v| (v, rx)) },
                );
            super::run_forward_loop(
                TestForwardHooks::new(7),
                "!r:example.org".to_owned(),
                events_tx,
                initial_items,
                changes,
                stream::pending::<Vec<String>>(),
                Some(Vec::<String>::new()),
                || async { None },
                ignored_rx,
                own_rx,
                None::<stream::Pending<()>>,
                None,
                ctl_rx,
                Duration::from_secs(2),
            )
            .await;
        });

        let init_pins = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            init_pins,
            crate::matrix::MatrixEvent::PinnedEvents { .. }
        ));

        // 1. Unrelated `PushBack` arriving AFTER `Ctl` (including when its settle timer
        // fires) must NOT release the deferred `Paginated`.
        ctl_tx
            .send(super::ForwardCtl::FlushAndEmit {
                event: crate::matrix::MatrixEvent::Paginated {
                    generation: 7,
                    reached_start: false,
                },
                wait_for_diff: Some(super::PageEffectFence {
                    before_first_event: Some("$e5".to_owned()),
                }),
            })
            .unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(
            events_rx.try_recv().is_err(),
            "live Paginated must wait for front-event diff"
        );
        // Send two live PushBacks so the second exercises the 20 ms settle timer while
        // `deferred_emit` is still armed.
        diff_tx
            .send(vec![VectorDiff::PushBack {
                value: TestForwardItem::Event("$live1".to_owned()),
            }])
            .unwrap();
        diff_tx
            .send(vec![VectorDiff::PushBack {
                value: TestForwardItem::Event("$live2".to_owned()),
            }])
            .unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
        let mut saw_live_timeline = false;
        while let Ok(ev) = events_rx.try_recv() {
            assert!(
                !matches!(ev, crate::matrix::MatrixEvent::Paginated { .. }),
                "unrelated PushBack (or its settle flush) must NOT release Paginated early: {ev:?}"
            );
            if matches!(ev, crate::matrix::MatrixEvent::Timeline { .. }) {
                saw_live_timeline = true;
            }
        }
        assert!(
            saw_live_timeline,
            "unrelated PushBack must still render Timeline while Paginated waits"
        );
        // Now the back-page's PushFront arrives -> Timeline (starting with $e4) MUST land
        // strictly BEFORE Paginated!
        diff_tx
            .send(vec![VectorDiff::PushFront {
                value: TestForwardItem::Event("$e4".to_owned()),
            }])
            .unwrap();
        let ev1 = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let ev2 = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(
                ev1,
                crate::matrix::MatrixEvent::Timeline { ref messages, .. }
                    if messages.first().map(|m| m.id.as_str()) == Some("$e4")
            ),
            "Timeline with back-page front event must arrive BEFORE Paginated, got {ev1:?}"
        );
        assert!(
            matches!(
                ev2,
                crate::matrix::MatrixEvent::Paginated {
                    generation: 7,
                    reached_start: false,
                }
            ),
            "deferred Paginated must follow immediately after Timeline, got {ev2:?}"
        );

        // 2. Unrelated `PushBack` already held inside the 20 ms settle window when `Ctl`
        // arrives flushes its held Timeline but STILL defers `Paginated` until `$e3` lands.
        diff_tx
            .send(vec![VectorDiff::PushBack {
                value: TestForwardItem::Event("$live3".to_owned()),
            }])
            .unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        ctl_tx
            .send(super::ForwardCtl::FlushAndEmit {
                event: crate::matrix::MatrixEvent::Paginated {
                    generation: 7,
                    reached_start: false,
                },
                wait_for_diff: Some(super::PageEffectFence {
                    before_first_event: Some("$e4".to_owned()),
                }),
            })
            .unwrap();
        let flushed_live = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(flushed_live, crate::matrix::MatrixEvent::Timeline { .. }),
            "held live diff must flush on Ctl, got {flushed_live:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            events_rx.try_recv().is_err(),
            "flushing an unrelated held PushBack must NOT release Paginated early"
        );
        diff_tx
            .send(vec![VectorDiff::PushFront {
                value: TestForwardItem::Event("$e3".to_owned()),
            }])
            .unwrap();
        let ev3 = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let ev4 = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            ev3,
            crate::matrix::MatrixEvent::Timeline { ref messages, .. }
                if messages.first().map(|m| m.id.as_str()) == Some("$e3")
        ));
        assert!(matches!(
            ev4,
            crate::matrix::MatrixEvent::Paginated {
                generation: 7,
                reached_start: false,
            }
        ));

        // 3. Final page: a ready virtual `TimelineStart` item + async `PushFront("$e1")`
        // 20 ms later must still deliver `Timeline` (with "$e1") strictly BEFORE
        // `Paginated { reached_start: true }`.
        diff_tx
            .send(vec![VectorDiff::PushFront {
                value: TestForwardItem::VirtualStart,
            }])
            .unwrap();
        ctl_tx
            .send(super::ForwardCtl::FlushAndEmit {
                event: crate::matrix::MatrixEvent::Paginated {
                    generation: 7,
                    reached_start: true,
                },
                wait_for_diff: Some(super::PageEffectFence {
                    before_first_event: Some("$e3".to_owned()),
                }),
            })
            .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        while let Ok(ev) = events_rx.try_recv() {
            assert!(
                !matches!(ev, crate::matrix::MatrixEvent::Paginated { .. }),
                "virtual TimelineStart alone must NOT release final-page Paginated early: {ev:?}"
            );
        }
        diff_tx
            .send(vec![VectorDiff::Insert {
                index: 1,
                value: TestForwardItem::Event("$e1".to_owned()),
            }])
            .unwrap();
        let ev5 = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let ev6 = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(
                ev5,
                crate::matrix::MatrixEvent::Timeline {
                    ref messages,
                    reached_start: true,
                    ..
                } if messages.first().map(|m| m.id.as_str()) == Some("$e1")
            ),
            "final-page Timeline with oldest event must arrive BEFORE Paginated, got {ev5:?}"
        );
        assert!(matches!(
            ev6,
            crate::matrix::MatrixEvent::Paginated {
                generation: 7,
                reached_start: true,
            }
        ));

        // 4. Diffs applied BEFORE `Ctl` (after the settle window has elapsed so nothing is
        // pending or ready) release `Paginated` promptly without waiting for the 2 s backstop.
        tokio::time::sleep(Duration::from_millis(30)).await;
        diff_tx
            .send(vec![VectorDiff::Insert {
                index: 1,
                value: TestForwardItem::Event("$e0".to_owned()),
            }])
            .unwrap();
        let pre_ctl_tl = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            pre_ctl_tl,
            crate::matrix::MatrixEvent::Timeline { ref messages, .. }
                if messages.first().map(|m| m.id.as_str()) == Some("$e0")
        ));
        ctl_tx
            .send(super::ForwardCtl::FlushAndEmit {
                event: crate::matrix::MatrixEvent::Paginated {
                    generation: 7,
                    reached_start: false,
                },
                wait_for_diff: Some(super::PageEffectFence {
                    before_first_event: Some("$e1".to_owned()),
                }),
            })
            .unwrap();
        let fast_ans = tokio::time::timeout(Duration::from_millis(500), events_rx.recv())
            .await
            .expect("diffs already applied before Ctl must release Paginated well before the 2 s backstop")
            .unwrap();
        assert!(matches!(
            fast_ans,
            crate::matrix::MatrixEvent::Paginated {
                generation: 7,
                reached_start: false,
            }
        ));

        drop(diff_tx);
        forwarder.await.unwrap();

        // 5. Empty page producing no front-event change still releases via the safety
        // backstop without wedging (tested with a dedicated short backstop).
        let (diff_tx2, diff_rx2) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
        let (ctl_tx2, ctl_rx2) = unbounded_channel();
        let (events_tx2, mut events_rx2) = crate::matrix::matrix_event_channel();
        let (_ignored_tx2, ignored_rx2) = watch::channel(0u64);
        let (_own_tx2, own_rx2) = watch::channel(0u64);
        let mut init2 = Vector::new();
        init2.push_back(TestForwardItem::Event("$e0".to_owned()));
        let forwarder2 = tokio::spawn(async move {
            let changes = stream::unfold(diff_rx2, |mut rx| async move {
                rx.recv().await.map(|v| (v, rx))
            });
            super::run_forward_loop(
                TestForwardHooks::new(7),
                "!r:example.org".to_owned(),
                events_tx2,
                init2,
                changes,
                stream::pending::<Vec<String>>(),
                Some(Vec::<String>::new()),
                || async { None },
                ignored_rx2,
                own_rx2,
                None::<stream::Pending<()>>,
                None,
                ctl_rx2,
                Duration::from_millis(80),
            )
            .await;
        });
        let _ = tokio::time::timeout(Duration::from_secs(1), events_rx2.recv())
            .await
            .unwrap()
            .unwrap();
        ctl_tx2
            .send(super::ForwardCtl::FlushAndEmit {
                event: crate::matrix::MatrixEvent::Paginated {
                    generation: 7,
                    reached_start: true,
                },
                wait_for_diff: Some(super::PageEffectFence {
                    before_first_event: Some("$e0".to_owned()),
                }),
            })
            .unwrap();
        let bounded = tokio::time::timeout(Duration::from_secs(1), events_rx2.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            bounded,
            crate::matrix::MatrixEvent::Paginated {
                generation: 7,
                reached_start: true,
            }
        ));
        drop(diff_tx2);
        forwarder2.await.unwrap();
    }

    /// A slow/stalled initial `load_pinned_events` fetch passed to `run_forward_loop` must
    /// NOT block loop start-up or `ForwardCtl` pagination answers, and must still emit
    /// `PinnedEvents` once the fetch resolves.
    #[tokio::test]
    async fn slow_initial_pin_load_does_not_block_forward_loop_or_pagination() {
        use futures::stream;
        use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
        use tokio::sync::mpsc::unbounded_channel;
        use tokio::sync::watch;

        let (diff_tx, diff_rx) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
        let (ctl_tx, ctl_rx) = unbounded_channel();
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let (pin_tx, pin_rx) = tokio::sync::oneshot::channel::<Vec<String>>();
        let (_ignored_tx, ignored_rx) = watch::channel(0u64);
        let (_own_tx, own_rx) = watch::channel(0u64);

        let forwarder = tokio::spawn(async move {
            let changes =
                stream::unfold(
                    diff_rx,
                    |mut rx| async move { rx.recv().await.map(|v| (v, rx)) },
                );
            super::run_forward_loop(
                TestForwardHooks::new(3),
                "!r:example.org".to_owned(),
                events_tx,
                Vector::new(),
                changes,
                stream::pending::<Vec<String>>(),
                None,
                move || async move { pin_rx.await.ok() },
                ignored_rx,
                own_rx,
                None::<stream::Pending<()>>,
                None,
                ctl_rx,
                super::LIVE_PAGE_DIFF_WAIT,
            )
            .await;
        });

        // Initial empty PinnedEvents arrives immediately without waiting on `pin_rx`.
        let init = tokio::time::timeout(Duration::from_millis(150), events_rx.recv())
            .await
            .expect("run_forward_loop must not block start-up on slow initial pin load")
            .unwrap();
        assert!(matches!(
            init,
            crate::matrix::MatrixEvent::PinnedEvents { ref ids, .. } if ids.is_empty()
        ));

        // While initial pins are still pending (simulating a 502 retry), `ForwardCtl`
        // pagination answers immediately.
        ctl_tx
            .send(super::ForwardCtl::FlushAndEmit {
                event: crate::matrix::MatrixEvent::Paginated {
                    generation: 3,
                    reached_start: false,
                },
                wait_for_diff: None,
            })
            .unwrap();
        let ev = tokio::time::timeout(Duration::from_millis(150), events_rx.recv())
            .await
            .expect("ForwardCtl must answer while initial pin fetch is still pending")
            .unwrap();
        assert!(matches!(
            ev,
            crate::matrix::MatrixEvent::Paginated {
                generation: 3,
                reached_start: false,
            }
        ));

        // When the off-startup pin fetch finishes, `PinnedEvents` surfaces cleanly.
        pin_tx.send(vec!["$pin1".to_owned()]).unwrap();
        let pin_ev = tokio::time::timeout(Duration::from_millis(150), events_rx.recv())
            .await
            .expect("initial pins must surface when ready")
            .unwrap();
        assert!(matches!(
            pin_ev,
            crate::matrix::MatrixEvent::PinnedEvents { ref ids, .. } if ids == &["$pin1"]
        ));

        drop(diff_tx);
        forwarder.await.unwrap();
    }

    /// Leaving a room while a live `Paginated` answer is deferred must flush that deferred
    /// answer before `run_forward_loop` exits so the UI pagination spinner never wedges.
    #[tokio::test]
    async fn room_left_mid_page_flushes_deferred_paginated_before_forward_exits() {
        use futures::stream;
        use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
        use tokio::sync::mpsc::unbounded_channel;
        use tokio::sync::watch;

        let (diff_tx, diff_rx) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
        let (ctl_tx, ctl_rx) = unbounded_channel();
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let (_ignored_tx, ignored_rx) = watch::channel(0u64);
        let (_own_tx, own_rx) = watch::channel(0u64);

        let hooks = TestForwardHooks::new(9);
        let joined = Arc::clone(&hooks.joined);
        let mut initial_items = Vector::new();
        initial_items.push_back(TestForwardItem::Event("$e5".to_owned()));

        let forwarder = tokio::spawn(async move {
            let changes =
                stream::unfold(
                    diff_rx,
                    |mut rx| async move { rx.recv().await.map(|v| (v, rx)) },
                );
            super::run_forward_loop(
                hooks,
                "!r:example.org".to_owned(),
                events_tx,
                initial_items,
                changes,
                stream::pending::<Vec<String>>(),
                Some(Vec::<String>::new()),
                || async { None },
                ignored_rx,
                own_rx,
                None::<stream::Pending<()>>,
                None,
                ctl_rx,
                super::LIVE_PAGE_DIFF_WAIT,
            )
            .await;
        });

        let _ = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();

        // Defer a live back-page answer.
        ctl_tx
            .send(super::ForwardCtl::FlushAndEmit {
                event: crate::matrix::MatrixEvent::Paginated {
                    generation: 9,
                    reached_start: false,
                },
                wait_for_diff: Some(super::PageEffectFence {
                    before_first_event: Some("$e5".to_owned()),
                }),
            })
            .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(events_rx.try_recv().is_err());

        // Room is left mid-page; the next stream event triggers the `!is_joined` exit.
        joined.store(false, Ordering::Release);
        diff_tx
            .send(vec![VectorDiff::PushBack {
                value: TestForwardItem::Event("$after_leave".to_owned()),
            }])
            .unwrap();

        tokio::time::timeout(Duration::from_secs(1), forwarder)
            .await
            .expect("forward loop must exit promptly once room is left")
            .unwrap();

        let flushed = tokio::time::timeout(Duration::from_millis(100), events_rx.recv())
            .await
            .expect("deferred Paginated must flush when room leaves mid-page")
            .unwrap();
        assert!(matches!(
            flushed,
            crate::matrix::MatrixEvent::Paginated {
                generation: 9,
                reached_start: false,
            }
        ));
    }

    /// On exit the forwarder sends the answer it deferred, then every answer still queued
    /// in `ctl`, in that order, and takes no more.
    #[tokio::test]
    async fn drain_ctl_on_exit_sends_the_deferred_answer_then_every_queued_one_in_order() {
        use tokio::sync::mpsc::unbounded_channel;

        let (ctl_tx, mut ctl_rx) = unbounded_channel();
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let paginated = |generation| crate::matrix::MatrixEvent::Paginated {
            generation,
            reached_start: false,
        };
        for generation in [2, 3] {
            ctl_tx
                .send(super::ForwardCtl::FlushAndEmit {
                    event: paginated(generation),
                    wait_for_diff: None,
                })
                .unwrap();
        }
        ctl_tx.send(super::ForwardCtl::FlushNow).unwrap();
        let mut deferred = Some((
            paginated(1),
            super::PageEffectFence {
                before_first_event: None,
            },
            crate::time::Instant::now(),
        ));
        super::drain_ctl_on_exit(&mut ctl_rx, &mut deferred, &events_tx);

        assert!(deferred.is_none());
        let mut sent = Vec::new();
        while let Ok(event) = events_rx.try_recv() {
            match event {
                crate::matrix::MatrixEvent::Paginated { generation, .. } => sent.push(generation),
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(sent, vec![1, 2, 3]);
        assert!(
            ctl_tx.send(super::ForwardCtl::FlushNow).is_err(),
            "nothing more is taken once the forwarder is gone"
        );
    }

    /// A plain flush (`NudgeSync`, a browser refocus) keeps a live page's deferred
    /// answer until that page's diffs are in: it never comes before them.
    #[tokio::test]
    async fn a_plain_flush_never_releases_a_page_answer_before_the_pages_diffs() {
        use futures::stream;
        use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
        use tokio::sync::mpsc::unbounded_channel;
        use tokio::sync::watch;

        let (diff_tx, diff_rx) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
        let (ctl_tx, ctl_rx) = unbounded_channel();
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let (_ignored_tx, ignored_rx) = watch::channel(0u64);
        let (_own_tx, own_rx) = watch::channel(0u64);
        let mut initial_items = Vector::new();
        initial_items.push_back(TestForwardItem::Event("$e5".to_owned()));
        let _forwarder = tokio::spawn(async move {
            let changes =
                stream::unfold(
                    diff_rx,
                    |mut rx| async move { rx.recv().await.map(|v| (v, rx)) },
                );
            super::run_forward_loop(
                TestForwardHooks::new(9),
                "!r:example.org".to_owned(),
                events_tx,
                initial_items,
                changes,
                stream::pending::<Vec<String>>(),
                Some(Vec::<String>::new()),
                || async { None },
                ignored_rx,
                own_rx,
                None::<stream::Pending<()>>,
                None,
                ctl_rx,
                Duration::from_secs(2),
            )
            .await;
        });
        let _pins = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();

        ctl_tx
            .send(super::ForwardCtl::FlushAndEmit {
                event: crate::matrix::MatrixEvent::Paginated {
                    generation: 9,
                    reached_start: false,
                },
                wait_for_diff: Some(super::PageEffectFence {
                    before_first_event: Some("$e5".to_owned()),
                }),
            })
            .unwrap();
        ctl_tx.send(super::ForwardCtl::FlushNow).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        while let Ok(event) = events_rx.try_recv() {
            assert!(
                !matches!(event, crate::matrix::MatrixEvent::Paginated { .. }),
                "a plain flush must not release the page's answer early"
            );
        }

        diff_tx
            .send(vec![VectorDiff::PushFront {
                value: TestForwardItem::Event("$e4".to_owned()),
            }])
            .unwrap();
        let first = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let second = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(
                first,
                crate::matrix::MatrixEvent::Timeline { ref messages, .. }
                    if messages.first().map(|m| m.id.as_str()) == Some("$e4")
            ),
            "the page's Timeline comes first, got {first:?}"
        );
        assert!(matches!(
            second,
            crate::matrix::MatrixEvent::Paginated { generation: 9, .. }
        ));
    }

    /// A `ForwardCtl::FlushAndEmit` still queued in `ctl` when the forwarder exits (on
    /// room-leave racing a diff in the same tick, or on a watch channel closing) is
    /// drained and emitted so `loading_older` never wedges. (The two `select!` arms race
    /// here, so this alone catches a missing drain only some of the time; the drain itself
    /// is tested deterministically in
    /// `drain_ctl_on_exit_sends_the_deferred_answer_then_every_queued_one_in_order`.)
    #[tokio::test]
    async fn queued_ctl_flush_and_emit_drains_on_every_forward_exit() {
        use futures::stream;
        use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
        use tokio::sync::mpsc::unbounded_channel;
        use tokio::sync::watch;

        // 1. Room left + diff + queued FlushAndEmit in the same tick.
        let (diff_tx, diff_rx) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
        let (ctl_tx, ctl_rx) = unbounded_channel();
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let (_ignored_tx, ignored_rx) = watch::channel(0u64);
        let (_own_tx, own_rx) = watch::channel(0u64);

        let hooks = TestForwardHooks::new(11);
        let joined = Arc::clone(&hooks.joined);
        let forwarder = tokio::spawn(async move {
            let changes =
                stream::unfold(
                    diff_rx,
                    |mut rx| async move { rx.recv().await.map(|v| (v, rx)) },
                );
            super::run_forward_loop(
                hooks,
                "!r:example.org".to_owned(),
                events_tx,
                Vector::new(),
                changes,
                stream::pending::<Vec<String>>(),
                Some(Vec::<String>::new()),
                || async { None },
                ignored_rx,
                own_rx,
                None::<stream::Pending<()>>,
                None,
                ctl_rx,
                Duration::from_secs(2),
            )
            .await;
        });
        let _ = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        // Queue a FlushAndEmit, flip joined=false, and send a diff in the same tick so
        // whichever select! arm runs first exits and MUST drain `ctl`.
        joined.store(false, Ordering::Release);
        ctl_tx
            .send(super::ForwardCtl::FlushAndEmit {
                event: crate::matrix::MatrixEvent::Paginated {
                    generation: 11,
                    reached_start: false,
                },
                wait_for_diff: None,
            })
            .unwrap();
        diff_tx
            .send(vec![VectorDiff::PushBack {
                value: TestForwardItem::Event("$kicked".to_owned()),
            }])
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), forwarder)
            .await
            .expect("forwarder must exit promptly after room leave")
            .unwrap();
        let mut saw_paginated = false;
        while let Ok(ev) = events_rx.try_recv() {
            if matches!(
                ev,
                crate::matrix::MatrixEvent::Paginated {
                    generation: 11,
                    reached_start: false,
                }
            ) {
                saw_paginated = true;
            }
        }
        assert!(
            saw_paginated,
            "queued FlushAndEmit must be drained even when diff arm sees !is_joined first"
        );

        // 2. Watch channel closes while a FlushAndEmit is queued in `ctl`.
        let (_diff_tx2, diff_rx2) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
        let (ctl_tx2, ctl_rx2) = unbounded_channel();
        let (events_tx2, mut events_rx2) = crate::matrix::matrix_event_channel();
        let (ignored_tx2, ignored_rx2) = watch::channel(0u64);
        let (_own_tx2, own_rx2) = watch::channel(0u64);
        let forwarder2 = tokio::spawn(async move {
            let changes = stream::unfold(diff_rx2, |mut rx| async move {
                rx.recv().await.map(|v| (v, rx))
            });
            super::run_forward_loop(
                TestForwardHooks::new(12),
                "!r:example.org".to_owned(),
                events_tx2,
                Vector::new(),
                changes,
                stream::pending::<Vec<String>>(),
                Some(Vec::<String>::new()),
                || async { None },
                ignored_rx2,
                own_rx2,
                None::<stream::Pending<()>>,
                None,
                ctl_rx2,
                Duration::from_secs(2),
            )
            .await;
        });
        let _ = tokio::time::timeout(Duration::from_secs(1), events_rx2.recv())
            .await
            .unwrap()
            .unwrap();
        ctl_tx2
            .send(super::ForwardCtl::FlushAndEmit {
                event: crate::matrix::MatrixEvent::Paginated {
                    generation: 12,
                    reached_start: true,
                },
                wait_for_diff: None,
            })
            .unwrap();
        drop(ignored_tx2);
        tokio::time::timeout(Duration::from_secs(1), forwarder2)
            .await
            .expect("forwarder must exit when ignored watch closes")
            .unwrap();
        let mut saw_paginated2 = false;
        while let Ok(ev) = events_rx2.try_recv() {
            if matches!(
                ev,
                crate::matrix::MatrixEvent::Paginated {
                    generation: 12,
                    reached_start: true,
                }
            ) {
                saw_paginated2 = true;
            }
        }
        assert!(
            saw_paginated2,
            "queued FlushAndEmit must be drained when ignored watch closes"
        );
    }

    /// `ignored.changed()` and `own_refresh.changed()` inside `run_forward_loop` both
    /// flush any held diff and emit a fresh `Timeline` snapshot.
    #[tokio::test]
    async fn forward_loop_flushes_pending_diffs_on_ignored_and_own_refresh() {
        use futures::stream;
        use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
        use tokio::sync::mpsc::unbounded_channel;
        use tokio::sync::watch;

        let (diff_tx, diff_rx) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
        let (_ctl_tx, ctl_rx) = unbounded_channel();
        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        let (ignored_tx, ignored_rx) = watch::channel(0u64);
        let (own_tx, own_rx) = watch::channel(0u64);

        let hooks = TestForwardHooks::new(5);
        let ignored_flushes = Arc::clone(&hooks.ignored_flushes);
        let own_refresh_flushes = Arc::clone(&hooks.own_refresh_flushes);

        let forwarder = tokio::spawn(async move {
            let changes =
                stream::unfold(
                    diff_rx,
                    |mut rx| async move { rx.recv().await.map(|v| (v, rx)) },
                );
            super::run_forward_loop(
                hooks,
                "!r:example.org".to_owned(),
                events_tx,
                Vector::new(),
                changes,
                stream::pending::<Vec<String>>(),
                Some(Vec::<String>::new()),
                || async { None },
                ignored_rx,
                own_rx,
                None::<stream::Pending<()>>,
                None,
                ctl_rx,
                super::LIVE_PAGE_DIFF_WAIT,
            )
            .await;
        });

        let _ = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();

        // 1. First diff emits immediately (starts 20 ms settle window); second diff is held.
        diff_tx
            .send(vec![VectorDiff::PushBack {
                value: TestForwardItem::Event("$e1".to_owned()),
            }])
            .unwrap();
        let first = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            first,
            crate::matrix::MatrixEvent::Timeline { ref messages, .. } if messages.len() == 1
        ));
        diff_tx
            .send(vec![VectorDiff::PushBack {
                value: TestForwardItem::Event("$e2".to_owned()),
            }])
            .unwrap();
        tokio::time::sleep(Duration::from_millis(3)).await;

        // Trigger ignored change while `$e2` is held -> flushes pending diff and emits len=2.
        ignored_tx.send(1).unwrap();
        let ev1 = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            ev1,
            crate::matrix::MatrixEvent::Timeline { ref messages, .. } if messages.len() == 2
        ));
        assert_eq!(ignored_flushes.load(Ordering::SeqCst), 1);

        // 2. Third diff is held in the fresh settle window -> own_refresh flushes it too.
        diff_tx
            .send(vec![VectorDiff::PushBack {
                value: TestForwardItem::Event("$e3".to_owned()),
            }])
            .unwrap();
        tokio::time::sleep(Duration::from_millis(3)).await;
        own_tx.send(1).unwrap();
        let ev2 = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            ev2,
            crate::matrix::MatrixEvent::Timeline { ref messages, .. } if messages.len() == 3
        ));
        assert_eq!(own_refresh_flushes.load(Ordering::SeqCst), 1);

        drop(diff_tx);
        forwarder.await.unwrap();
    }

    /// `paginate_back_with_fence` captures the earliest real event BEFORE `page_back` runs
    /// and attaches a `PageEffectFence` if and only if `page_back` succeeds on a joined
    /// live timeline (skipping detached, threaded, left, and error cases).
    #[tokio::test]
    async fn paginate_back_with_fence_captures_first_event_before_paging_and_scopes_fence_to_joined_live_rooms()
     {
        use std::sync::Mutex;

        // 1. Live + joined + Ok(false): captures BEFORE page_back mutates state.
        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let order_cap = Arc::clone(&order);
        let order_page = Arc::clone(&order);
        let (ev, fence) = super::paginate_back_with_fence(
            true,
            || true,
            move || async move {
                order_cap.lock().unwrap().push("capture");
                Some("$e5".to_owned())
            },
            move || async move {
                order_page.lock().unwrap().push("page_back");
                Ok(false)
            },
            None,
            11,
        )
        .await;
        assert_eq!(*order.lock().unwrap(), vec!["capture", "page_back"]);
        assert!(matches!(
            ev,
            crate::matrix::MatrixEvent::Paginated {
                generation: 11,
                reached_start: false,
            }
        ));
        assert_eq!(
            fence,
            Some(super::PageEffectFence {
                before_first_event: Some("$e5".to_owned()),
            })
        );

        // 2. Live + joined + Ok(true) (final page) STILL attaches fence for async events.
        let (ev, fence) = super::paginate_back_with_fence(
            true,
            || true,
            || async { Some("$e3".to_owned()) },
            || async { Ok(true) },
            None,
            12,
        )
        .await;
        assert!(matches!(
            ev,
            crate::matrix::MatrixEvent::Paginated {
                generation: 12,
                reached_start: true,
            }
        ));
        assert_eq!(
            fence,
            Some(super::PageEffectFence {
                before_first_event: Some("$e3".to_owned()),
            })
        );

        // 3. Live + left (`joined_after() == false`) omits the fence.
        let (_, fence) = super::paginate_back_with_fence(
            true,
            || false,
            || async { Some("$e3".to_owned()) },
            || async { Ok(true) },
            None,
            13,
        )
        .await;
        assert_eq!(fence, None);

        // 4. Non-live (detached/threaded) skips capture, omits fence, and updates flag.
        let detached_flag = Arc::new(AtomicBool::new(false));
        let captured = Arc::new(AtomicBool::new(false));
        let captured_check = Arc::clone(&captured);
        let (ev, fence) = super::paginate_back_with_fence(
            false,
            || true,
            move || async move {
                captured_check.store(true, Ordering::SeqCst);
                Some("$e1".to_owned())
            },
            || async { Ok(true) },
            Some(Arc::clone(&detached_flag)),
            14,
        )
        .await;
        assert!(!captured.load(Ordering::SeqCst));
        assert_eq!(fence, None);
        assert!(detached_flag.load(Ordering::Acquire));
        assert!(matches!(
            ev,
            crate::matrix::MatrixEvent::Paginated {
                generation: 14,
                reached_start: true,
            }
        ));

        // 5. Panic-cleared error reports `reached_start: false` with no fence.
        let (ev, fence) = super::paginate_back_with_fence(
            true,
            || true,
            || async { Some("$e1".to_owned()) },
            || async { Err(super::PageError::Panicked { cleared: true }) },
            None,
            15,
        )
        .await;
        assert_eq!(fence, None);
        assert!(matches!(
            ev,
            crate::matrix::MatrixEvent::Paginated {
                generation: 15,
                reached_start: false,
            }
        ));

        // 6. Non-panic timeline error reports `PaginateFailed` without setting `detached_start`.
        let err_detached = Arc::new(AtomicBool::new(false));
        let (ev, fence) = super::paginate_back_with_fence(
            false,
            || true,
            || async { Some("$e1".to_owned()) },
            || async {
                Err(super::PageError::Timeline(
                    matrix_sdk_ui::timeline::Error::PaginationError(
                        matrix_sdk_ui::timeline::PaginationError::NotSupported,
                    ),
                ))
            },
            Some(Arc::clone(&err_detached)),
            16,
        )
        .await;
        assert_eq!(fence, None);
        assert!(!err_detached.load(Ordering::Acquire));
        assert!(matches!(
            ev,
            crate::matrix::MatrixEvent::PaginateFailed {
                generation: 16,
                newer: false
            }
        ));

        // 7. Uncleared panic also reports `PaginateFailed` without setting `detached_start`.
        let (ev, fence) = super::paginate_back_with_fence(
            false,
            || true,
            || async { Some("$e1".to_owned()) },
            || async { Err(super::PageError::Panicked { cleared: false }) },
            Some(Arc::clone(&err_detached)),
            17,
        )
        .await;
        assert_eq!(fence, None);
        assert!(!err_detached.load(Ordering::Acquire));
        assert!(matches!(
            ev,
            crate::matrix::MatrixEvent::PaginateFailed {
                generation: 17,
                newer: false
            }
        ));

        // Privacy check: PageEffectFence Debug never prints event or transaction IDs.
        let secret_fence = super::PageEffectFence {
            before_first_event: Some("$secret-event-id:example.org".to_owned()),
        };
        let dbg = format!("{secret_fence:?}");
        assert!(
            !dbg.contains("secret-event-id"),
            "PageEffectFence Debug must never leak event IDs: {dbg}"
        );
    }

    /// A panic in one of several actions that wait for a room to open is told, and the others go
    /// on.
    #[tokio::test]
    async fn an_action_that_waited_for_a_room_and_panics_is_told_and_stops_no_other() {
        use crate::matrix::left::{LeftRooms, testing::Server};
        use crate::matrix::{MatrixCmd, MatrixEvent};

        let server = Server {
            joined: vec!["!parked:localhost"],
            ..Server::default()
        };
        let (mut timelines, mut events) =
            timelines_of(server.client().await, &LeftRooms::default());
        let opens = MatrixCmd::OpenRoom {
            room_id: "!parked:localhost".to_owned(),
            generation: 1,
        };
        timelines.handle_in_session(opens).await;
        timelines
            .with_timeline("!parked:localhost", "Could not vote", |_| async {
                panic!("synthetic parked action panic")
            })
            .await;
        let second_ran = Arc::new(AtomicBool::new(false));
        let ran = Arc::clone(&second_ran);
        timelines
            .with_timeline("!parked:localhost", "Could not vote", |_| async move {
                ran.store(true, Ordering::SeqCst);
                Ok(())
            })
            .await;
        timelines.settle_open().await;
        while timelines.actions.join_next().await.is_some() {}

        assert!(second_ran.load(Ordering::SeqCst));
        let mut told = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let MatrixEvent::ActionFailed(why) = event {
                told.push(why);
            }
        }
        assert_eq!(told, ["Could not vote: unexpected error"]);
    }

    /// Panics inside cache-miss room/standalone/event openers and edit-history,
    /// thread-list, and date-lookup tasks emit their failure replies instead of wedging UI
    /// loading states.
    #[tokio::test]
    async fn panicking_room_open_event_open_edit_history_threads_and_date_lookup_emit_fallbacks() {
        let (open_tx, mut open_rx) = tokio::sync::mpsc::unbounded_channel();
        super::run_guarded_open_room(open_tx.clone(), 42, "!a:x".to_owned(), |_, _| async {
            panic!("synthetic room_opener panic");
        })
        .await;
        assert!(matches!(
            open_rx.try_recv(),
            Ok(super::OpenedTimeline::LiveFailed {
                generation: 42,
                ref key,
                ..
            }) if key == "!a:x"
        ));

        super::run_guarded_standalone_build(open_tx.clone(), "!b:x".to_owned(), |_, _| async {
            panic!("synthetic standalone_build panic");
        })
        .await;
        assert!(matches!(
            open_rx.try_recv(),
            Ok(super::OpenedTimeline::CachedFailed { ref key, .. }) if key == "!b:x"
        ));

        super::run_guarded_open_event(open_tx, 99, |_| async {
            panic!("synthetic event_opener panic");
        })
        .await;
        assert!(matches!(
            open_rx.try_recv(),
            Ok(super::OpenedTimeline::Failed { generation: 99, .. })
        ));

        let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
        super::run_guarded_edit_history(11, events_tx.clone(), || async {
            panic!("synthetic edit_history panic");
        })
        .await;
        assert!(matches!(
            events_rx.try_recv(),
            Ok(crate::matrix::MatrixEvent::EditHistory {
                request: 11,
                result: Err(_),
            })
        ));

        super::run_guarded_date_lookup(12, "!a:x".to_owned(), events_tx.clone(), || async {
            panic!("synthetic date_lookup panic");
        })
        .await;
        assert!(matches!(
            events_rx.try_recv(),
            Ok(crate::matrix::MatrixEvent::DateEvent {
                request: 12,
                ref room_id,
                result: Err(crate::matrix::DateJumpError::Failed),
            }) if room_id == "!a:x"
        ));

        super::run_guarded_list_threads("!a:x".to_owned(), 13, events_tx, || async {
            panic!("synthetic list_threads panic");
        })
        .await;
        assert!(matches!(
            events_rx.try_recv(),
            Ok(crate::matrix::MatrixEvent::ThreadsFailed {
                ref room_id,
                generation: 13,
            }) if room_id == "!a:x"
        ));
    }

    /// Coalescing preserves `saw_clear` and `had_start` across buffered batches so a
    /// `TimelineReset` is never lost when a clear is followed immediately by new items.
    #[test]
    fn timeline_due_preserves_clear_and_had_start_across_coalesced_batches() {
        let t0 = crate::time::Instant::now();
        let mut due = super::TimelineDue::default();

        // First diff emits immediately.
        assert!(due.note(t0, false, false));
        assert_eq!(due.take_emitted(t0), (false, false));

        // 2 ms later: clear arrives while start was loaded -> buffered.
        let t1 = t0 + Duration::from_millis(2);
        assert!(!due.note(t1, true, true));
        assert!(due.pending());

        // 5 ms later: follow-up batch without clear and without start -> buffered, keeping flags.
        let t2 = t0 + Duration::from_millis(5);
        assert!(!due.note(t2, false, false));
        assert!(due.pending());

        // Flush consumes the preserved flags.
        let (saw_clear, had_start) = due.take_emitted(t0 + super::TIMELINE_SETTLE);
        assert!(saw_clear, "saw_clear must survive coalescing");
        assert!(
            had_start,
            "had_start from before first buffered diff must survive"
        );
        assert!(!due.pending());
    }

    /// The session's timelines, for a client of the stand-in server.
    fn timelines_of(
        client: matrix_sdk::Client,
        left: &crate::matrix::left::LeftRooms,
    ) -> (super::Timelines, crate::matrix::MatrixEventRx) {
        let (events, received) = crate::matrix::matrix_event_channel();
        let (_, ignored) = tokio::sync::watch::channel(super::IgnoredSet::default());
        let (_, own_refresh) = tokio::sync::watch::channel(0);
        let timelines = super::Timelines::new(
            client,
            events,
            ignored,
            own_refresh,
            crate::matrix::people::OwnRoomNames::default(),
            left.clone(),
        );
        (timelines, received)
    }

    /// A message whose room's timeline cannot be built is answered as not sent, once,
    /// with the reason the build gave, so that the toast says why. Before, a toast said
    /// why, and then the dropped work answered that the connection stopped.
    #[tokio::test]
    async fn a_message_whose_timeline_cannot_be_built_is_not_sent_for_the_real_reason() {
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};

        let server = fake::Server::answering(
            serde_json::json!({ "join": { "!a:localhost": fake::joined(false, vec![]) } }),
            Box::new(|_| None),
        )
        .await;
        let client = fake::client(&server).await;
        let (mut timelines, mut events) =
            timelines_of(client, &crate::matrix::left::LeftRooms::default());
        timelines
            .handle(MatrixCmd::Send {
                send: 4,
                room_id: "!a:localhost".to_owned(),
                message: crate::format::parse("hello"),
                reply_to: None,
            })
            .await;
        // Its timeline is being built: the build fails.
        assert!(timelines.pending_builds.contains_key("!a:localhost"));
        timelines
            .on_opened(super::OpenedTimeline::CachedFailed {
                key: "!a:localhost".to_owned(),
                error: anyhow::anyhow!("the stand-in build failed"),
            })
            .await;

        timelines.lanes.empty().await;
        let mut answers = Vec::new();
        while let Ok(answer) = events.try_recv() {
            answers.push(answer);
        }
        match answers.as_slice() {
            [MatrixEvent::TextNotSent { send: 4, reason }] => {
                assert_eq!(reason, "Could not send: the stand-in build failed");
            }
            other => panic!("{other:?}"),
        }
    }

    /// Timelines dropped by a panic's unwind (a worker that crashes) tell the app so
    /// before the work they hold answers what it owed: the message parked behind a build
    /// answers after the word that the worker crashes, and the crash's rescue gives it
    /// back with the others. Dropped without a panic, they say nothing of a crash.
    #[tokio::test]
    async fn timelines_dropped_by_a_panic_tell_of_the_crash_before_their_work_answers() {
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};

        for panics in [true, false] {
            let server = fake::Server::answering(
                serde_json::json!({ "join": { "!a:localhost": fake::joined(false, vec![]) } }),
                Box::new(|_| None),
            )
            .await;
            let client = fake::client(&server).await;
            let (mut timelines, mut events) =
                timelines_of(client, &crate::matrix::left::LeftRooms::default());
            timelines
                .handle(MatrixCmd::Send {
                    send: 4,
                    room_id: "!a:localhost".to_owned(),
                    message: crate::format::parse("hello"),
                    reply_to: None,
                })
                .await;
            assert!(timelines.pending_builds.contains_key("!a:localhost"));
            if panics {
                let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    let _held = timelines;
                    panic!("synthetic worker panic");
                }));
                assert!(unwound.is_err());
            } else {
                drop(timelines);
            }

            // (The message is in its room's lane, which answers by itself.)
            let mut told = Vec::new();
            let answered = async {
                while !matches!(told.last(), Some(MatrixEvent::TextNotSent { .. })) {
                    told.push(events.recv().await.expect("an answer"));
                }
            };
            let answered = tokio::time::timeout(Duration::from_secs(10), answered).await;
            assert!(answered.is_ok(), "{told:?}");
            if panics {
                assert!(
                    matches!(
                        told.as_slice(),
                        [
                            MatrixEvent::WorkerCrashing,
                            MatrixEvent::TextNotSent { send: 4, .. }
                        ]
                    ),
                    "{told:?}"
                );
            } else {
                assert!(
                    matches!(told.as_slice(), [MatrixEvent::TextNotSent { send: 4, .. }]),
                    "{told:?}"
                );
            }
        }
    }

    /// A worker that panics drops its timelines without stopping them first: the tasks
    /// they hold by a handle alone (the threads popup's list, an edit's history) end all
    /// the same, and do not run on against the session that is gone.
    #[tokio::test]
    async fn timelines_dropped_without_a_stop_end_the_tasks_they_started() {
        struct Ends(Arc<AtomicBool>);
        impl Drop for Ends {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let waits_for_ever = |ended: &Arc<AtomicBool>| {
            let ends = Ends(Arc::clone(ended));
            crate::rt::spawn(async move {
                let _ends = ends;
                std::future::pending::<()>().await;
            })
        };
        // Nothing is asked of the server.
        let client = matrix_sdk::Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let (mut timelines, _events) =
            timelines_of(client, &crate::matrix::left::LeftRooms::default());
        let lister = Arc::new(AtomicBool::new(false));
        let history = Arc::new(AtomicBool::new(false));
        timelines.thread_lister = Some(waits_for_ever(&lister));
        timelines.edit_history = Some(waits_for_ever(&history));

        drop(timelines);

        let ended = tokio::time::timeout(Duration::from_secs(5), async {
            while !(lister.load(Ordering::SeqCst) && history.load(Ordering::SeqCst)) {
                tokio::task::yield_now().await;
            }
        })
        .await;
        assert!(
            ended.is_ok(),
            "a task of the dropped timelines runs on: list {}, history {}",
            lister.load(Ordering::SeqCst),
            history.load(Ordering::SeqCst)
        );
    }

    /// The futures of handling a command stay small, and with them the stack it takes.
    /// Whatever `Timelines::handle` waits for inline is part of its future, and, in a
    /// build without optimisation (the tests', and the one the server suite runs), each
    /// place that waits holds copies of it on the function's stack as well: nothing
    /// there is shared between the arms. A command in a thread (`InThread`,
    /// `OpenThread`) is handled inside another, with that stack twice.
    ///
    /// Measured in 1.6 (debug, x86-64): the SDK's timeline build was a future of 13.4
    /// KB inside every wait for a timeline; `handle` waited for one at fifteen places,
    /// a future of 14.8 KB and 484 KB of stack, and the big uploads' wait, the
    /// fifteenth, took the server suite's thread test past the 2 MiB of the worker's
    /// thread. With the build on the heap (`room_timeline`, `threads::open`): 2.8 KB,
    /// a timeline's 216 bytes, 139 KB of stack. The budgets leave room to grow, and
    /// fail well before a wait of that size comes back.
    #[tokio::test]
    async fn the_futures_of_handling_a_command_stay_small() {
        use crate::matrix::MatrixCmd;
        use std::mem::size_of_val;

        const HANDLE: usize = 4096;
        const TIMELINE: usize = 1024;
        // Only measured: nothing is polled, so nothing is asked of the server.
        let client = matrix_sdk::Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let (mut timelines, _events) =
            timelines_of(client, &crate::matrix::left::LeftRooms::default());

        let handle = timelines.handle_in_session(MatrixCmd::InThread {
            root: "$root:localhost".into(),
            command: Box::new(MatrixCmd::CloseRoom),
        });
        let size = size_of_val(&handle);
        drop(handle);
        assert!(
            size <= HANDLE,
            "the future of Timelines::handle is {size} bytes, over {HANDLE}: put what it waits for on the heap"
        );
        let timeline = size_of_val(&timelines.timeline("!room:localhost"));
        let active = size_of_val(&timelines.active_timeline("!room:localhost"));
        for (what, size) in [("timeline", timeline), ("active_timeline", active)] {
            assert!(
                size <= TIMELINE,
                "the future of Timelines::{what} is {size} bytes, over {TIMELINE}: is the SDK's build on the heap?"
            );
        }
    }

    /// A4-8: On a cache miss, `OpenRoom` starts building the SDK timeline off the worker
    /// loop (`room_opener`) and returns immediately; `CloseRoom` cancels an in-flight open,
    /// and a subsequent `OpenRoom` for the now-cached room hits cache synchronously.
    #[tokio::test]
    async fn open_room_cache_miss_runs_off_loop_and_cancels_on_close() {
        use crate::matrix::MatrixCmd;
        use crate::matrix::left::{LeftRooms, testing::Server};
        use matrix_sdk::ruma::room_id;

        let room = room_id!("!offloop:localhost");
        let client = Server {
            joined: vec![room.as_str()],
            ..Server::default()
        }
        .client()
        .await;
        let left = LeftRooms::default();
        let (mut timelines, _events) = timelines_of(client, &left);

        // 1. Cache miss returns immediately with `room_opener` in flight and `active` still None.
        timelines
            .handle_in_session(MatrixCmd::OpenRoom {
                room_id: room.to_string(),
                generation: 1,
            })
            .await;
        assert!(
            timelines.room_opener.is_some(),
            "cache-miss OpenRoom must offload timeline build to room_opener"
        );
        assert!(timelines.active.is_none());

        // 2. Cancelling with CloseRoom clears `room_opener` and drops any stale reply.
        timelines.handle_in_session(MatrixCmd::CloseRoom).await;
        assert!(timelines.room_opener.is_none());
        assert!(timelines.pending_open_room.is_none());

        // 3. Re-opening and settling caches the timeline and starts the live forwarder.
        timelines
            .handle_in_session(MatrixCmd::OpenRoom {
                room_id: room.to_string(),
                generation: 2,
            })
            .await;
        assert!(timelines.room_opener.is_some());
        timelines.settle_open().await;
        assert!(timelines.room_opener.is_none());
        assert!(
            timelines
                .active
                .as_ref()
                .is_some_and(|a| a.room_id == room.as_str() && a.generation == 2)
        );
        assert!(timelines.forwarder.is_some());

        // 4. Second open for the same room hits the cache synchronously without `room_opener`.
        timelines
            .handle_in_session(MatrixCmd::OpenRoom {
                room_id: room.to_string(),
                generation: 3,
            })
            .await;
        assert!(
            timelines.room_opener.is_none(),
            "cache-hit OpenRoom must start synchronously without spawning room_opener"
        );
        assert!(
            timelines
                .active
                .as_ref()
                .is_some_and(|a| a.room_id == room.as_str() && a.generation == 3)
        );
    }

    /// What is sent while its room opens waits for the one build under way, goes out in the
    /// order it was sent in, and all of it through the timeline that was built.
    #[tokio::test]
    async fn what_is_sent_while_a_room_opens_waits_for_that_one_timeline_in_order() {
        use std::sync::{Arc, Mutex};

        use crate::matrix::lanes::{Answer, Turn};
        use crate::matrix::left::{LeftRooms, testing::Server};
        use crate::matrix::{MatrixCmd, MatrixEvent};
        use crate::rt;
        use matrix_sdk::ruma::room_id;

        let room = room_id!("!fifo:localhost");
        let client = Server {
            joined: vec![room.as_str()],
            ..Server::default()
        }
        .client()
        .await;
        let left = LeftRooms::default();
        let (mut timelines, _events) = timelines_of(client, &left);

        // Start a cache-miss OpenRoom so `room_opener` is in flight.
        timelines
            .handle_in_session(MatrixCmd::OpenRoom {
                room_id: room.to_string(),
                generation: 1,
            })
            .await;
        assert!(timelines.room_opener.is_some());

        // The first takes a while, the second none.
        let went = Arc::new(Mutex::new(Vec::<(u8, usize)>::new()));
        for (n, takes) in [(1, 20), (2, 0)] {
            let answer = Answer::new(timelines.events.clone(), move |_| {
                MatrixEvent::TextUnsure(n.into())
            });
            let went = Arc::clone(&went);
            let work = move |mut turn: Turn, timeline, answer: Answer| async move {
                turn.ready(rt::sleep(Duration::from_millis(takes))).await;
                went.lock()
                    .unwrap()
                    .push((n, Arc::as_ptr(&timeline) as usize));
                answer.give(MatrixEvent::TextQueued(n.into()));
            };
            timelines.in_lane(room.as_str(), answer, work);
        }

        let pending = timelines
            .pending_builds
            .get(room.as_str())
            .expect("they wait for the room that opens");
        assert_eq!(pending.actions.len(), 2);
        assert!(
            pending.standalone_task.is_none(),
            "must reuse PendingOpenRoom build instead of spawning a second build"
        );

        timelines.settle_open().await;
        timelines.lanes.empty().await;

        let went = went.lock().unwrap();
        let order: Vec<u8> = went.iter().map(|(n, _)| *n).collect();
        assert_eq!(order, [1, 2]);
        assert_eq!(went[0].1, went[1].1, "both through the timeline built");
    }

    /// `next_background` observes a panicking timeline forwarder,
    /// `ForwarderPanicked` / `ForwarderRestartDue` restarts it with bounded retries, and
    /// exhausting the budget reports `MatrixEvent::ActionFailed` visibly.
    #[tokio::test]
    async fn forwarder_panic_restarts_and_reports_exhaustion() {
        use super::TimelineBackground;
        use crate::matrix::MatrixCmd;
        use crate::matrix::left::{LeftRooms, testing::Server};
        use crate::rt;
        use matrix_sdk::ruma::room_id;

        let room = room_id!("!fwdpanic:localhost");
        let client = Server {
            joined: vec![room.as_str()],
            ..Server::default()
        }
        .client()
        .await;
        let left = LeftRooms::default();
        let (mut timelines, mut events) = timelines_of(client, &left);

        timelines
            .handle_in_session(MatrixCmd::OpenRoom {
                room_id: room.to_string(),
                generation: 1,
            })
            .await;
        timelines.settle_open().await;
        assert!(timelines.forwarder.is_some());

        // Replace forwarder with a panicking task and verify `next_background` catches it.
        if let Some(old) = timelines.forwarder.take() {
            old.abort();
        }
        timelines.forwarder = Some(rt::spawn(async {
            panic!("synthetic forwarder panic");
        }));
        let bg = timelines.next_background().await;
        assert!(matches!(bg, TimelineBackground::ForwarderPanicked));

        timelines.on_background(bg).await;
        assert_eq!(timelines.forwarder_restarts, 1);
        assert!(timelines.forwarder_restart_at.is_some());

        // Simulate restart timer firing: forwarder is restored and restart count kept.
        timelines.forwarder_restart_at = None;
        timelines
            .on_background(TimelineBackground::ForwarderRestartDue)
            .await;
        assert!(timelines.forwarder.is_some());
        assert_eq!(timelines.forwarder_restarts, 1);

        // Drive past the 3-restart budget and assert visible `ActionFailed`.
        timelines
            .on_background(TimelineBackground::ForwarderPanicked)
            .await;
        timelines
            .on_background(TimelineBackground::ForwarderPanicked)
            .await;
        assert_eq!(timelines.forwarder_restarts, 3);
        timelines
            .on_background(TimelineBackground::ForwarderPanicked)
            .await;

        let mut saw_stopped = false;
        while let Ok(ev) = events.try_recv() {
            if let MatrixEvent::ActionFailed(msg) = ev
                && msg.contains("Live updates stopped")
            {
                saw_stopped = true;
            }
        }
        assert!(
            saw_stopped,
            "exhausting forwarder restarts must emit ActionFailed"
        );
    }

    #[tokio::test]
    async fn a_room_left_here_is_not_opened_whatever_it_looks_like() {
        use crate::matrix::left::{LeftRooms, testing::Server};
        use crate::matrix::{MatrixCmd, MatrixEvent};
        use matrix_sdk::ruma::room_id;

        let room = room_id!("!gone:localhost");
        let client = Server {
            joined: vec![room.as_str()],
            ..Server::default()
        }
        .client()
        .await;
        let left = LeftRooms::default();
        left.mark(room);
        let (mut timelines, mut events) = timelines_of(client, &left);
        // Jumping to a message in it (a link, a search hit) fails at once.
        timelines
            .handle(MatrixCmd::OpenEvent {
                room_id: room.to_string(),
                event_id: "$message:localhost".to_owned(),
                thread_root: None,
                generation: 7,
            })
            .await;
        match events.try_recv() {
            Ok(MatrixEvent::JumpFailed { generation, reason }) => {
                assert_eq!(generation, 7);
                assert!(reason.contains("not in this room"), "{reason}");
            }
            other => panic!("expected the jump to fail, got {other:?}"),
        }
        // Opening it fails too, as does anything else done in it.
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: room.to_string(),
                generation: 8,
            })
            .await;
        match events.try_recv() {
            Ok(MatrixEvent::ActionFailed(text)) => assert!(text.contains("not in this room")),
            other => panic!("expected opening to fail, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn closing_the_room_stops_its_timeline() {
        use crate::matrix::MatrixCmd;
        use crate::matrix::left::{LeftRooms, testing::Server};
        use matrix_sdk::ruma::room_id;

        let room = room_id!("!open:localhost");
        let client = Server {
            joined: vec![room.as_str()],
            ..Server::default()
        }
        .client()
        .await;
        let left = LeftRooms::default();
        let (mut timelines, _events) = timelines_of(client, &left);
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: room.to_string(),
                generation: 1,
            })
            .await;
        let forwarder = timelines.forwarder.as_ref().map(|task| task.abort_handle());
        let forwarder = forwarder.expect("the open room's timeline is forwarded");
        // The UI shows no room any more.
        timelines.handle(MatrixCmd::CloseRoom).await;
        assert!(timelines.forwarder.is_none());
        assert!(
            timelines.paginator.is_none()
                && timelines.active.is_none()
                && timelines.before_jump.is_none()
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            while !forwarder.is_finished() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the forwarder ends");
        // The room's timeline stays cached for the next time it is opened.
        assert_eq!(timelines.cache.len(), 1);
        // Nothing to hide, nothing shown: the command names no room.
        assert_eq!(format!("{:?}", MatrixCmd::CloseRoom), "CloseRoom");
        assert_eq!(MatrixCmd::CloseRoom.describe(), "CloseRoom");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn accepting_an_invitation_to_a_room_left_before_brings_it_back_only_when_it_works() {
        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};
        use matrix_sdk::ruma::room_id;

        let (asked, refused, gone) = (
            room_id!("!asked:localhost"),
            room_id!("!refused:localhost"),
            room_id!("!gone:localhost"),
        );
        // Only the one invitation can be accepted: any other join gets no room back.
        let server = fake::Server::answering(
            serde_json::json!({
                "join": { "!gone:localhost": fake::joined(false, vec![]) },
                "invite": {
                    "!asked:localhost": fake::invited(false),
                    "!refused:localhost": fake::invited(false),
                },
            }),
            Box::new(|request| {
                (request.path == "/_matrix/client/v3/rooms/!asked:localhost/join")
                    .then(|| fake::Reply::Json(r#"{"room_id":"!asked:localhost"}"#.to_owned()))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let left = LeftRooms::default();
        for room in [asked, refused, gone] {
            left.mark(room);
        }
        let (mut timelines, mut events) = timelines_of(client, &left);
        let mut failure = async || {
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    match events.recv().await {
                        Some(MatrixEvent::ActionFailed(text)) => return text,
                        Some(_) => {}
                        None => panic!("the worker stopped"),
                    }
                }
            })
            .await
            .expect("expected the join to fail")
        };
        // Accepting fails: still a room that was left.
        timelines
            .handle(MatrixCmd::Join {
                room_id: refused.to_string(),
            })
            .await;
        assert!(failure().await.starts_with("Could not join"));
        assert!(left.is_left(refused));
        // A room left here that looks joined has no invitation to accept: it stays gone.
        timelines
            .handle(MatrixCmd::Join {
                room_id: gone.to_string(),
            })
            .await;
        assert!(failure().await.contains("not in this room"));
        assert!(left.is_left(gone));
        // Accepted: a room like any other.
        timelines
            .handle(MatrixCmd::Join {
                room_id: asked.to_string(),
            })
            .await;
        tokio::time::timeout(Duration::from_secs(10), async {
            while left.is_left(asked) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the room is back once joined");
    }

    /// An invitation that is accepted, and nobody says whether that worked.
    #[tokio::test]
    async fn a_join_without_an_answer_is_told_as_not_known_and_not_waited_for_for_ever() {
        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};
        use matrix_sdk::ruma::room_id;

        let joins = |request: &fake::Request| request.path.ends_with("/join");
        let room = room_id!("!asked:localhost");
        let server = fake::Server::answering(
            serde_json::json!({ "invite": { room.as_str(): fake::invited(false) } }),
            Box::new(move |request| joins(request).then_some(fake::Reply::Never)),
        )
        .await;
        let client = fake::waiting_client(&server).await;
        let left = LeftRooms::default();
        left.mark(room);
        let (mut timelines, mut events) = timelines_of(client, &left);
        let began = tokio::time::Instant::now();
        timelines
            .handle(MatrixCmd::Join {
                room_id: room.to_string(),
            })
            .await;
        tokio::time::timeout(Duration::from_secs(20), async {
            while !server.requests().iter().any(joins) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("it asks");
        // Nothing answers from here on: the clock goes straight to the next limit.
        tokio::time::pause();
        let told = tokio::time::timeout(Duration::from_secs(3600), async {
            loop {
                if let MatrixEvent::ActionFailed(told) = events.recv().await.unwrap() {
                    return told;
                }
            }
        })
        .await
        .expect("waited for ever");
        assert_eq!(
            told,
            "It is not known whether you joined the room: the server did not answer in time"
        );
        assert!(began.elapsed() < Duration::from_secs(201));
        assert!(left.is_left(room), "still a room that was left");
    }

    #[test]
    fn thread_page_needed_decides_when_an_opened_thread_needs_a_first_page() {
        // Empty or only unsent local echoes: still needs the first page (and root).
        assert!(super::thread_page_needed([], "$root", 40));
        assert!(super::thread_page_needed([None, None], "$root", 40));
        // Fewer than a page of replies, without the root: still needs the root loaded.
        assert!(super::thread_page_needed(
            [Some("$r1"), Some("$r2")],
            "$root",
            40
        ));
        // The root is already in the thread timeline: nothing more to ask for.
        assert!(!super::thread_page_needed([Some("$root")], "$root", 40));
        assert!(!super::thread_page_needed(
            [Some("$root"), Some("$r1")],
            "$root",
            40
        ));
        // A full page of cached replies already loaded: wait for the user to scroll.
        let full = std::iter::repeat_n(Some("$reply"), 40);
        assert!(!super::thread_page_needed(full, "$root", 40));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn opening_a_thread_without_replies_loads_its_root_even_after_sync_delivered_it() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};
        use crate::model::ItemRef;
        use matrix_sdk::authentication::SessionTokens;
        use matrix_sdk::authentication::matrix::MatrixSession;
        use matrix_sdk::{AuthSession, Client, SessionMeta};
        use serde_json::json;

        let room = "!thread:localhost";
        let root = "$root:localhost";
        let root_event = json!({
            "type": "m.room.message",
            "room_id": room,
            "event_id": root,
            "sender": fake::ME,
            "origin_server_ts": 1_000,
            "content": { "msgtype": "m.text", "body": "start of the thread" }
        });
        let mut joined = fake::joined(false, vec![]);
        joined["timeline"]["events"] = json!([root_event.clone()]);

        let relations_hits = Arc::new(AtomicUsize::new(0));
        let hits = relations_hits.clone();
        let event_json = root_event.to_string();
        let server = fake::Server::answering(
            json!({ "join": { room: joined } }),
            Box::new(move |request| {
                if request.path.contains("/relations/") {
                    hits.fetch_add(1, Ordering::SeqCst);
                    Some(fake::Reply::Json(r#"{"chunk":[]}"#.to_owned()))
                } else if request.path.contains("/event/") {
                    Some(fake::Reply::Json(event_json.clone()))
                } else {
                    None
                }
            }),
        )
        .await;

        let client = Client::builder()
            .homeserver_url(&server.url)
            .with_threading_support(super::threads::SUPPORT)
            .build()
            .await
            .unwrap();
        client
            .restore_session(AuthSession::Matrix(MatrixSession {
                meta: SessionMeta {
                    user_id: fake::ME.try_into().unwrap(),
                    device_id: "FAKE".into(),
                },
                tokens: SessionTokens {
                    access_token: "token".into(),
                    refresh_token: None,
                },
            }))
            .await
            .unwrap();
        client.sync_once(SyncSettings::default()).await.unwrap();

        let left = LeftRooms::default();
        let (event_tx, mut events) = crate::matrix::matrix_event_channel();
        // Keep the watch senders alive so `forward` stays in its select loop.
        let (_ignored_tx, ignored) = tokio::sync::watch::channel(super::IgnoredSet::default());
        let (_own_refresh_tx, own_refresh) = tokio::sync::watch::channel(0);
        let mut timelines = super::Timelines::new(
            client,
            event_tx,
            ignored,
            own_refresh,
            crate::matrix::people::OwnRoomNames::default(),
            left,
        );

        timelines
            .handle(MatrixCmd::OpenThread {
                room_id: room.to_owned(),
                root: root.to_owned(),
                generation: 1,
            })
            .await;
        assert!(
            timelines.paginator.is_some(),
            "opening an empty thread starts its first page"
        );
        // A follow-up `Paginate` from the UI coalesces into the running initial page
        // rather than issuing a second `/relations` request.
        timelines
            .handle(MatrixCmd::InThread {
                root: root.to_owned(),
                command: Box::new(MatrixCmd::Paginate {
                    room_id: room.to_owned(),
                    generation: 1,
                }),
            })
            .await;

        let mut saw_root = false;
        let mut saw_paginated = false;
        let mut seen_events = Vec::new();
        let waited = tokio::time::timeout(Duration::from_secs(15), async {
            while !(saw_root && saw_paginated) {
                let event = events.recv().await.expect("worker channel open");
                match &event {
                    MatrixEvent::Timeline {
                        generation: 1,
                        messages,
                        reached_start,
                        ..
                    } => {
                        let summary: Vec<_> = messages
                            .iter()
                            .map(|m| (m.body.clone(), m.item.clone(), m.state))
                            .collect();
                        seen_events.push(format!(
                            "Timeline(gen=1, reached_start={reached_start}, msgs={summary:?})"
                        ));
                        if messages.len() == 1
                            && messages[0].body == "start of the thread"
                            && messages[0].item == Some(ItemRef::Event(root.to_owned()))
                            && *reached_start
                        {
                            saw_root = true;
                        }
                    }
                    MatrixEvent::Paginated {
                        generation: 1,
                        reached_start,
                    } => {
                        seen_events
                            .push(format!("Paginated(gen=1, reached_start={reached_start})"));
                        if *reached_start {
                            saw_paginated = true;
                        }
                    }
                    other => seen_events.push(format!("{other:?}")),
                }
            }
        })
        .await;
        if waited.is_err() {
            let paths: Vec<_> = server
                .requests()
                .into_iter()
                .map(|r| format!("{} {}?{}", r.method, r.path, r.query))
                .collect();
            panic!(
                "opening an empty thread timed out: saw_root={saw_root} saw_paginated={saw_paginated} \
                 relations_hits={} events={seen_events:?} requests={paths:?}",
                relations_hits.load(Ordering::SeqCst)
            );
        }
        assert_eq!(relations_hits.load(Ordering::SeqCst), 1);

        // Reopening the cached thread that already holds its root does not paginate again.
        timelines.handle(MatrixCmd::CloseRoom).await;
        timelines
            .handle(MatrixCmd::OpenThread {
                room_id: room.to_owned(),
                root: root.to_owned(),
                generation: 2,
            })
            .await;
        assert!(timelines.paginator.is_none());
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match events.recv().await.expect("worker channel open") {
                    MatrixEvent::Timeline {
                        generation: 2,
                        messages,
                        reached_start: true,
                        ..
                    } if messages.len() == 1 && messages[0].body == "start of the thread" => {
                        return;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("reopening the cached thread shows the root immediately");
        assert_eq!(relations_hits.load(Ordering::SeqCst), 1);
    }

    /// The thread shown is never dropped from the cache for another thread. A command for
    /// a thread other than the one shown comes when the UI has not yet heard that a jump
    /// to a message took it to another thread: it marks read, or asks for older messages,
    /// in the thread it still shows. The thread jumped to keeps its timeline (the one its
    /// forwarder watches); a thread not shown still makes room for the next one.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_command_for_another_thread_keeps_the_shown_thread() {
        use std::sync::Arc;

        use crate::matrix::MatrixCmd;
        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use matrix_sdk::authentication::SessionTokens;
        use matrix_sdk::authentication::matrix::MatrixSession;
        use matrix_sdk::{AuthSession, Client, SessionMeta};
        use serde_json::json;

        let room = "!threads:localhost";
        let roots = [
            "$root-a:localhost",
            "$root-b:localhost",
            "$root-c:localhost",
        ];
        let [a, b, c] = roots;
        let event = |root: &str| {
            json!({
                "type": "m.room.message",
                "room_id": room,
                "event_id": root,
                "sender": fake::ME,
                "origin_server_ts": 1_000,
                "content": { "msgtype": "m.text", "body": "a thread starts here" }
            })
        };
        let mut joined = fake::joined(false, vec![]);
        joined["timeline"]["events"] = json!(roots.map(event));
        let events_json = roots.map(|root| (root.to_owned(), event(root).to_string()));
        let server = fake::Server::answering(
            json!({ "join": { room: joined } }),
            Box::new(move |request| {
                if request.path.contains("/relations/") {
                    return Some(fake::Reply::Json(r#"{"chunk":[]}"#.to_owned()));
                }
                if request.path.contains("/event/") {
                    let (_, json) = events_json.iter().find(|(root, _)| {
                        let name = root.trim_start_matches('$').split(':').next();
                        name.is_some_and(|name| request.path.contains(name))
                    })?;
                    return Some(fake::Reply::Json(json.clone()));
                }
                None
            }),
        )
        .await;
        let client = Client::builder()
            .homeserver_url(&server.url)
            .with_threading_support(super::threads::SUPPORT)
            .build()
            .await
            .unwrap();
        client
            .restore_session(AuthSession::Matrix(MatrixSession {
                meta: SessionMeta {
                    user_id: fake::ME.try_into().unwrap(),
                    device_id: "FAKE".into(),
                },
                tokens: SessionTokens {
                    access_token: "token".into(),
                    refresh_token: None,
                },
            }))
            .await
            .unwrap();
        client.sync_once(SyncSettings::default()).await.unwrap();

        let (event_tx, _events) = crate::matrix::matrix_event_channel();
        let (_ignored_tx, ignored) = tokio::sync::watch::channel(super::IgnoredSet::default());
        let (_own_refresh_tx, own_refresh) = tokio::sync::watch::channel(0);
        let mut timelines = super::Timelines::new(
            client,
            event_tx,
            ignored,
            own_refresh,
            crate::matrix::people::OwnRoomNames::default(),
            LeftRooms::default(),
        );
        let in_thread = |root: &str| MatrixCmd::InThread {
            root: root.to_owned(),
            command: Box::new(MatrixCmd::MarkRead {
                room_id: room.to_owned(),
                public: false,
            }),
        };
        let threads = |timelines: &super::Timelines| -> Vec<String> {
            let keys = timelines.cache.iter().map(|cached| cached.key.clone());
            keys.filter(|key| super::threads::is_thread(key)).collect()
        };
        let timeline_of = |timelines: &super::Timelines, root: &str| {
            let key = super::threads::key(room, Some(root));
            let cached = timelines.cache.iter().find(|cached| cached.key == key);
            cached.map(|cached| cached.timeline.clone())
        };
        let key = |root: &str| super::threads::key(room, Some(root));

        // Thread B is what is shown now (as after the jump); the UI still shows A.
        timelines
            .handle(MatrixCmd::OpenThread {
                room_id: room.to_owned(),
                root: b.to_owned(),
                generation: 1,
            })
            .await;
        let shown = timeline_of(&timelines, b).expect("the thread shown is cached");
        timelines.handle(in_thread(a)).await;
        assert_eq!(threads(&timelines), [key(b), key(a)]);
        // The UI hears of the jump: B's commands go to the timeline B was shown with.
        timelines.handle(in_thread(b)).await;
        let now = timeline_of(&timelines, b).expect("the thread shown is still cached");
        assert!(
            Arc::ptr_eq(&shown, &now),
            "the thread shown was opened anew"
        );

        // One more thread that is not shown takes the place of the one before it.
        timelines.handle(in_thread(c)).await;
        assert_eq!(threads(&timelines), [key(b), key(c)]);
        let now = timeline_of(&timelines, b).expect("the thread shown is still cached");
        assert!(Arc::ptr_eq(&shown, &now));
        drop(server);
    }

    /// A jump that finishes on the fast path switches the worker before the UI's
    /// `CancelOpenEvent` arrives. Once the cancel arrives, the worker must restore the
    /// room the UI still shows (under its original generation and back in `shown`), so
    /// subsequent synced messages keep reaching it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_late_cancel_after_a_fast_path_jump_restores_the_open_room() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};
        use matrix_sdk::authentication::SessionTokens;
        use matrix_sdk::authentication::matrix::MatrixSession;
        use matrix_sdk::{AuthSession, Client, SessionMeta};
        use serde_json::json;

        let room_a = "!a:localhost";
        let room_b = "!b:localhost";
        let msg = |room: &str, id: &str, ts: u64, body: &str| {
            json!({
                "type": "m.room.message",
                "room_id": room,
                "event_id": id,
                "sender": fake::ME,
                "origin_server_ts": ts,
                "content": { "msgtype": "m.text", "body": body }
            })
        };
        let mut joined_a = fake::joined(false, vec![]);
        joined_a["timeline"]["events"] = json!([msg(room_a, "$a1:localhost", 1_000, "in a")]);
        let mut joined_b = fake::joined(false, vec![]);
        joined_b["timeline"]["events"] = json!([msg(room_b, "$b1:localhost", 1_000, "in b")]);
        let later_a = msg(room_a, "$a2:localhost", 2_000, "later in a");
        let syncs = AtomicUsize::new(0);
        let server = fake::Server::answering(
            json!({ "join": { room_a: joined_a, room_b: joined_b } }),
            Box::new(move |request| {
                if !request.path.ends_with("/sync") || syncs.fetch_add(1, Ordering::SeqCst) == 0 {
                    return None;
                }
                let sync = json!({
                    "next_batch": "s2",
                    "rooms": {
                        "join": {
                            room_a: {
                                "timeline": { "events": [later_a], "limited": false }
                            }
                        }
                    }
                });
                Some(fake::Reply::Json(sync.to_string()))
            }),
        )
        .await;
        let client = Client::builder()
            .homeserver_url(&server.url)
            .with_threading_support(super::threads::SUPPORT)
            .build()
            .await
            .unwrap();
        client
            .restore_session(AuthSession::Matrix(MatrixSession {
                meta: SessionMeta {
                    user_id: fake::ME.try_into().unwrap(),
                    device_id: "FAKE".into(),
                },
                tokens: SessionTokens {
                    access_token: "token".into(),
                    refresh_token: None,
                },
            }))
            .await
            .unwrap();
        client.sync_once(SyncSettings::default()).await.unwrap();

        let (mut timelines, mut events, _watches) =
            live_timelines_of(client.clone(), &LeftRooms::default());
        let wait_body = async |events: &mut crate::matrix::MatrixEventRx,
                               want_room: &str,
                               want_gen: u64,
                               needle: &str| {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    match events.recv().await {
                        Some(MatrixEvent::Timeline {
                            room_id,
                            generation,
                            messages,
                            ..
                        }) if room_id == want_room
                            && generation == want_gen
                            && messages.iter().any(|m| m.body == needle) =>
                        {
                            return;
                        }
                        Some(_) => {}
                        None => panic!("the worker stopped"),
                    }
                }
            })
            .await
            .unwrap_or_else(|_| {
                panic!("timed out waiting for {needle:?} in {want_room} gen {want_gen}")
            });
        };

        // Warm room B in cache, then open room A (gen 2).
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: room_b.to_owned(),
                generation: 1,
            })
            .await;
        wait_body(&mut events, room_b, 1, "in b").await;
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: room_a.to_owned(),
                generation: 2,
            })
            .await;
        wait_body(&mut events, room_a, 2, "in a").await;

        // Jump to $b1 in warm room B: the fast path switches the worker to gen 3 at once.
        timelines
            .handle(MatrixCmd::OpenEvent {
                room_id: room_b.to_owned(),
                event_id: "$b1:localhost".to_owned(),
                thread_root: None,
                generation: 3,
            })
            .await;
        wait_body(&mut events, room_b, 3, "in b").await;
        assert_eq!(timelines.shown, [room_b]);

        // Cancel arrives late, after the worker already switched to room B.
        timelines
            .handle(MatrixCmd::CancelOpenEvent { generation: 3 })
            .await;
        assert_eq!(
            timelines.shown,
            [room_a],
            "late cancel must put the old room back in shown"
        );

        // Expect TimelineReset then Timeline for room A under gen 2.
        let mut saw_reset = false;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match events.recv().await {
                    Some(MatrixEvent::TimelineReset {
                        room_id,
                        generation,
                    }) if room_id == room_a && generation == 2 => {
                        saw_reset = true;
                    }
                    Some(MatrixEvent::Timeline {
                        room_id,
                        generation,
                        messages,
                        ..
                    }) if room_id == room_a
                        && generation == 2
                        && messages.iter().any(|m| m.body == "in a") =>
                    {
                        assert!(saw_reset, "restored timeline must follow TimelineReset");
                        return;
                    }
                    Some(_) => {}
                    None => panic!("the worker stopped"),
                }
            }
        })
        .await
        .expect("late cancel must restore room A under gen 2");

        // Live sync updates in room A must keep arriving under gen 2.
        client.sync_once(SyncSettings::default()).await.unwrap();
        wait_body(&mut events, room_a, 2, "later in a").await;

        // `drop_idle` drops unshown room B while keeping restored room A.
        timelines
            .drop_idle(crate::time::Instant::now() + super::IDLE_TIMELINE + Duration::from_secs(1));
        let cached: Vec<&str> = timelines.cache.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(cached, [room_a]);
        drop(server);
    }

    /// Like [`timelines_of`], keeping the `ignored` and `own_refresh` watch senders
    /// alive so `forward` stays in its select loop across subsequent syncs and pages.
    pub(in crate::matrix) fn live_timelines_of(
        client: matrix_sdk::Client,
        left: &crate::matrix::left::LeftRooms,
    ) -> (
        super::Timelines,
        crate::matrix::MatrixEventRx,
        (
            tokio::sync::watch::Sender<super::IgnoredSet>,
            tokio::sync::watch::Sender<u64>,
        ),
    ) {
        let (events, received) = crate::matrix::matrix_event_channel();
        let (ignored_tx, ignored) = tokio::sync::watch::channel(super::IgnoredSet::default());
        let (own_refresh_tx, own_refresh) = tokio::sync::watch::channel(0);
        let timelines = super::Timelines::new(
            client,
            events,
            ignored,
            own_refresh,
            crate::matrix::people::OwnRoomNames::default(),
            left.clone(),
        );
        (timelines, received, (ignored_tx, own_refresh_tx))
    }

    pub(in crate::matrix) async fn fake_client_with_cache(url: &str) -> matrix_sdk::Client {
        use crate::matrix::spaces::fake;
        use matrix_sdk::authentication::SessionTokens;
        use matrix_sdk::authentication::matrix::MatrixSession;
        use matrix_sdk::{AuthSession, Client, SessionMeta};

        let client = Client::builder()
            .homeserver_url(url)
            .with_threading_support(super::threads::SUPPORT)
            .build()
            .await
            .unwrap();
        client
            .restore_session(AuthSession::Matrix(MatrixSession {
                meta: SessionMeta {
                    user_id: fake::ME.try_into().unwrap(),
                    device_id: "FAKE".into(),
                },
                tokens: SessionTokens {
                    access_token: "token".into(),
                    refresh_token: None,
                },
            }))
            .await
            .unwrap();
        client.sync_once(SyncSettings::default()).await.unwrap();
        client
    }

    async fn wait_for_timeline(
        events: &mut crate::matrix::MatrixEventRx,
        want_room: &str,
        want_gen: u64,
        needle: &str,
    ) -> (bool, Option<crate::matrix::DetachedTimeline>) {
        use crate::matrix::MatrixEvent;

        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Some(MatrixEvent::Timeline {
                        room_id,
                        generation,
                        messages,
                        reached_start,
                        detached,
                    }) if room_id == want_room
                        && generation == want_gen
                        && messages.iter().any(|m| m.body == needle) =>
                    {
                        return (reached_start, detached);
                    }
                    Some(_) => {}
                    None => panic!("the worker stopped"),
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!("timed out waiting for {needle:?} in {want_room} gen {want_gen}")
        })
    }

    async fn wait_for_restored_timeline(
        events: &mut crate::matrix::MatrixEventRx,
        want_room: &str,
        want_gen: u64,
        needle: &str,
    ) -> (bool, Option<crate::matrix::DetachedTimeline>) {
        use crate::matrix::MatrixEvent;

        let mut saw_reset = false;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Some(MatrixEvent::TimelineReset {
                        room_id,
                        generation,
                    }) if room_id == want_room && generation == want_gen => {
                        saw_reset = true;
                    }
                    Some(MatrixEvent::Timeline {
                        room_id,
                        generation,
                        messages,
                        reached_start,
                        detached,
                    }) if room_id == want_room
                        && generation == want_gen
                        && messages.iter().any(|m| m.body == needle) =>
                    {
                        assert!(saw_reset, "restored timeline must follow TimelineReset");
                        return (reached_start, detached);
                    }
                    Some(_) => {}
                    None => panic!("the worker stopped"),
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!("timed out waiting for restored {needle:?} in {want_room} gen {want_gen}")
        })
    }

    /// A `/context` jump that finishes (`on_opened`) before a late `CancelOpenEvent`
    /// arrives must restore the open thread (back in `shown`, with `TimelineReset` ahead
    /// of its timeline) so newly synced replies keep arriving in the thread.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_late_cancel_after_context_switch_restores_a_thread() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::matrix::MatrixCmd;
        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use serde_json::json;

        let room_a = "!a:localhost";
        let room_b = "!b:localhost";
        let root_a = "$roota:localhost";
        let event_b = "$targetb:localhost";
        let root_ev = json!({
            "type": "m.room.message",
            "room_id": room_a,
            "event_id": root_a,
            "sender": fake::ME,
            "origin_server_ts": 1_000,
            "content": { "msgtype": "m.text", "body": "thread root" }
        });
        let target_ev = json!({
            "type": "m.room.message",
            "room_id": room_b,
            "event_id": event_b,
            "sender": fake::ME,
            "origin_server_ts": 1_000,
            "content": { "msgtype": "m.text", "body": "in b via context" }
        });
        let thread_reply = json!({
            "type": "m.room.message",
            "room_id": room_a,
            "event_id": "$reply1:localhost",
            "sender": fake::ME,
            "origin_server_ts": 2_000,
            "content": {
                "msgtype": "m.text",
                "body": "reply after restore",
                "m.relates_to": {
                    "rel_type": "m.thread",
                    "event_id": root_a,
                    "is_falling_back": true,
                    "m.in_reply_to": { "event_id": root_a }
                }
            }
        });
        let mut joined_a = fake::joined(false, vec![]);
        joined_a["timeline"]["events"] = json!([root_ev.clone()]);
        let joined_b = fake::joined(false, vec![]);
        let root_json = root_ev.to_string();
        let target_json = target_ev.to_string();
        let context_b = json!({
            "event": target_ev,
            "events_before": [],
            "events_after": [],
            "start": "prev_b",
            "end": "next_b",
            "state": []
        })
        .to_string();
        let syncs = AtomicUsize::new(0);
        let server = fake::Server::answering(
            json!({ "join": { room_a: joined_a, room_b: joined_b } }),
            Box::new(move |request| {
                if request.path.ends_with("/sync") {
                    if syncs.fetch_add(1, Ordering::SeqCst) == 0 {
                        return None;
                    }
                    let sync = json!({
                        "next_batch": "s2",
                        "rooms": {
                            "join": {
                                room_a: {
                                    "timeline": { "events": [thread_reply], "limited": false }
                                }
                            }
                        }
                    });
                    return Some(fake::Reply::Json(sync.to_string()));
                }
                if request.path.contains("/relations/") {
                    return Some(fake::Reply::Json(r#"{"chunk":[]}"#.to_owned()));
                }
                if request.path.contains("/context/") && request.path.contains("targetb") {
                    return Some(fake::Reply::Json(context_b.clone()));
                }
                if request.path.contains("/event/") {
                    if request.path.contains("roota") {
                        return Some(fake::Reply::Json(root_json.clone()));
                    }
                    if request.path.contains("targetb") {
                        return Some(fake::Reply::Json(target_json.clone()));
                    }
                }
                None
            }),
        )
        .await;

        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) =
            live_timelines_of(client.clone(), &LeftRooms::default());

        // Open the thread in room A under gen 1.
        timelines
            .handle(MatrixCmd::OpenThread {
                room_id: room_a.to_owned(),
                root: root_a.to_owned(),
                generation: 1,
            })
            .await;
        wait_for_timeline(&mut events, room_a, 1, "thread root").await;
        assert_eq!(
            timelines.shown,
            [room_a.to_owned(), super::threads::key(room_a, Some(root_a))]
        );

        // Start a `/context` jump to room B (not in cache) and let `on_opened` switch.
        timelines
            .handle(MatrixCmd::OpenEvent {
                room_id: room_b.to_owned(),
                event_id: event_b.to_owned(),
                thread_root: None,
                generation: 2,
            })
            .await;
        let opened = tokio::time::timeout(Duration::from_secs(10), timelines.next_opened())
            .await
            .expect("context jump finished")
            .expect("open channel stayed open");
        timelines.on_opened(opened).await;
        wait_for_timeline(&mut events, room_b, 2, "in b via context").await;
        assert_eq!(timelines.shown, [room_b]);

        // Cancel arrives late: worker restores thread A under gen 1 and puts it back in shown.
        timelines
            .handle(MatrixCmd::CancelOpenEvent { generation: 2 })
            .await;
        assert_eq!(
            timelines.shown,
            [room_a.to_owned(), super::threads::key(room_a, Some(root_a))]
        );
        wait_for_restored_timeline(&mut events, room_a, 1, "thread root").await;

        // A reply synced into the thread reaches gen 1.
        client.sync_once(SyncSettings::default()).await.unwrap();
        wait_for_timeline(&mut events, room_a, 1, "reply after restore").await;
        drop(server);
    }

    /// A late cancel while viewing a detached `/context` slice restores that slice under
    /// its original generation, resets its `reached_start`/`reached_end` flags (so
    /// pagination works again), and keeps `PaginateForwards` wired to it. When a jump is
    /// accepted instead of cancelled, `drop_idle` and matching `Paginate` clear the
    /// stashed slice so it is never leaked.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_late_cancel_from_a_detached_slice_restores_the_slice_and_forgets_its_bounds() {
        use std::sync::atomic::Ordering;

        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};
        use serde_json::json;

        let room_a = "!a:localhost";
        let room_b = "!b:localhost";
        let a_old = "$aold:localhost";
        let b_old = "$bold:localhost";
        let ev = |room: &str, id: &str, ts: u64, body: &str| {
            json!({
                "type": "m.room.message",
                "room_id": room,
                "event_id": id,
                "sender": fake::ME,
                "origin_server_ts": ts,
                "content": { "msgtype": "m.text", "body": body }
            })
        };
        let a_old_ev = ev(room_a, a_old, 1_000, "old in a");
        let a_newer_ev = ev(room_a, "$anewer:localhost", 1_500, "newer in a");
        let b_old_ev = ev(room_b, b_old, 1_000, "old in b");
        let a_old_json = a_old_ev.to_string();
        let b_old_json = b_old_ev.to_string();
        let ctx_a = json!({
            "event": a_old_ev,
            "events_before": [],
            "events_after": [],
            "start": "prev_a",
            "end": "next_a",
            "state": []
        })
        .to_string();
        let ctx_b = json!({
            "event": b_old_ev,
            "events_before": [],
            "events_after": [],
            "start": "prev_b",
            "end": "next_b",
            "state": []
        })
        .to_string();
        let fwd_a = json!({ "chunk": [a_newer_ev], "start": "next_a" }).to_string();
        let empty_page = json!({ "chunk": [], "start": "prev_a" }).to_string();
        let server = fake::Server::answering(
            json!({
                "join": {
                    room_a: fake::joined(false, vec![]),
                    room_b: fake::joined(false, vec![]),
                }
            }),
            Box::new(move |request| {
                if request.path.contains("/context/") {
                    if request.path.contains("aold") {
                        return Some(fake::Reply::Json(ctx_a.clone()));
                    }
                    if request.path.contains("bold") {
                        return Some(fake::Reply::Json(ctx_b.clone()));
                    }
                }
                if request.path.contains("/event/") {
                    if request.path.contains("aold") {
                        return Some(fake::Reply::Json(a_old_json.clone()));
                    }
                    if request.path.contains("bold") {
                        return Some(fake::Reply::Json(b_old_json.clone()));
                    }
                }
                if request.path.contains("/messages") {
                    if request.query.contains("dir=f") {
                        return Some(fake::Reply::Json(fwd_a.clone()));
                    }
                    return Some(fake::Reply::Json(empty_page.clone()));
                }
                None
            }),
        )
        .await;

        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) =
            live_timelines_of(client, &LeftRooms::default());

        // Jump 1: open detached slice `$aold` in room A (gen 1).
        timelines
            .handle(MatrixCmd::OpenEvent {
                room_id: room_a.to_owned(),
                event_id: a_old.to_owned(),
                thread_root: None,
                generation: 1,
            })
            .await;
        let opened = tokio::time::timeout(Duration::from_secs(10), timelines.next_opened())
            .await
            .unwrap()
            .unwrap();
        timelines.on_opened(opened).await;
        let (_, detached) = wait_for_timeline(&mut events, room_a, 1, "old in a").await;
        assert_eq!(
            detached.as_ref().map(|d| d.target_event.as_str()),
            Some(a_old)
        );
        // Simulate that both bounds had been marked reached before the next jump.
        if let Some(super::ActiveStream {
            kind:
                super::StreamKind::Detached {
                    reached_start,
                    reached_end,
                    ..
                },
            ..
        }) = &timelines.active
        {
            reached_start.store(true, Ordering::Release);
            reached_end.store(true, Ordering::Release);
        } else {
            panic!("expected active detached slice");
        }

        // Jump 2: switch to detached slice `$bold` in room B (gen 2), stashing slice 1.
        timelines
            .handle(MatrixCmd::OpenEvent {
                room_id: room_b.to_owned(),
                event_id: b_old.to_owned(),
                thread_root: None,
                generation: 2,
            })
            .await;
        let opened = tokio::time::timeout(Duration::from_secs(10), timelines.next_opened())
            .await
            .unwrap()
            .unwrap();
        timelines.on_opened(opened).await;
        wait_for_timeline(&mut events, room_b, 2, "old in b").await;
        assert!(timelines.before_jump.is_some());
        assert!(timelines.next_idle().is_some());

        // Late cancel of gen 2 restores slice 1 with fresh bounds and `shown == [room_a]`.
        timelines
            .handle(MatrixCmd::CancelOpenEvent { generation: 2 })
            .await;
        assert_eq!(timelines.shown, [room_a]);
        let (reached_start, detached) =
            wait_for_restored_timeline(&mut events, room_a, 1, "old in a").await;
        assert!(!reached_start);
        let detached = detached.expect("restored view stays detached");
        assert_eq!(detached.target_event, a_old);
        assert!(!detached.reached_end);

        // Forward pagination still works on the restored slice.
        timelines
            .handle(MatrixCmd::PaginateForwards {
                room_id: room_a.to_owned(),
                generation: 1,
            })
            .await;
        let mut saw_newer = false;
        let mut saw_done = false;
        tokio::time::timeout(Duration::from_secs(10), async {
            while !(saw_newer && saw_done) {
                match events.recv().await {
                    Some(MatrixEvent::Timeline {
                        room_id,
                        generation: 1,
                        messages,
                        ..
                    }) if room_id == room_a && messages.iter().any(|m| m.body == "newer in a") => {
                        saw_newer = true;
                    }
                    Some(MatrixEvent::PaginatedForwards {
                        generation: 1,
                        reached_end: true,
                    }) => {
                        saw_done = true;
                    }
                    Some(_) => {}
                    None => panic!("the worker stopped"),
                }
            }
        })
        .await
        .expect("forward pagination worked on the restored detached slice");

        // An accepted jump drops `before_jump` on `drop_idle`...
        timelines
            .handle(MatrixCmd::OpenEvent {
                room_id: room_b.to_owned(),
                event_id: b_old.to_owned(),
                thread_root: None,
                generation: 3,
            })
            .await;
        let opened = tokio::time::timeout(Duration::from_secs(10), timelines.next_opened())
            .await
            .unwrap()
            .unwrap();
        timelines.on_opened(opened).await;
        assert!(timelines.before_jump.is_some());
        timelines
            .drop_idle(crate::time::Instant::now() + super::IDLE_TIMELINE + Duration::from_secs(1));
        assert!(timelines.before_jump.is_none());

        // ...and drops it immediately when the UI paginates the jump's generation.
        timelines
            .handle(MatrixCmd::OpenEvent {
                room_id: room_a.to_owned(),
                event_id: a_old.to_owned(),
                thread_root: None,
                generation: 4,
            })
            .await;
        let opened = tokio::time::timeout(Duration::from_secs(10), timelines.next_opened())
            .await
            .unwrap()
            .unwrap();
        timelines.on_opened(opened).await;
        assert!(timelines.before_jump.is_some());
        timelines
            .handle(MatrixCmd::Paginate {
                room_id: room_a.to_owned(),
                generation: 4,
            })
            .await;
        assert!(timelines.before_jump.is_none());
        drop(server);
    }

    /// A late cancel when no room was open stops the jump's forwarder and empties `shown`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_late_cancel_with_no_room_open_stops_the_jumps_forwarder() {
        use crate::matrix::MatrixCmd;
        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use serde_json::json;

        let room_a = "!a:localhost";
        let mut joined_a = fake::joined(false, vec![]);
        joined_a["timeline"]["events"] = json!([{
            "type": "m.room.message",
            "room_id": room_a,
            "event_id": "$a1:localhost",
            "sender": fake::ME,
            "origin_server_ts": 1_000,
            "content": { "msgtype": "m.text", "body": "in a" }
        }]);
        let server = fake::Server::start(json!({ "join": { room_a: joined_a } })).await;
        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) =
            live_timelines_of(client, &LeftRooms::default());

        // Warm room A, then close the chat so no room is open.
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: room_a.to_owned(),
                generation: 1,
            })
            .await;
        wait_for_timeline(&mut events, room_a, 1, "in a").await;
        timelines.handle(MatrixCmd::CloseRoom).await;
        assert!(timelines.active.is_none() && timelines.shown.is_empty());

        // Fast-path jump switches to room A under gen 2, then cancel arrives late.
        timelines
            .handle(MatrixCmd::OpenEvent {
                room_id: room_a.to_owned(),
                event_id: "$a1:localhost".to_owned(),
                thread_root: None,
                generation: 2,
            })
            .await;
        wait_for_timeline(&mut events, room_a, 2, "in a").await;
        let jump_forwarder = timelines
            .forwarder
            .as_ref()
            .expect("jump forwarder running")
            .abort_handle();

        timelines
            .handle(MatrixCmd::CancelOpenEvent { generation: 2 })
            .await;
        assert!(timelines.forwarder.is_none());
        assert!(timelines.active.is_none());
        assert!(timelines.before_jump.is_none());
        assert!(timelines.shown.is_empty());
        tokio::time::timeout(Duration::from_secs(5), async {
            while !jump_forwarder.is_finished() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("jump forwarder stopped");
        drop(server);
    }

    /// Every timeline built for a room gets its own internal id prefix, so item ids from
    /// two timelines (such as a live timeline and a jump slice) never collide.
    #[tokio::test(flavor = "multi_thread")]
    async fn each_built_timeline_gets_its_own_item_id_prefix() {
        use std::collections::HashSet;

        use crate::matrix::spaces::fake;
        use serde_json::json;

        let room_id = "!r:localhost";
        let mut joined = fake::joined(false, vec![]);
        joined["timeline"]["events"] = json!([{
            "type": "m.room.message",
            "room_id": room_id,
            "event_id": "$m1:localhost",
            "sender": fake::ME,
            "origin_server_ts": 1_000,
            "content": { "msgtype": "m.text", "body": "hello" }
        }]);
        let server = fake::Server::start(json!({ "join": { room_id: joined } })).await;
        let client = fake_client_with_cache(&server.url).await;
        let parsed = <&matrix_sdk::ruma::RoomId>::try_from(room_id).unwrap();
        let room = client.get_room(parsed).expect("synced room");

        let first = super::room_timeline(&room).await.unwrap();
        let second = super::room_timeline(&room).await.unwrap();
        let first_ids: HashSet<String> = first
            .items()
            .await
            .iter()
            .map(|item| item.unique_id().0.clone())
            .collect();
        let second_ids: HashSet<String> = second
            .items()
            .await
            .iter()
            .map(|item| item.unique_id().0.clone())
            .collect();

        assert!(!first_ids.is_empty());
        assert!(!second_ids.is_empty());
        assert!(first_ids.iter().all(|id| id.starts_with('t')));
        assert!(second_ids.iter().all(|id| id.starts_with('t')));
        assert!(
            first_ids.is_disjoint(&second_ids),
            "ids collided across timelines: {first_ids:?} vs {second_ids:?}"
        );
        drop(server);
    }

    /// A cancel that arrives while the jump is still pending (or after a jump failed)
    /// leaves the open room's forwarder running without restarting or resetting it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancel_in_time_and_a_cancel_after_failure_leave_the_open_room_alone() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};
        use serde_json::json;

        let room_a = "!a:localhost";
        let room_b = "!b:localhost";
        let msg = |room: &str, id: &str, ts: u64, body: &str| {
            json!({
                "type": "m.room.message",
                "room_id": room,
                "event_id": id,
                "sender": fake::ME,
                "origin_server_ts": ts,
                "content": { "msgtype": "m.text", "body": body }
            })
        };
        let mut joined_a = fake::joined(false, vec![]);
        joined_a["timeline"]["events"] = json!([msg(room_a, "$a1:localhost", 1_000, "in a")]);
        let later_a = msg(room_a, "$a2:localhost", 2_000, "later in a");
        let syncs = AtomicUsize::new(0);
        let server = fake::Server::answering(
            json!({
                "join": {
                    room_a: joined_a,
                    room_b: fake::joined(false, vec![]),
                }
            }),
            Box::new(move |request| {
                if request.path.ends_with("/sync") {
                    if syncs.fetch_add(1, Ordering::SeqCst) == 0 {
                        return None;
                    }
                    let sync = json!({
                        "next_batch": "s2",
                        "rooms": {
                            "join": {
                                room_a: {
                                    "timeline": { "events": [later_a], "limited": false }
                                }
                            }
                        }
                    });
                    return Some(fake::Reply::Json(sync.to_string()));
                }
                if request.path.contains("/event/") {
                    // Hold `/event/` indefinitely so the jump stays pending.
                    return Some(fake::Reply::Never);
                }
                None
            }),
        )
        .await;

        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) =
            live_timelines_of(client.clone(), &LeftRooms::default());

        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: room_a.to_owned(),
                generation: 1,
            })
            .await;
        wait_for_timeline(&mut events, room_a, 1, "in a").await;
        let original = timelines
            .forwarder
            .as_ref()
            .expect("room A forwarder running")
            .abort_handle();

        // 1. Cancel arrives in time while `/event/` is still in flight.
        timelines
            .handle(MatrixCmd::OpenEvent {
                room_id: room_b.to_owned(),
                event_id: "$b1:localhost".to_owned(),
                thread_root: None,
                generation: 2,
            })
            .await;
        assert_eq!(timelines.pending_open_event_gen, Some(2));
        timelines
            .handle(MatrixCmd::CancelOpenEvent { generation: 2 })
            .await;
        assert!(timelines.pending_open_event_gen.is_none());
        assert!(!original.is_finished(), "original forwarder stayed running");
        assert_eq!(timelines.shown, [room_a]);

        // 2. Jump fails (`JumpFailed`), then a late cancel arrives for it.
        timelines
            .handle(MatrixCmd::OpenEvent {
                room_id: "!missing:localhost".to_owned(),
                event_id: "$x:localhost".to_owned(),
                thread_root: None,
                generation: 3,
            })
            .await;
        timelines
            .handle(MatrixCmd::CancelOpenEvent { generation: 3 })
            .await;
        assert!(!original.is_finished(), "original forwarder stayed running");
        assert_eq!(timelines.shown, [room_a]);

        // Drain queued events: we saw JumpFailed(3), and no TimelineReset was emitted.
        let mut saw_failed = false;
        while let Ok(event) = events.try_recv() {
            match event {
                MatrixEvent::JumpFailed { generation: 3, .. } => saw_failed = true,
                MatrixEvent::TimelineReset { .. } => {
                    panic!("in-time / post-failure cancel must not reset the open room")
                }
                _ => {}
            }
        }
        assert!(saw_failed);

        // Live updates keep flowing on the original forwarder.
        client.sync_once(SyncSettings::default()).await.unwrap();
        wait_for_timeline(&mut events, room_a, 1, "later in a").await;
        drop(server);
    }

    /// Two jumps in a row that both switch before the UI cancels them still restore the
    /// original room the UI never left.
    #[tokio::test(flavor = "multi_thread")]
    async fn chained_jumps_cancelled_late_restore_the_original_room() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::matrix::MatrixCmd;
        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use serde_json::json;

        let (room_a, room_b, room_c) = ("!a:localhost", "!b:localhost", "!c:localhost");
        let msg = |room: &str, id: &str, ts: u64, body: &str| {
            json!({
                "type": "m.room.message",
                "room_id": room,
                "event_id": id,
                "sender": fake::ME,
                "origin_server_ts": ts,
                "content": { "msgtype": "m.text", "body": body }
            })
        };
        let joined = |room: &str, id: &str, body: &str| {
            let mut j = fake::joined(false, vec![]);
            j["timeline"]["events"] = json!([msg(room, id, 1_000, body)]);
            j
        };
        let later_a = msg(room_a, "$a2:localhost", 2_000, "later in a");
        let syncs = AtomicUsize::new(0);
        let server = fake::Server::answering(
            json!({
                "join": {
                    room_a: joined(room_a, "$a1:localhost", "in a"),
                    room_b: joined(room_b, "$b1:localhost", "in b"),
                    room_c: joined(room_c, "$c1:localhost", "in c"),
                }
            }),
            Box::new(move |request| {
                if !request.path.ends_with("/sync") || syncs.fetch_add(1, Ordering::SeqCst) == 0 {
                    return None;
                }
                let sync = json!({
                    "next_batch": "s2",
                    "rooms": {
                        "join": {
                            room_a: {
                                "timeline": { "events": [later_a], "limited": false }
                            }
                        }
                    }
                });
                Some(fake::Reply::Json(sync.to_string()))
            }),
        )
        .await;

        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) =
            live_timelines_of(client.clone(), &LeftRooms::default());

        // Warm B and C, then open A (gen 3).
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: room_b.to_owned(),
                generation: 1,
            })
            .await;
        wait_for_timeline(&mut events, room_b, 1, "in b").await;
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: room_c.to_owned(),
                generation: 2,
            })
            .await;
        wait_for_timeline(&mut events, room_c, 2, "in c").await;
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: room_a.to_owned(),
                generation: 3,
            })
            .await;
        wait_for_timeline(&mut events, room_a, 3, "in a").await;

        // Jump 1 (gen 4) switches to B; before the UI hears it, jump 2 cancels gen 4 and
        // asks for C (gen 5), which also switches fast; then the UI cancels gen 5 late.
        timelines
            .handle(MatrixCmd::OpenEvent {
                room_id: room_b.to_owned(),
                event_id: "$b1:localhost".to_owned(),
                thread_root: None,
                generation: 4,
            })
            .await;
        wait_for_timeline(&mut events, room_b, 4, "in b").await;
        timelines
            .handle(MatrixCmd::CancelOpenEvent { generation: 4 })
            .await;
        let mid_forwarder = timelines
            .forwarder
            .as_ref()
            .expect("mid-restore forwarder running")
            .abort_handle();
        timelines
            .handle(MatrixCmd::OpenEvent {
                room_id: room_c.to_owned(),
                event_id: "$c1:localhost".to_owned(),
                thread_root: None,
                generation: 5,
            })
            .await;
        wait_for_timeline(&mut events, room_c, 5, "in c").await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while !mid_forwarder.is_finished() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("superseded forwarder finished");
        while events.try_recv().is_ok() {}
        timelines
            .handle(MatrixCmd::CancelOpenEvent { generation: 5 })
            .await;

        assert_eq!(timelines.shown, [room_a]);
        wait_for_restored_timeline(&mut events, room_a, 3, "in a").await;
        client.sync_once(SyncSettings::default()).await.unwrap();
        wait_for_timeline(&mut events, room_a, 3, "later in a").await;
        drop(server);
    }

    /// A message of the stand-in server's rooms: `sender` said `body` in `room`;
    /// `thread`: as a reply in the thread that starts at that event.
    pub(super) fn said(
        room: &str,
        id: &str,
        sender: &str,
        body: &str,
        thread: Option<&str>,
    ) -> serde_json::Value {
        let mut content = serde_json::json!({ "msgtype": "m.text", "body": body });
        if let Some(root) = thread {
            content["m.relates_to"] = serde_json::json!({
                "rel_type": "m.thread", "event_id": root, "is_falling_back": true,
                "m.in_reply_to": { "event_id": root },
            });
        }
        serde_json::json!({
            "type": "m.room.message", "room_id": room, "event_id": id,
            "sender": sender, "origin_server_ts": 1_000, "content": content,
        })
    }

    /// The timelines of a client of a stand-in server whose one sync brings `rooms`
    /// (as the `join` of a sync); and the server, to be kept while they are used.
    async fn opened_with(
        rooms: serde_json::Value,
    ) -> (
        crate::matrix::spaces::fake::Server,
        matrix_sdk::Client,
        super::Timelines,
        crate::matrix::MatrixEventRx,
        (
            tokio::sync::watch::Sender<super::IgnoredSet>,
            tokio::sync::watch::Sender<u64>,
        ),
    ) {
        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;

        let server = fake::Server::start(serde_json::json!({ "join": rooms })).await;
        let client = fake_client_with_cache(&server.url).await;
        let (timelines, events, watches) = live_timelines_of(client.clone(), &LeftRooms::default());
        (server, client, timelines, events, watches)
    }

    /// The first timeline of `room` under `generation` that `ready` accepts.
    pub(in crate::matrix) async fn timeline_where(
        events: &mut crate::matrix::MatrixEventRx,
        room: &str,
        generation: u64,
        ready: impl Fn(&[crate::model::Message]) -> bool,
    ) -> Vec<crate::model::Message> {
        use crate::matrix::MatrixEvent;

        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await {
                    Some(MatrixEvent::Timeline {
                        room_id,
                        generation: shown,
                        messages,
                        ..
                    }) if room_id == room && shown == generation && ready(&messages) => {
                        return messages;
                    }
                    Some(_) => {}
                    None => panic!("the worker stopped"),
                }
            }
        })
        .await
        .expect("timed out waiting for the timeline")
    }

    pub(super) fn message_of<'a>(
        messages: &'a [crate::model::Message],
        event: &str,
    ) -> Option<&'a crate::model::Message> {
        use crate::model::ItemRef;
        messages
            .iter()
            .find(|message| message.item == Some(ItemRef::Event(event.to_owned())))
    }

    /// A request to verify says so in our words, and what became of it: where it is over
    /// already, and as soon as it is over where it was open.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_to_verify_says_what_became_of_it() {
        use crate::matrix::MatrixCmd;
        use crate::matrix::spaces::fake;
        use matrix_sdk::config::SyncSettings;
        use serde_json::json;

        const ROOM: &str = "!chat:localhost";
        let bob = "@bob:localhost";
        let event = |kind: &str, id: &str, sender: &str, content: serde_json::Value| {
            json!({
                "type": kind, "room_id": ROOM, "event_id": id, "sender": sender,
                "origin_server_ts": 1_000, "content": content,
            })
        };
        let request = |id: &str, sender: &str, to: &str| {
            let content = json!({
                "msgtype": "m.key.verification.request", "from_device": "THEIRS", "to": to,
                "body": "your client does not support in-chat key verification",
                "methods": ["m.sas.v1"],
            });
            event("m.room.message", id, sender, content)
        };
        let step = |kind: &str, id: &str, sender: &str, of: &str, code: Option<&str>| {
            let mut content = json!({
                "m.relates_to": { "rel_type": "m.reference", "event_id": of },
            });
            if let Some(code) = code {
                content["code"] = code.into();
                content["reason"] = "".into();
            }
            let kind = format!("m.key.verification.{kind}");
            event(&kind, id, sender, content)
        };
        let mut chat = fake::joined(false, vec![]);
        chat["timeline"]["events"] = json!([
            request("$first:localhost", bob, fake::ME),
            step("done", "$1:localhost", bob, "$first:localhost", None),
            step("done", "$2:localhost", fake::ME, "$first:localhost", None),
            request("$second:localhost", fake::ME, bob),
        ]);
        let mut later = fake::joined(false, vec![]);
        later["timeline"]["events"] = json!([step(
            "cancel",
            "$3:localhost",
            bob,
            "$second:localhost",
            Some("m.mismatched_sas")
        )]);
        let later = json!({ "next_batch": "s2", "rooms": { "join": { ROOM: later } } }).to_string();
        let server = fake::Server::answering(
            json!({ "join": { ROOM: chat } }),
            Box::new(move |request| {
                (request.path.ends_with("/sync") && request.query.contains("since=s1"))
                    .then(|| fake::Reply::Json(later.clone()))
            }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let (events, mut received) = crate::matrix::matrix_event_channel();
        let (_ignored, ignored) = tokio::sync::watch::channel(super::IgnoredSet::default());
        let (_refresh, refresh) = tokio::sync::watch::channel(0u64);
        let mut timelines = super::Timelines::new(
            client.clone(),
            events,
            ignored,
            refresh,
            crate::matrix::people::OwnRoomNames::default(),
            crate::matrix::left::LeftRooms::default(),
        );
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: ROOM.to_owned(),
                generation: 1,
            })
            .await;
        let bodies = |messages: &[crate::model::Message]| -> Vec<String> {
            messages
                .iter()
                .filter(|message| message.event_id().is_some())
                .map(|message| message.body.clone())
                .collect()
        };
        let shown = |first: &str, second: &str| {
            let wanted = [first.to_owned(), second.to_owned()];
            move |messages: &[crate::model::Message]| bodies(messages) == wanted
        };
        let completed = "Asked to verify · completed";
        let open = shown(completed, "Asked to verify");
        timeline_where(&mut received, ROOM, 1, open).await;
        let settings = SyncSettings::default().token("s1");
        client.sync_once(settings).await.unwrap();
        let over = shown(completed, "Asked to verify · ⚠ the emoji did not match");
        timeline_where(&mut received, ROOM, 1, over).await;
        drop(server);
    }

    /// What ends requests in other rooms, however much of it, does not touch the open room,
    /// and what ends its own is not lost among it.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_ends_a_request_is_heard_in_its_own_room_and_among_much_else() {
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};
        use matrix_sdk::config::SyncSettings;
        use serde_json::{Value, json};

        const ROOM: &str = "!chat:localhost";
        let (bob, eve) = ("@bob:localhost", "@eve:localhost");
        let event = |room: &str, kind: &str, id: String, sender: &str, content: Value| {
            json!({
                "type": kind, "room_id": room, "event_id": id, "sender": sender,
                "origin_server_ts": 1_000, "content": content,
            })
        };
        let step = |room: &str, kind: &str, id: String, sender: &str| {
            let content = json!({
                "code": "m.mismatched_sas", "reason": "",
                "m.relates_to": { "rel_type": "m.reference", "event_id": "$asked:localhost" },
            });
            let kind = format!("m.key.verification.{kind}");
            event(room, &kind, id, sender, content)
        };
        let with = |events: Vec<Value>| {
            let mut chat = fake::joined(false, vec![]);
            chat["timeline"]["events"] = events.into();
            chat
        };
        let asked = json!({
            "msgtype": "m.key.verification.request", "from_device": "THEIRS", "to": fake::ME,
            "body": "", "methods": ["m.sas.v1"],
        });
        let asked = event(
            ROOM,
            "m.room.message",
            "$asked:localhost".into(),
            bob,
            asked,
        );
        let elsewhere = |batch: u32| {
            let rooms = (0..60).map(|n| {
                let room = format!("!other{n}:localhost");
                let end = step(&room, "cancel", format!("$end{batch}.{n}:localhost"), bob);
                (room, with(vec![end]))
            });
            rooms.collect::<serde_json::Map<_, _>>()
        };
        // First the other rooms alone, then all of them with the open one.
        let others = elsewhere(1);
        let mut all = elsewhere(2);
        let mut said = vec![step(ROOM, "cancel", "$over:localhost".into(), bob)];
        said.extend((0..300).map(|n| step(ROOM, "done", format!("$eve{n}:localhost"), eve)));
        all.insert(ROOM.to_owned(), with(said));
        let answer = |next: &str, rooms: serde_json::Map<String, Value>| {
            json!({ "next_batch": next, "rooms": { "join": rooms } }).to_string()
        };
        let (others, all) = (answer("s2", others), answer("s3", all));
        let server = fake::Server::answering(
            json!({ "join": { ROOM: with(vec![asked]) } }),
            Box::new(move |request| {
                let since =
                    |token: &str| request.path.ends_with("/sync") && request.query.contains(token);
                if since("since=s1") {
                    Some(fake::Reply::Json(others.clone()))
                } else {
                    since("since=s2").then(|| fake::Reply::Json(all.clone()))
                }
            }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let left = crate::matrix::left::LeftRooms::default();
        let (mut timelines, mut events, _watches) = live_timelines_of(client.clone(), &left);
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: ROOM.to_owned(),
                generation: 1,
            })
            .await;
        let says = |words: &'static str| {
            move |messages: &[crate::model::Message]| {
                message_of(messages, "$asked:localhost").is_some_and(|m| m.body == words)
            }
        };
        timeline_where(&mut events, ROOM, 1, says("Asked to verify")).await;
        // What opening the room brings settles.
        let quiet = Duration::from_millis(1500);
        while let Ok(Some(_)) = tokio::time::timeout(quiet, events.recv()).await {}

        let sync = |since: &str| client.sync_once(SyncSettings::default().token(since));
        sync("s1").await.unwrap();
        while let Ok(event) = tokio::time::timeout(quiet, events.recv()).await {
            let event = event.expect("the worker stopped");
            assert!(
                !matches!(event, MatrixEvent::Timeline { .. }),
                "the open room was sent again for the others"
            );
        }
        sync("s2").await.unwrap();
        let warned = says("Asked to verify · ⚠ the emoji did not match");
        timeline_where(&mut events, ROOM, 1, warned).await;
        drop(server);
    }

    /// The timeline is there before the store has said what became of its requests, however
    /// many there are, and says it as soon as that is known.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_room_with_many_requests_to_verify_does_not_wait_for_the_store() {
        use crate::matrix::MatrixCmd;
        use crate::matrix::asked::SLOW;
        use crate::matrix::spaces::fake;
        use serde_json::json;

        let bob = "@bob:localhost";
        let event = |kind: &str, id: String, sender: &str, content: serde_json::Value| {
            json!({
                "type": kind, "room_id": SLOW, "event_id": id, "sender": sender,
                "origin_server_ts": 1_000, "content": content,
            })
        };
        let mut said = Vec::new();
        for n in 0..8 {
            let id = format!("$asked{n}:localhost");
            let content = json!({
                "msgtype": "m.key.verification.request", "from_device": "THEIRS",
                "to": fake::ME, "body": "", "methods": ["m.sas.v1"],
            });
            said.push(event("m.room.message", id.clone(), bob, content));
            let content = json!({
                "code": "m.mismatched_sas", "reason": "",
                "m.relates_to": { "rel_type": "m.reference", "event_id": id },
            });
            let id = format!("$over{n}:localhost");
            said.push(event("m.key.verification.cancel", id, bob, content));
        }
        let mut chat = fake::joined(false, vec![]);
        chat["timeline"]["events"] = said.into();
        let (_server, _client, mut timelines, mut events, _watches) =
            opened_with(json!({ SLOW: chat })).await;
        let opened = std::time::Instant::now();
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: SLOW.to_owned(),
                generation: 1,
            })
            .await;
        let saying = |messages: &[crate::model::Message], words: &str| {
            let said = messages.iter().filter(|message| message.body == words);
            said.count()
        };
        let there = |messages: &[crate::model::Message]| {
            messages.iter().filter(|m| m.event_id().is_some()).count() == 8
        };
        let first = timeline_where(&mut events, SLOW, 1, there).await;
        let waited = opened.elapsed();
        assert_eq!(saying(&first, "Asked to verify"), 8);
        // The store takes half a second for each of them.
        assert!(waited < Duration::from_secs(2), "{waited:?}");
        let warned = "Asked to verify · ⚠ the emoji did not match";
        let all = |messages: &[crate::model::Message]| saying(messages, warned) == 8;
        timeline_where(&mut events, SLOW, 1, all).await;
    }

    /// Ignoring or unignoring someone has the SDK clear every room's event cache in place
    /// (`EventCache::clear_all_rooms`, from its task that watches the ignore list). The
    /// timelines on it, shown or kept, start over from the same empty cache a new one
    /// would, so the session keeps them; the shown one is told to start over.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cleared_event_cache_starts_the_timelines_over_in_place() {
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};

        let (kept, shown) = ("!kept:localhost", "!shown:localhost");
        let mut joined_kept = fake::joined(false, vec![]);
        joined_kept["timeline"]["events"] =
            serde_json::json!([said(kept, "$k:localhost", fake::ME, "in kept", None)]);
        let mut joined_shown = fake::joined(false, vec![]);
        joined_shown["timeline"]["events"] =
            serde_json::json!([said(shown, "$s:localhost", fake::ME, "in shown", None)]);
        let (server, client, mut timelines, mut events, _watches) =
            opened_with(serde_json::json!({ kept: joined_kept, shown: joined_shown })).await;
        for (room, generation, body) in [(kept, 1, "in kept"), (shown, 2, "in shown")] {
            timelines
                .handle(MatrixCmd::OpenRoom {
                    room_id: room.to_owned(),
                    generation,
                })
                .await;
            wait_for_timeline(&mut events, room, generation, body).await;
        }
        let kept_key = super::threads::key(kept, None);
        let shown_key = super::threads::key(shown, None);
        let before = [&kept_key, &shown_key].map(|key| timelines.cached(key).unwrap());

        client
            .event_cache()
            .expect("the event cache is on")
            .clear_all_rooms()
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Some(MatrixEvent::TimelineReset {
                        room_id,
                        generation: 2,
                    }) if room_id == shown => return,
                    Some(_) => {}
                    None => panic!("the worker stopped"),
                }
            }
        })
        .await
        .expect("the shown timeline was told to start over");
        let after = [&kept_key, &shown_key].map(|key| timelines.cached(key).unwrap());
        for (before, after) in before.iter().zip(&after) {
            assert!(
                std::sync::Arc::ptr_eq(before, after),
                "the same timeline, kept"
            );
            // What the cache had is gone from it too (the stand-in server has nothing
            // older to page back to).
            tokio::time::timeout(Duration::from_secs(10), async {
                while after.items().await.iter().any(|item| {
                    item.as_event()
                        .and_then(|event| event.content().as_message())
                        .is_some_and(|message| message.body().starts_with("in "))
                }) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the timeline started over");
        }
        drop(server);
    }

    /// Leaving a room (via sync or locally in `LeftRooms`, or while `m.read` is in flight)
    /// and invited rooms must never trigger read receipts (`m.read` / `m.fully_read`) or
    /// `m.marked_unread` account-data requests (which servers answer with 403 Forbidden).
    #[tokio::test(flavor = "multi_thread")]
    async fn marking_a_room_not_joined_sends_no_receipts() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};
        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::ruma::room_id;

        let (left_sync, invited, left_local, mid_flight, still_joined) = (
            "!left:localhost",
            "!invited:localhost",
            "!gone:localhost",
            "!mid:localhost",
            "!joined:localhost",
        );
        let mk_joined = |rid: &str, ev: &str| {
            let mut r = fake::joined(false, vec![]);
            r["timeline"]["events"] =
                serde_json::json!([said(rid, ev, "@bob:localhost", "hi", None)]);
            r
        };
        let initial_rooms = serde_json::json!({
            "join": {
                left_sync: mk_joined(left_sync, "$ev_left:localhost"),
                left_local: mk_joined(left_local, "$ev_gone:localhost"),
                mid_flight: mk_joined(mid_flight, "$ev_mid:localhost"),
                still_joined: mk_joined(still_joined, "$ev_joined:localhost"),
            },
            "invite": {
                invited: {
                    "invite_state": {
                        "events": [
                            {
                                "type": "m.room.member",
                                "state_key": fake::ME,
                                "sender": "@bob:localhost",
                                "content": { "membership": "invite" }
                            }
                        ]
                    }
                }
            }
        });
        let leave_now = Arc::new(AtomicBool::new(false));
        let leave_flag = leave_now.clone();
        let left = LeftRooms::default();
        let left_mid = left.clone();
        let server = fake::Server::answering(
            initial_rooms,
            Box::new(move |req| {
                if req.path.starts_with("/_matrix/client/v3/sync")
                    && leave_flag.load(Ordering::SeqCst)
                {
                    return Some(fake::Reply::Json(
                        serde_json::json!({
                            "next_batch": "s2",
                            "rooms": {
                                "leave": {
                                    left_sync: {
                                        "state": { "events": [] },
                                        "timeline": { "events": [] }
                                    }
                                }
                            }
                        })
                        .to_string(),
                    ));
                }
                // Simulate leaving `!mid:localhost` while its `m.read` receipt is in flight:
                // `m.fully_read` must not go out after `m.read` returns.
                if req.method == "POST"
                    && (req.path.contains(mid_flight) || req.path.contains("%21mid%3Alocalhost"))
                    && req.path.contains("/receipt/m.read/")
                {
                    left_mid.mark(room_id!("!mid:localhost"));
                }
                None
            }),
        )
        .await;

        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) = live_timelines_of(client.clone(), &left);

        // Open and cache timelines for every joined room before leaving any of them.
        for (gen_id, room) in [
            (1, left_sync),
            (2, left_local),
            (3, mid_flight),
            (4, still_joined),
        ] {
            timelines
                .handle(MatrixCmd::OpenRoom {
                    room_id: room.to_owned(),
                    generation: gen_id,
                })
                .await;
            wait_for_timeline(&mut events, room, gen_id, "hi").await;
        }

        // 1. Move `!left:localhost` to `RoomState::Left` via sync.
        leave_now.store(true, Ordering::SeqCst);
        client
            .sync_once(SyncSettings::default().token("s1"))
            .await
            .expect("leave sync");
        assert_eq!(
            client
                .get_room(room_id!("!left:localhost"))
                .expect("left room known")
                .state(),
            matrix_sdk::RoomState::Left
        );

        // 2. Mark `!gone:localhost` left locally while its SDK state is still Joined.
        left.mark(room_id!("!gone:localhost"));

        // Send MarkRead + SetUnread for all non-joined / left / mid-flight / joined rooms.
        for room in [left_sync, invited, left_local, mid_flight, still_joined] {
            timelines
                .handle(MatrixCmd::MarkRead {
                    room_id: room.to_owned(),
                    public: true,
                })
                .await;
        }
        timelines
            .handle(MatrixCmd::SetUnread {
                room_id: left_sync.to_owned(),
                unread: true,
            })
            .await;

        // Wait for all spawned receipt actions to finish.
        tokio::time::timeout(Duration::from_secs(10), async {
            while timelines.actions.join_next().await.is_some() {}
        })
        .await
        .expect("actions drained");
        // Give the UnreadFlags queue task a turn if anything had been queued.
        tokio::time::sleep(Duration::from_millis(50)).await;
        // Drain any accidental ActionFailed from SetUnread on left room.
        while let Ok(ev) = events.try_recv() {
            assert!(
                !matches!(ev, MatrixEvent::ActionFailed(_)),
                "unexpected failure: {ev:?}"
            );
        }

        let requests = server.requests();
        let receipt_paths = |rid: &str, enc: &str| -> Vec<String> {
            requests
                .iter()
                .filter(|r| {
                    r.path.contains("/receipt/") && (r.path.contains(rid) || r.path.contains(enc))
                })
                .map(|r| r.path.clone())
                .collect()
        };
        let unread_paths = |rid: &str, enc: &str| -> Vec<String> {
            requests
                .iter()
                .filter(|r| {
                    r.path.contains("m.marked_unread")
                        && (r.path.contains(rid) || r.path.contains(enc))
                })
                .map(|r| r.path.clone())
                .collect()
        };

        // Sync-left, invited, and locally-left rooms must send zero receipts or unread marks.
        assert!(
            receipt_paths(left_sync, "%21left%3Alocalhost").is_empty(),
            "left room sent receipts: {:?}",
            receipt_paths(left_sync, "%21left%3Alocalhost")
        );
        assert!(
            unread_paths(left_sync, "%21left%3Alocalhost").is_empty(),
            "left room sent m.marked_unread: {:?}",
            unread_paths(left_sync, "%21left%3Alocalhost")
        );
        assert!(
            receipt_paths(invited, "%21invited%3Alocalhost").is_empty(),
            "invited room sent receipts: {:?}",
            receipt_paths(invited, "%21invited%3Alocalhost")
        );
        assert!(
            receipt_paths(left_local, "%21gone%3Alocalhost").is_empty(),
            "locally left room sent receipts: {:?}",
            receipt_paths(left_local, "%21gone%3Alocalhost")
        );

        // Room left while `m.read` was in flight sent `m.read` only, never `m.fully_read`.
        let mid_receipts = receipt_paths(mid_flight, "%21mid%3Alocalhost");
        assert!(
            mid_receipts.iter().any(|p| p.contains("/receipt/m.read/")),
            "expected initial m.read on mid-flight room: {mid_receipts:?}"
        );
        assert!(
            !mid_receipts
                .iter()
                .any(|p| p.contains("/receipt/m.fully_read/")),
            "must not send m.fully_read once room is left: {mid_receipts:?}"
        );

        // Control: joined room sends both `m.read` and `m.fully_read`.
        let joined_receipts = receipt_paths(still_joined, "%21joined%3Alocalhost");
        assert!(
            joined_receipts
                .iter()
                .any(|p| p.contains("/receipt/m.read/"))
                && joined_receipts
                    .iter()
                    .any(|p| p.contains("/receipt/m.fully_read/")),
            "joined room must send both m.read and m.fully_read: {joined_receipts:?}"
        );

        timelines.stop().await;
        drop(server);
    }

    /// A page asked for under a generation that is not shown any more (the UI asked
    /// before it heard of the switch) loads nothing and is answered at once. Paged, it
    /// would hold the paginator, and the shown view's own request, coming next, would
    /// never be answered: the UI would wait for older messages for good.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_page_asked_for_a_view_no_longer_shown_is_answered_at_once() {
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};

        let (a, b) = ("!pagea:localhost", "!pageb:localhost");
        let mut joined_a = fake::joined(false, vec![]);
        joined_a["timeline"]["events"] =
            serde_json::json!([said(a, "$a:localhost", fake::ME, "in a", None)]);
        let mut joined_b = fake::joined(false, vec![]);
        joined_b["timeline"]["events"] =
            serde_json::json!([said(b, "$b:localhost", fake::ME, "in b", None)]);
        let (server, _client, mut timelines, mut events, _watches) =
            opened_with(serde_json::json!({ a: joined_a, b: joined_b })).await;
        for (room, generation, body) in [(a, 1, "in a"), (b, 2, "in b")] {
            timelines
                .handle(MatrixCmd::OpenRoom {
                    room_id: room.to_owned(),
                    generation,
                })
                .await;
            wait_for_timeline(&mut events, room, generation, body).await;
        }
        // Room A's page, asked for while it was shown, arrives after the switch to B.
        timelines
            .handle(MatrixCmd::Paginate {
                room_id: a.to_owned(),
                generation: 1,
            })
            .await;
        assert!(timelines.paginator.is_none(), "nothing is paged for it");
        let answered = std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, MatrixEvent::Paginated { generation: 1, .. }));
        assert!(answered, "answered at once, with nothing loaded");

        // A page for the view shown before, still on its way when the switch came, is
        // given up for one of the view shown now: that one is answered.
        let earlier = super::Paging::spawn(
            timelines.events.clone(),
            std::future::pending::<MatrixEvent>(),
        );
        let earlier_ended = earlier.task.abort_handle();
        timelines.paginator = Some((1, earlier));
        timelines
            .handle(MatrixCmd::Paginate {
                room_id: b.to_owned(),
                generation: 2,
            })
            .await;
        assert!(matches!(timelines.paginator, Some((2, _))));
        tokio::time::timeout(Duration::from_secs(10), async {
            while !earlier_ended.is_finished() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            loop {
                match events.recv().await {
                    Some(MatrixEvent::Paginated { generation: 2, .. }) => return,
                    Some(_) => {}
                    None => panic!("the worker stopped"),
                }
            }
        })
        .await
        .expect("the earlier page was given up, and this one answered");
        drop(server);
    }

    /// Once a room is no longer joined (left via sync — including a `limited` leave update
    /// carrying a new `prev_batch`, as Tuwunel sends — or marked left locally in
    /// `LeftRooms`), forwarding stops without emitting a `TimelineReset`, `Paginate` and
    /// `paging::backwards` send no `/messages` requests, and a room left mid-flight during
    /// an empty-timeline first page does not retry `/messages`. A joined control room still
    /// paginates normally.
    #[tokio::test(flavor = "multi_thread")]
    async fn paginating_or_syncing_a_left_room_sends_no_messages_request() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};
        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::ruma::room_id;

        let (left_sync, left_local, mid_flight, still_joined) = (
            "!pleft:localhost",
            "!pgone:localhost",
            "!pmid:localhost",
            "!pjoin:localhost",
        );
        let mk_joined = |rid: &str, ev: &str, prev_batch: &str| {
            let mut r = fake::joined(false, vec![]);
            r["timeline"]["limited"] = serde_json::json!(true);
            r["timeline"]["prev_batch"] = serde_json::json!(prev_batch);
            r["timeline"]["events"] =
                serde_json::json!([said(rid, ev, "@bob:localhost", "hi", None)]);
            r
        };
        let mut mid_room = fake::joined(false, vec![]);
        mid_room["timeline"]["limited"] = serde_json::json!(true);
        mid_room["timeline"]["prev_batch"] = serde_json::json!("pb_mid");
        mid_room["timeline"]["events"] = serde_json::json!([]);

        let initial_rooms = serde_json::json!({
            "join": {
                left_sync: mk_joined(left_sync, "$ev_pleft:localhost", "pb_left"),
                left_local: mk_joined(left_local, "$ev_pgone:localhost", "pb_gone"),
                mid_flight: mid_room,
                still_joined: mk_joined(still_joined, "$ev_pjoin:localhost", "pb_join"),
            }
        });
        let leave_now = Arc::new(AtomicBool::new(false));
        let leave_flag = leave_now.clone();
        let left = LeftRooms::default();
        let left_mid = left.clone();
        let server = fake::Server::answering(
            initial_rooms,
            Box::new(move |req| {
                if req.path.starts_with("/_matrix/client/v3/sync")
                    && leave_flag.load(Ordering::SeqCst)
                {
                    return Some(fake::Reply::Json(
                        serde_json::json!({
                            "next_batch": "s2",
                            "rooms": {
                                "leave": {
                                    left_sync: {
                                        "state": { "events": [] },
                                        "timeline": {
                                            "limited": true,
                                            "prev_batch": "pb_after_leave",
                                            "events": [
                                                {
                                                    "type": "m.room.member",
                                                    "state_key": fake::ME,
                                                    "sender": fake::ME,
                                                    "event_id": "$ev_leave:localhost",
                                                    "origin_server_ts": 2000,
                                                    "content": { "membership": "leave" }
                                                }
                                            ]
                                        }
                                    }
                                }
                            }
                        })
                        .to_string(),
                    ));
                }
                if req.path.ends_with("/messages") {
                    if req.path.contains(mid_flight) || req.path.contains("%21pmid%3Alocalhost") {
                        // Room becomes locally left while the first empty-timeline page fails:
                        // `page_back` must not send the `was_empty` retry.
                        left_mid.mark(room_id!("!pmid:localhost"));
                        return Some(fake::Reply::Status(
                            403,
                            serde_json::json!({
                                "errcode": "M_FORBIDDEN",
                                "error": "You don't have permission to view this room."
                            })
                            .to_string(),
                        ));
                    }
                    return Some(fake::Reply::Json(
                        serde_json::json!({ "chunk": [] }).to_string(),
                    ));
                }
                None
            }),
        )
        .await;

        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) = live_timelines_of(client.clone(), &left);

        // 1. Open `!pleft:localhost` (forwarder active + timeline cached), then leave via a
        //    `limited` sync update carrying a fresh `prev_batch`.
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: left_sync.to_owned(),
                generation: 1,
            })
            .await;
        wait_for_timeline(&mut events, left_sync, 1, "hi").await;
        let left_timeline = timelines
            .timeline(left_sync)
            .await
            .expect("cached timeline");
        let left_forwarder = timelines
            .forwarder
            .as_ref()
            .expect("forwarder running")
            .abort_handle();
        while events.try_recv().is_ok() {}

        leave_now.store(true, Ordering::SeqCst);
        client
            .sync_once(SyncSettings::default().token("s1"))
            .await
            .expect("leave sync");
        assert_eq!(
            client
                .get_room(room_id!("!pleft:localhost"))
                .expect("left room known")
                .state(),
            matrix_sdk::RoomState::Left
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            while !left_forwarder.is_finished() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("forwarder stopped on leave");

        // The forwarder must not have emitted `TimelineReset` for the left room.
        while let Ok(ev) = events.try_recv() {
            assert!(
                !matches!(ev, MatrixEvent::TimelineReset { ref room_id, .. } if room_id == left_sync),
                "left room must not emit TimelineReset: {ev:?}"
            );
        }

        // `MatrixCmd::Paginate` and `paging::backwards` both return `reached_start = true`
        // without hitting `/messages`.
        timelines
            .handle(MatrixCmd::Paginate {
                room_id: left_sync.to_owned(),
                generation: 1,
            })
            .await;
        assert!(timelines.paginator.is_none());
        let left_answered = std::iter::from_fn(|| events.try_recv().ok()).any(|ev| {
            matches!(
                ev,
                MatrixEvent::Paginated {
                    generation: 1,
                    reached_start: true
                }
            )
        });
        assert!(left_answered, "left room Paginate must answer immediately");
        assert!(
            super::paging::backwards(&left_timeline, super::PAGE)
                .await
                .unwrap(),
            "paging::backwards must report reached_start on a left room"
        );

        // 2. Locally-left (`LeftRooms`) open room while SDK state is still Joined.
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: left_local.to_owned(),
                generation: 2,
            })
            .await;
        wait_for_timeline(&mut events, left_local, 2, "hi").await;
        while events.try_recv().is_ok() {}
        left.mark(room_id!("!pgone:localhost"));
        timelines
            .handle(MatrixCmd::Paginate {
                room_id: left_local.to_owned(),
                generation: 2,
            })
            .await;
        assert!(timelines.paginator.is_none());
        let gone_answered = std::iter::from_fn(|| events.try_recv().ok()).any(|ev| {
            matches!(
                ev,
                MatrixEvent::Paginated {
                    generation: 2,
                    reached_start: true
                }
            )
        });
        assert!(gone_answered, "locally left room Paginate must answer");

        // 3. Mid-flight leave during an empty-timeline first page: exactly one `/messages`
        //    attempt, no `was_empty` retry.
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: mid_flight.to_owned(),
                generation: 3,
            })
            .await;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if matches!(
                    events.recv().await,
                    Some(MatrixEvent::Timeline {
                        ref room_id,
                        generation: 3,
                        ..
                    }) if room_id == mid_flight
                ) {
                    return;
                }
            }
        })
        .await
        .expect("mid room opened");
        timelines
            .handle(MatrixCmd::Paginate {
                room_id: mid_flight.to_owned(),
                generation: 3,
            })
            .await;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if matches!(
                    events.recv().await,
                    Some(MatrixEvent::Paginated { generation: 3, .. })
                ) {
                    return;
                }
            }
        })
        .await
        .expect("mid room paginated");

        // 4. Control: still-joined room sends `/messages`.
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: still_joined.to_owned(),
                generation: 4,
            })
            .await;
        wait_for_timeline(&mut events, still_joined, 4, "hi").await;
        timelines
            .handle(MatrixCmd::Paginate {
                room_id: still_joined.to_owned(),
                generation: 4,
            })
            .await;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                // The fake server answers `/messages` with `{"chunk":[]}` (missing Ruma's
                // required `start`), so `spawn_paginate` reports `PaginateFailed` without
                // falsely claiming `reached_start`.
                if matches!(
                    events.recv().await,
                    Some(MatrixEvent::PaginateFailed {
                        generation: 4,
                        newer: false
                    })
                ) {
                    return;
                }
            }
        })
        .await
        .expect("joined control room paginated");

        let requests = server.requests();
        let message_reqs = |rid: &str, enc: &str| -> Vec<String> {
            requests
                .iter()
                .filter(|r| {
                    r.path.ends_with("/messages") && (r.path.contains(rid) || r.path.contains(enc))
                })
                .map(|r| format!("{}?{}", r.path, r.query))
                .collect()
        };
        assert!(
            message_reqs(left_sync, "%21pleft%3Alocalhost").is_empty(),
            "sync-left room must send no /messages: {:?}",
            message_reqs(left_sync, "%21pleft%3Alocalhost")
        );
        assert!(
            message_reqs(left_local, "%21pgone%3Alocalhost").is_empty(),
            "locally-left room must send no /messages: {:?}",
            message_reqs(left_local, "%21pgone%3Alocalhost")
        );
        assert_eq!(
            message_reqs(mid_flight, "%21pmid%3Alocalhost").len(),
            1,
            "mid-flight left room must not retry /messages: {:?}",
            message_reqs(mid_flight, "%21pmid%3Alocalhost")
        );
        assert!(
            !message_reqs(still_joined, "%21pjoin%3Alocalhost").is_empty(),
            "joined control room must paginate via /messages"
        );

        timelines.stop().await;
        drop(server);
    }

    /// A jump cancelled after it took over goes back to the view before it, unless that
    /// cannot be opened again (here: its room is gone). Then the UI is told of a reset
    /// all the same: a page it asked for may have been the one stopped for the jump, and
    /// it would wait for that page's answer for good.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_view_that_cannot_come_back_after_a_jump_is_told_of_a_reset() {
        use crate::matrix::{MatrixCmd, MatrixEvent};

        let (server, _client, mut timelines, mut events, _watches) =
            opened_with(serde_json::json!({})).await;
        let gone = "!gone:localhost";
        let earlier = super::Paging::spawn(
            timelines.events.clone(),
            std::future::pending::<MatrixEvent>(),
        );
        let earlier_ended = earlier.task.abort_handle();
        timelines.paginator = Some((1, earlier));
        timelines.before_jump = Some(super::BeforeJump {
            jump_generation: 2,
            previous: Some(super::ActiveStream {
                room_id: gone.to_owned(),
                thread: None,
                generation: 1,
                kind: super::StreamKind::Live,
            }),
            at: crate::time::Instant::now(),
        });
        timelines
            .handle(MatrixCmd::CancelOpenEvent { generation: 2 })
            .await;
        assert!(timelines.paginator.is_none());
        let told = std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
            matches!(
                event,
                MatrixEvent::TimelineReset { room_id, generation: 1 } if room_id == gone
            )
        });
        assert!(told, "the view before the jump is told of a reset");
        tokio::time::timeout(Duration::from_secs(10), async {
            while !earlier_ended.is_finished() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the page of the view before the jump was stopped");
        drop(server);
    }

    /// A request for newer messages for a view that is not the one shown is answered at
    /// once, as done, even while a page of newer messages is loading: it is not taken
    /// for one that page answers.
    #[tokio::test(flavor = "multi_thread")]
    async fn newer_messages_asked_for_a_view_no_longer_shown_are_answered_at_once() {
        use crate::matrix::{MatrixCmd, MatrixEvent};

        let (server, _client, mut timelines, mut events, _watches) =
            opened_with(serde_json::json!({})).await;
        timelines.forward_paginator = Some(super::Paging::spawn(
            timelines.events.clone(),
            std::future::pending::<MatrixEvent>(),
        ));
        timelines
            .handle(MatrixCmd::PaginateForwards {
                room_id: "!gone:localhost".to_owned(),
                generation: 1,
            })
            .await;
        let answered = std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
            matches!(
                event,
                MatrixEvent::PaginatedForwards {
                    generation: 1,
                    reached_end: true
                }
            )
        });
        assert!(answered, "answered at once, with nothing loaded");
        drop(server);
    }

    /// The server leaves out what is hidden where a timeline pages back, so that has nothing.
    /// Marked as read with others, the room is remembered as read up to there all the same.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_room_without_a_visible_message_is_remembered_as_read_here() {
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, left::LeftRooms};

        let room = "!quiet:localhost";
        let hidden = serde_json::json!({
            "type": "x.hidden",
            "event_id": "$hidden",
            "room_id": room,
            "sender": "@bob:localhost",
            "origin_server_ts": 1_000,
            "content": {},
        });
        let page = |chunk| serde_json::json!({ "start": "s", "chunk": chunk }).to_string();
        let pages = [
            page(serde_json::json!([])),
            page(serde_json::json!([hidden])),
        ];
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let server = fake::Server::answering(
            serde_json::json!({ "join": { room: fake::joined(false, vec![]) } }),
            Box::new(move |request| {
                request.path.ends_with("/messages").then(|| {
                    let n = asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    fake::Reply::Json(pages[n.min(1)].clone())
                })
            }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, _events, _watches) =
            live_timelines_of(client.clone(), &LeftRooms::default());
        timelines
            .handle(MatrixCmd::MarkRoomsRead {
                room_ids: vec![room.to_owned()],
                public: false,
            })
            .await;
        let sent = async {
            while !server
                .requests()
                .iter()
                .any(|r| r.path.contains("/receipt/"))
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), sent)
            .await
            .expect("no receipt");
        let raw = matrix_sdk::ruma::serde::Raw::new(&hidden).unwrap();
        let events = [
            matrix_sdk::deserialized_responses::TimelineEvent::from_plaintext(raw.cast_unchecked()),
        ];
        let hidden = matrix_sdk::ruma::event_id!("$hidden");
        let room = matrix_sdk::ruma::room_id!("!quiet:localhost");
        assert!(timelines.read_here.covers(&events, room, None, hidden));
    }

    /// The newest reply of a thread that an ignored user wrote is not previewed under
    /// the thread's first message, and does not make the thread unread (the number of
    /// replies still counts it: the summary is the server's).
    #[tokio::test(flavor = "multi_thread")]
    async fn an_ignored_users_reply_neither_shows_nor_marks_a_thread_unread() {
        use crate::matrix::MatrixCmd;
        use crate::matrix::spaces::fake;

        let room = "!threads:localhost";
        let (bob, mallory) = ("@bob:localhost", "@mallory:localhost");
        let mut joined = fake::joined(false, vec![]);
        joined["timeline"]["events"] = serde_json::json!([
            said(room, "$root1:localhost", bob, "first thread", None),
            said(room, "$root2:localhost", bob, "second thread", None),
            said(
                room,
                "$r1:localhost",
                bob,
                "bob answers",
                Some("$root1:localhost")
            ),
            said(
                room,
                "$r2:localhost",
                mallory,
                "mallory answers",
                Some("$root2:localhost")
            ),
        ]);
        let (server, _client, mut timelines, mut events, (ignored_tx, _own)) =
            opened_with(serde_json::json!({ room: joined })).await;
        ignored_tx.send_replace(std::sync::Arc::new(
            [matrix_sdk::ruma::OwnedUserId::try_from(mallory).unwrap()].into(),
        ));
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: room.to_owned(),
                generation: 1,
            })
            .await;
        // Once the other thread's newest reply is known, this one's is too.
        let messages = timeline_where(&mut events, room, 1, |messages| {
            let thread = |id| message_of(messages, id).and_then(|m| m.thread.as_ref());
            thread("$root1:localhost").is_some_and(|t| t.latest.is_some())
                && thread("$root2:localhost").is_some()
        })
        .await;
        let first = message_of(&messages, "$root1:localhost").unwrap();
        let first = first.thread.as_ref().unwrap();
        assert!(first.unread, "nothing of the first thread was read");
        let second = message_of(&messages, "$root2:localhost").unwrap();
        let second = second.thread.as_ref().unwrap();
        assert_eq!(second.replies, 1);
        assert_eq!(second.latest, None, "no preview of what mallory wrote");
        assert!(!second.unread, "mallory's reply does not make it unread");
        drop(server);
    }

    /// A stand-in server's room `room_id` with a thread at each of `roots`, each with
    /// one reply by bob (`$reply<n>`), and `receipts` (an `m.receipt` content) if any;
    /// and the room's timeline once each thread's newest reply is known.
    async fn with_threads(
        room_id: &str,
        roots: &[&str],
        receipts: Option<serde_json::Value>,
    ) -> (
        crate::matrix::spaces::fake::Server,
        matrix_sdk::Room,
        matrix_sdk_ui::eyeball_im::Vector<std::sync::Arc<matrix_sdk_ui::timeline::TimelineItem>>,
    ) {
        use crate::matrix::spaces::fake;
        use matrix_sdk_ui::timeline::TimelineDetails;

        let bob = "@bob:localhost";
        let mut events = Vec::new();
        for (n, root) in roots.iter().enumerate() {
            events.push(said(room_id, root, bob, "a thread", None));
            let reply = format!("$reply{n}:localhost");
            events.push(said(room_id, &reply, bob, "an answer", Some(root)));
        }
        let mut joined = fake::joined(false, vec![]);
        joined["timeline"]["events"] = serde_json::Value::Array(events);
        if let Some(content) = receipts {
            joined["ephemeral"] =
                serde_json::json!({ "events": [{ "type": "m.receipt", "content": content }] });
        }
        let (server, client, _timelines, _events, _watches) =
            opened_with(serde_json::json!({ room_id: joined })).await;
        let room = client
            .get_room(<&matrix_sdk::ruma::RoomId>::try_from(room_id).unwrap())
            .unwrap();
        let timeline = super::room_timeline(&room).await.unwrap();
        // Each thread's newest reply known.
        let items = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let items = timeline.items().await;
                let known = items
                    .iter()
                    .filter_map(|item| item.as_event()?.content().thread_summary())
                    .filter(|summary| matches!(summary.latest_event, TimelineDetails::Ready(_)))
                    .count();
                if known == roots.len() {
                    return items;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the threads' newest replies are known");
        (server, room, items)
    }

    /// The receipts of the user's loaded from the store in the room `room_id` so far.
    fn receipt_loads(room_id: &str) -> usize {
        super::threads::RECEIPT_LOADS
            .lock()
            .unwrap()
            .get(room_id)
            .copied()
            .unwrap_or(0)
    }

    /// Which threads have unread replies is looked at on every change of the room's
    /// timeline. The user's receipts for the whole room (as clients without threads send
    /// them) are the same for every thread: loaded once per look, besides each thread's.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_room_wide_receipts_are_loaded_once_for_all_threads() {
        let room_id = "!counted:localhost";
        let roots = ["$t1:localhost", "$t2:localhost", "$t3:localhost"];
        let (server, room, items) = with_threads(room_id, &roots, None).await;
        let before = receipt_loads(room_id);
        let unread = super::threads::unread(
            &room,
            &items,
            &Default::default(),
            &Default::default(),
            &mut Default::default(),
        )
        .await;
        assert_eq!(unread.len(), roots.len(), "no thread was read");
        // Read and private receipts: of each thread, and once of the whole room.
        assert_eq!(receipt_loads(room_id) - before, 2 * roots.len() + 2);
        drop(server);
    }

    /// A thread found read stays read until a newer reply comes: the next look at the
    /// timeline (as on its next change) loads no receipt for it. One not read is looked
    /// at again, since it may be read elsewhere meanwhile.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_thread_found_read_is_not_looked_up_again() {
        use crate::matrix::spaces::fake::ME;

        let room_id = "!remembered:localhost";
        let roots = ["$t1:localhost", "$t2:localhost", "$t3:localhost"];
        // The first two threads read up to their reply, in each thread; not the third.
        let receipts = serde_json::json!({
            "$reply0:localhost": { "m.read": { ME: { "ts": 2_000, "thread_id": roots[0] } } },
            "$reply1:localhost": { "m.read": { ME: { "ts": 2_000, "thread_id": roots[1] } } },
        });
        let (server, room, items) = with_threads(room_id, &roots, Some(receipts)).await;
        let mut known = super::threads::ReadThreads::default();
        let look = async |known: &mut super::threads::ReadThreads| {
            let before = receipt_loads(room_id);
            let unread = super::threads::unread(
                &room,
                &items,
                &Default::default(),
                &Default::default(),
                known,
            )
            .await;
            assert_eq!(
                unread,
                std::collections::HashSet::from([roots[2].to_owned()])
            );
            receipt_loads(room_id) - before
        };
        // The read ones: their thread's read receipt each. The third: both of its
        // thread's and both of the whole room's.
        assert_eq!(look(&mut known).await, 2 + 2 + 2);
        // Again: only the third.
        assert_eq!(look(&mut known).await, 2 + 2);
        // Without what the last look found, all of it again.
        assert_eq!(
            look(&mut super::threads::ReadThreads::default()).await,
            2 + 2 + 2
        );
        drop(server);
    }

    /// Who has read a message: not someone ignored.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_ignored_users_read_receipt_is_not_shown() {
        use crate::matrix::MatrixCmd;
        use crate::matrix::spaces::fake;

        let room = "!receipts:localhost";
        let (bob, carol, mallory) = ("@bob:localhost", "@carol:localhost", "@mallory:localhost");
        let mut joined = fake::joined(false, vec![]);
        joined["timeline"]["events"] =
            serde_json::json!([said(room, "$read:localhost", bob, "read by some", None)]);
        joined["ephemeral"] = serde_json::json!({ "events": [{
            "type": "m.receipt",
            "content": { "$read:localhost": { "m.read": {
                carol: { "ts": 2_000 },
                mallory: { "ts": 2_000 },
            } } },
        }] });
        let (server, _client, mut timelines, mut events, (ignored_tx, _own)) =
            opened_with(serde_json::json!({ room: joined })).await;
        ignored_tx.send_replace(std::sync::Arc::new(
            [matrix_sdk::ruma::OwnedUserId::try_from(mallory).unwrap()].into(),
        ));
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: room.to_owned(),
                generation: 1,
            })
            .await;
        let messages = timeline_where(&mut events, room, 1, |messages| {
            message_of(messages, "$read:localhost").is_some_and(|m| m.read_by.total > 0)
        })
        .await;
        let read_by = &message_of(&messages, "$read:localhost").unwrap().read_by;
        let names: Vec<&str> = read_by.readers.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["carol"]);
        assert_eq!(read_by.total, 1);
        drop(server);
    }

    /// A deleted message says who deleted it and why: what the stored copy of the event
    /// says in `unsigned.redacted_because`. The reason is made safe for one line and
    /// bounded, a blank one is none; a moderator is named from the member list, though no
    /// receipt changed; a deletion of ours on its way is ours. The body stays "Message
    /// deleted".
    #[tokio::test(flavor = "multi_thread")]
    async fn a_deleted_message_says_who_deleted_it_and_why() {
        use crate::matrix::MatrixCmd;
        use crate::matrix::spaces::fake;
        use crate::model::{DeletedBy, Deletion, ItemRef, MsgKind};
        use serde_json::json;

        let room = "!deleted:localhost";
        let (bob, carol) = ("@bob:localhost", "@carol:localhost");
        let deleted = |id: &str, sender: &str, by: Option<&str>, reason: Option<&str>| {
            let mut because = json!({
                "type": "m.room.redaction", "room_id": room, "event_id": format!("{id}-r"),
                "origin_server_ts": 2_000, "redacts": id, "content": {},
            });
            if let Some(by) = by {
                because["sender"] = by.into();
            }
            if let Some(reason) = reason {
                because["content"]["reason"] = reason.into();
            }
            json!({
                "type": "m.room.message", "room_id": room, "event_id": id, "sender": sender,
                "origin_server_ts": 1_000, "content": {},
                "unsigned": { "redacted_because": because },
            })
        };
        let long = "x".repeat(2_000);
        let mut carol_joined = fake::state(
            "m.room.member",
            carol,
            json!({ "membership": "join", "displayname": "Carol M." }),
        );
        carol_joined["sender"] = carol.into();
        // A member without a display name goes by the first part of the ID.
        let dave = "@dave:localhost";
        let mut dave_joined = fake::state("m.room.member", dave, json!({ "membership": "join" }));
        dave_joined["sender"] = dave.into();
        let mut joined = fake::joined(false, vec![carol_joined, dave_joined]);
        joined["timeline"]["events"] = json!([
            deleted(
                "$escape:localhost",
                bob,
                Some(bob),
                Some("\u{1b}[31mred\nline")
            ),
            deleted("$long:localhost", bob, Some(bob), Some(&long)),
            deleted("$blank:localhost", bob, Some(bob), Some(" \u{200b}\n\t ")),
            deleted("$carol:localhost", bob, Some(carol), Some("spam  link")),
            deleted("$dave:localhost", bob, Some(dave), None),
            deleted("$us:localhost", bob, Some(fake::ME), None),
            deleted("$own:localhost", fake::ME, Some(fake::ME), Some("typo")),
            deleted("$unknown:localhost", bob, None, Some("no sender")),
            said(room, "$pending:localhost", bob, "to be deleted", None),
        ]);
        // Our deletion goes out and is never answered: it stays on its way.
        let server = fake::Server::answering(
            json!({ "join": { room: joined } }),
            Box::new(|request| {
                request
                    .path
                    .contains("/redact/")
                    .then_some(fake::Reply::Never)
            }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) =
            live_timelines_of(client.clone(), &crate::matrix::left::LeftRooms::default());
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: room.to_owned(),
                generation: 1,
            })
            .await;
        let deletion = |messages: &[crate::model::Message], id: &str| {
            let message = message_of(messages, id).unwrap_or_else(|| panic!("no {id}"));
            assert_eq!(message.kind, MsgKind::Redacted, "{id}");
            assert_eq!(message.body, "Message deleted", "{id}");
            message
                .deleted
                .clone()
                .unwrap_or_else(|| panic!("{id} not deleted"))
        };
        let named = |messages: &[crate::model::Message], id: &str, wanted: &str| {
            message_of(messages, id).is_some_and(|message| {
                matches!(&message.deleted, Some(Deletion { by: DeletedBy::Other { name, .. }, .. })
                    if name == wanted)
            })
        };
        let messages = timeline_where(&mut events, room, 1, |messages| {
            named(messages, "$carol:localhost", "Carol M.")
                && named(messages, "$dave:localhost", "dave")
        })
        .await;

        // No escape character, no line break: the rest of the sequence is plain text.
        let escape = deletion(&messages, "$escape:localhost");
        let reason = escape.reason.as_deref().unwrap();
        assert!(
            !reason.contains('\u{1b}') && !reason.contains('\n'),
            "{reason:?}"
        );
        assert_eq!(reason, "[31mred line");
        assert_eq!(escape.by, DeletedBy::Sender);
        let long = deletion(&messages, "$long:localhost").reason.unwrap();
        assert_eq!(crate::text::width(&long), Deletion::REASON_MAX);
        assert!(long.starts_with("xxx") && long.ends_with('…'));
        assert_eq!(deletion(&messages, "$blank:localhost").reason, None);
        assert_eq!(
            deletion(&messages, "$carol:localhost"),
            Deletion {
                reason: Some("spam link".into()),
                by: DeletedBy::Other {
                    user_id: carol.into(),
                    name: "Carol M.".into()
                },
            }
        );
        let us = deletion(&messages, "$us:localhost");
        assert_eq!((us.reason, us.by), (None, DeletedBy::Us));
        // Our own message, deleted by us: by its sender.
        assert_eq!(deletion(&messages, "$own:localhost").by, DeletedBy::Sender);
        // Where the server does not say who: as by the sender.
        let unknown = deletion(&messages, "$unknown:localhost");
        assert_eq!(unknown.reason.as_deref(), Some("no sender"));
        assert_eq!(unknown.by, DeletedBy::Sender);

        // Our deletion of bob's message, on its way.
        timelines
            .handle(MatrixCmd::Redact {
                room_id: room.to_owned(),
                item: ItemRef::Event("$pending:localhost".into()),
                reason: Some("off topic".into()),
            })
            .await;
        let messages = timeline_where(&mut events, room, 1, |messages| {
            message_of(messages, "$pending:localhost")
                .is_some_and(|message| message.kind == MsgKind::Redacted)
        })
        .await;
        assert_eq!(
            deletion(&messages, "$pending:localhost"),
            Deletion {
                reason: Some("off topic".into()),
                by: DeletedBy::Us,
            }
        );
        drop(server);
    }

    /// What a command left running (a send, a reaction, a lookup) holds the session's
    /// client: it is given up when the session ends, so that nothing of the session
    /// outlives it (a logout clears its stores right after).
    #[tokio::test]
    async fn work_left_running_ends_with_the_session() {
        use crate::matrix::left::{LeftRooms, testing::Server};

        let client = Server::default().client().await;
        let (mut timelines, _events) = timelines_of(client, &LeftRooms::default());
        let (held, released) = tokio::sync::oneshot::channel::<()>();
        timelines.spawn("never done", async move {
            let _held = held;
            std::future::pending::<()>().await;
            Ok(())
        });
        timelines.stop().await;
        let outcome = tokio::time::timeout(Duration::from_secs(10), released)
            .await
            .expect("the work was given up");
        assert!(outcome.is_err(), "it ended without finishing");
    }

    /// At a shutdown, a change on its way is given a moment, and a lookup none: after
    /// them the sync is stopped and the session saved, all within the three seconds the
    /// app waits for the worker.
    #[tokio::test]
    async fn a_shutdown_waits_briefly_for_changes_and_not_for_lookups() {
        use crate::matrix::left::{LeftRooms, testing::Server};

        let client = Server::default().client().await;
        let (mut timelines, _events) = timelines_of(client, &LeftRooms::default());
        timelines.spawn_lookup(std::future::pending());
        let started = tokio::time::Instant::now();
        timelines
            .finish_uploads(crate::matrix::upload::SHUTDOWN_WAIT)
            .await;
        let waited = started.elapsed();
        assert!(
            waited < Duration::from_millis(500),
            "waited for a lookup: {waited:?}"
        );
        timelines.spawn("never done", std::future::pending());
        let started = tokio::time::Instant::now();
        timelines
            .finish_uploads(crate::matrix::upload::SHUTDOWN_WAIT)
            .await;
        let waited = started.elapsed();
        assert!(
            waited >= super::ACTIONS_WAIT,
            "gave a change no time: {waited:?}"
        );
        assert!(
            waited < Duration::from_secs(2),
            "waited too long: {waited:?}"
        );
        timelines.stop().await;
    }

    #[test]
    fn an_unread_mark_is_only_skipped_when_nothing_speaks_against_it() {
        let needs = super::UnreadFlags::needs_request;
        // Known to be that way: nothing to do.
        assert!(!needs(false, None, false));
        assert!(!needs(true, Some(true), true));
        // Marked here a moment ago, the sync still says otherwise, and now the room
        // is opened: the mark must be taken back.
        assert!(needs(false, Some(true), false));
        // We took the mark back, the sync confirmed it, then another client marked
        // the room: reading it here must take that mark back too.
        assert!(needs(true, Some(false), false));
        // And the other way round.
        assert!(needs(false, Some(true), true));
        assert!(needs(false, None, true));
    }

    use matrix_sdk::config::SyncSettings;

    use crate::complete::MentionMark;
    use crate::format::parse_with_mentions;
    use crate::matrix::{MatrixCmd, MatrixEvent, spawn};
    use crate::paths::Paths;

    /// Mentions waiting in rooms the app has never seen count, also on a server that
    /// sends no membership of our own with a room (Continuwuity 26.11 ignores sliding
    /// sync's `$ME`). There the SDK finds no notification rules for what comes with the
    /// room in the first answer, and the membership `OwnMembers` fetches comes too late
    /// for it: the mention stayed uncounted (in the browser the second of two new rooms
    /// showed no badge). Here the rooms are made, and Bob mentions Alice in each, before
    /// Alice's app logs in, so its first answer brings both with the mention as the
    /// newest message.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn mentions_in_rooms_new_to_the_app_count() {
        use matrix_sdk::ruma::api::client::room::{Visibility, create_room::v3 as create_room};
        use matrix_sdk::ruma::events::Mentions;
        use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let login = |user: &'static str, password: &'static str| {
            let homeserver = homeserver.clone();
            async move {
                let client = matrix_sdk::Client::builder()
                    .homeserver_url(&homeserver)
                    .build()
                    .await
                    .unwrap();
                client
                    .matrix_auth()
                    .login_username(user, password)
                    .initial_device_display_name("matrix-rat new rooms mention test")
                    .send()
                    .await
                    .unwrap();
                client
            }
        };
        // Alice on another device makes the rooms; Bob joins and mentions her.
        let maker = login("alice", "alicepass").await;
        let bob = login("bob", "bobpass").await;
        let alice_id = maker.user_id().unwrap().to_owned();
        let bob_id = bob.user_id().unwrap().to_owned();
        let mut room_ids = Vec::new();
        for name in ["New Rooms Mention One", "New Rooms Mention Two"] {
            let mut request = create_room::Request::new();
            request.name = Some(name.to_owned());
            request.preset = Some(create_room::RoomPreset::PublicChat);
            request.visibility = Visibility::Private;
            request.invite = vec![bob_id.clone()];
            let room_id = maker
                .create_room(request)
                .await
                .unwrap()
                .room_id()
                .to_owned();
            let bob_room = bob.join_room_by_id(&room_id).await.unwrap();
            bob_room
                .send(
                    RoomMessageEventContent::text_plain(format!("{alice_id} ping {name}"))
                        .add_mentions(Mentions::with_user_ids([alice_id.clone()])),
                )
                .await
                .unwrap();
            room_ids.push(room_id);
        }

        let root =
            std::env::temp_dir().join(format!("matrix-rat-new-mentions-{}", std::process::id()));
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
            username: "alice".to_owned(),
            password: "alicepass".to_owned().into(),
        });
        let mut seen: Vec<Option<(u64, u64, bool)>> = Vec::new();
        let both = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms) => {
                        seen = room_ids
                            .iter()
                            .map(|id| {
                                rooms
                                    .iter()
                                    .find(|room| room.id == id.as_str())
                                    .map(|room| (room.mentions, room.notifications, room.unread))
                            })
                            .collect();
                        if seen.iter().all(|room| room.is_some_and(|(n, _, _)| n > 0)) {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        })
        .await;

        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        for room_id in &room_ids {
            for client in [&maker, &bob] {
                if let Some(room) = client.get_room(room_id) {
                    let _ = room.leave().await;
                    let _ = room.forget().await;
                }
            }
        }
        let _ = maker.matrix_auth().logout().await;
        let _ = bob.matrix_auth().logout().await;
        let _ = std::fs::remove_dir_all(root);
        // Each once: one mention, one notification (counted by the SDK on a server that
        // sends our membership along, here on one that does not).
        assert!(
            both.is_ok() && seen.iter().all(|room| *room == Some((1, 1, true))),
            "each mention should count once; (mentions, notifications, unread) per room, \
             None = not listed: {seen:?}"
        );
    }

    /// The first sync after a login brings only the newest messages of a room. A mention
    /// further up was made before the login and is still counted: the app fetches back to
    /// what was read last.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn mentions_from_before_a_fresh_login_are_counted() {
        use matrix_sdk::ruma::api::client::receipt::create_receipt::v3::ReceiptType;
        use matrix_sdk::ruma::api::client::room::create_room::v3 as create_room;
        use matrix_sdk::ruma::events::Mentions;
        use matrix_sdk::ruma::events::receipt::ReceiptThread;
        use matrix_sdk::ruma::events::room::message::RoomMessageEventContent as Text;

        /// More than the first sync brings (20).
        const LATER: u64 = 30;

        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let login = |user: &'static str, password: &'static str| {
            let homeserver = homeserver.clone();
            async move {
                let client = matrix_sdk::Client::builder()
                    .homeserver_url(&homeserver)
                    .build()
                    .await
                    .unwrap();
                client
                    .matrix_auth()
                    .login_username(user, password)
                    .initial_device_display_name("matrix-rat early mentions")
                    .send()
                    .await
                    .unwrap();
                client
            }
        };
        let maker = login("alice", "alicepass").await;
        let bob = login("bob", "bobpass").await;
        let alice_id = maker.user_id().unwrap().to_owned();
        let bob_id = bob.user_id().unwrap().to_owned();
        let mut rooms = Vec::new();
        for (name, mentions) in [
            ("@room", Mentions::with_room_mention()),
            ("her name", Mentions::with_user_ids([alice_id])),
        ] {
            let mut request = create_room::Request::new();
            request.name = Some(format!("early mention: {name}"));
            request.preset = Some(create_room::RoomPreset::PublicChat);
            request.invite = vec![bob_id.clone()];
            // Whoever mentions everyone needs the power for it.
            request.power_level_content_override = Some(
                matrix_sdk::ruma::serde::Raw::new(&serde_json::json!({
                    "users": { bob_id.as_str(): 100 }
                }))
                .unwrap()
                .cast_unchecked(),
            );
            let id = maker
                .create_room(request)
                .await
                .unwrap()
                .room_id()
                .to_owned();
            let room = bob.join_room_by_id(&id).await.unwrap();
            let first = room.send(Text::text_plain("first")).await.unwrap();
            let _ = maker.sync_once(SyncSettings::default()).await.unwrap();
            maker
                .get_room(&id)
                .unwrap()
                .send_single_receipt(
                    ReceiptType::Read,
                    ReceiptThread::Unthreaded,
                    first.response.event_id,
                )
                .await
                .unwrap();
            room.send(Text::text_plain("look here").add_mentions(mentions))
                .await
                .unwrap();
            for n in 0..LATER {
                room.send(Text::text_plain(format!("later {n}")))
                    .await
                    .unwrap();
            }
            rooms.push(id);
        }

        let root = std::env::temp_dir().join(format!("matrix-rat-early-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();
        // As the app starts it: `serve` has no room list to count for.
        let (handle, mut events) = crate::matrix::spawn_app(paths, false);
        handle.send(MatrixCmd::LoginPassword {
            homeserver,
            username: "alice".to_owned(),
            password: "alicepass".to_owned().into(),
        });
        // One mention, and every message after the one that was read.
        let mut counted = vec![None; rooms.len()];
        let all = tokio::time::timeout(Duration::from_secs(60), async {
            while counted.iter().any(|counts| *counts != Some((1, LATER + 1))) {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::Rooms(list) => {
                        for (id, counts) in rooms.iter().zip(&mut counted) {
                            *counts = list
                                .iter()
                                .find(|room| room.id == id.as_str())
                                .map(|room| (room.mentions, room.notifications));
                        }
                    }
                    _ => {}
                }
            }
        })
        .await;

        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        for id in &rooms {
            for client in [&maker, &bob] {
                if let Some(room) = client.get_room(id) {
                    let _ = room.leave().await;
                    let _ = room.forget().await;
                }
            }
        }
        let _ = maker.matrix_auth().logout().await;
        let _ = bob.matrix_auth().logout().await;
        let _ = std::fs::remove_dir_all(root);
        assert!(
            all.is_ok(),
            "(mentions, messages) of the rooms: {counted:?}"
        );
    }

    /// Alice logs in, fetches room members, mentions Bob, and Bob receives the event with
    /// `m.mentions` containing Bob's user id.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn alice_mentioning_bob_delivers_m_mentions() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
            .with_test_writer()
            .try_init();
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());

        let root = std::env::temp_dir().join(format!("matrix-rat-mention-{}", std::process::id()));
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
            username: "alice".to_owned(),
            password: "alicepass".to_owned().into(),
        });

        let bob = matrix_sdk::Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        bob.matrix_auth()
            .login_username("bob", "bobpass")
            .initial_device_display_name("matrix-rat mention test")
            .send()
            .await
            .unwrap();
        bob.sync_once(SyncSettings::default()).await.unwrap();
        let bob_id = bob.user_id().unwrap().to_owned();
        let bob_sync = tokio::spawn({
            let bob = bob.clone();
            async move {
                let _ = bob.sync(SyncSettings::default()).await;
            }
        });

        // Wait until Alice's worker reports a joined room that Bob is already in (preferring
        // unencrypted so history queries avoid undecryptable old events; falls back if needed).
        let bob_room = tokio::time::timeout(Duration::from_secs(60), async {
            let mut fallback = None;
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms) => {
                        for listed in rooms.into_iter().filter(|r| !r.is_pending()) {
                            let Ok(room_id) =
                                <&matrix_sdk::ruma::RoomId>::try_from(listed.id.as_str())
                            else {
                                continue;
                            };
                            let joined = if let Some(room) = bob.get_room(room_id)
                                && room.state() == matrix_sdk::RoomState::Joined
                            {
                                Some(room)
                            } else {
                                bob.join_room_by_id(room_id).await.ok()
                            };
                            if let Some(room) = joined {
                                if !room.encryption_state().is_encrypted() {
                                    return room;
                                }
                                fallback.get_or_insert(room);
                            }
                        }
                    }
                    _ => {}
                }
                if let Some(room) = fallback.take()
                    && events.is_empty()
                {
                    return room;
                }
            }
        })
        .await
        .expect("timed out finding a shared room between alice and bob");
        let room_id = bob_room.room_id().to_string();

        // Alice asks for the members and opens the room, in the order the UI does it
        // when switching rooms: opening must not stop the list from being loaded.
        handle.send(MatrixCmd::FetchMembers {
            room_id: room_id.clone(),
        });
        handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });
        // A list can come without Bob: his join may not have reached Alice's store yet
        // when her members already count as synced (since 1.7 the background own-member
        // fetches of a fresh login run after the first room list, while Bob joins). Then
        // she asks again, as opening the room again would; never on a timer, so a first
        // request that brings no list at all (what this test guards) still fails.
        let mut lists_without_bob = 0_u32;
        let bob_member = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::ActionFailed(err) | MatrixEvent::Error(err) => {
                        panic!("worker error: {err}")
                    }
                    MatrixEvent::RoomMembers {
                        room_id: ev_room,
                        members,
                        ..
                    } if ev_room == room_id => {
                        if let Some(found) =
                            members.into_iter().find(|m| m.user_id == bob_id.as_str())
                        {
                            return found;
                        }
                        lists_without_bob += 1;
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        handle.send(MatrixCmd::FetchMembers {
                            room_id: room_id.clone(),
                        });
                    }
                    _ => {}
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "timed out waiting for Bob in RoomMembers ({lists_without_bob} lists without him)"
            )
        });

        // Send a message using the mention completion mark and verify Bob receives m.mentions.
        let needle = format!("mention-check-{}", std::process::id());
        let text = format!("{needle} {}", bob_member.display_name);
        let expected_uid = bob_member.user_id.clone();
        let outgoing = parse_with_mentions(
            &text,
            &[MentionMark::user(
                bob_member.display_name,
                bob_member.user_id,
            )],
            false,
        );
        handle.send(MatrixCmd::Send {
            send: 0,
            room_id: room_id.clone(),
            message: outgoing,
            reply_to: None,
        });

        // Confirm Alice's worker sees the sent event on the timeline before polling Bob.
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::ActionFailed(err) | MatrixEvent::Error(err) => {
                        panic!("send failed: {err}")
                    }
                    MatrixEvent::Timeline {
                        room_id: ev_room,
                        messages,
                        ..
                    } if ev_room == room_id
                        && messages.iter().any(|m| {
                            m.body.contains(&needle)
                                && matches!(m.item, Some(crate::model::ItemRef::Event(_)))
                        }) =>
                    {
                        break;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for Alice send confirmation");

        let received = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let page = bob_room
                    .messages(matrix_sdk::room::MessagesOptions::backward())
                    .await
                    .unwrap();
                for event in page.chunk {
                    let Ok(matrix_sdk::ruma::events::AnySyncTimelineEvent::MessageLike(
                        matrix_sdk::ruma::events::AnySyncMessageLikeEvent::RoomMessage(
                            matrix_sdk::ruma::events::SyncMessageLikeEvent::Original(ev),
                        ),
                    )) = event.raw().deserialize()
                    else {
                        continue;
                    };
                    if let matrix_sdk::ruma::events::room::message::MessageType::Text(t) =
                        &ev.content.msgtype
                        && t.body.contains(&needle)
                    {
                        let formatted = t.formatted.as_ref().map(|f| f.body.as_str()).unwrap_or("");
                        assert!(formatted.contains(&expected_uid), "formatted: {formatted}");
                        return ev.content.mentions;
                    }
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        })
        .await
        .expect("timed out waiting for Bob to receive mention");
        let mentions = received.expect("message should carry m.mentions");
        assert!(mentions.user_ids.contains(&bob_id));

        bob_sync.abort();
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = bob.matrix_auth().logout().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// "Marked as unread" is shared between the clients of an account: a mark set by
    /// another client of the test user shows in the worker's room list and one set
    /// through the worker shows in the other client, and likewise when taken back.
    /// Marking a room as read takes the mark back too, and moves the read marker
    /// (`m.fully_read`), which is where the "new" line of the next visit comes from.
    /// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn a_room_marked_unread_shows_in_the_users_other_clients() {
        use std::time::Duration;

        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::ruma::RoomId;
        use matrix_sdk::ruma::events::fully_read::FullyReadEventContent;
        use matrix_sdk::{Client, Room};

        use crate::matrix::MatrixEvent;
        use crate::model::ItemRef;
        use crate::paths::Paths;

        let var = |name: &str| std::env::var(name).ok();
        let homeserver =
            var("MATRIX_RAT_TEST_HOMESERVER").unwrap_or_else(|| "http://127.0.0.1:6167".into());
        let username = var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

        // The same user in another client.
        let other = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .expect("client");
        other
            .matrix_auth()
            .login_username(&username, &password)
            .initial_device_display_name("matrix-rat unread test")
            .send()
            .await
            .expect("login of the second client");
        let quick = || SyncSettings::default().timeout(Duration::from_secs(1));
        other.sync_once(quick()).await.expect("sync");

        let root = std::env::temp_dir().join(format!("matrix-rat-unread-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();
        // With the app's options: the read-receipt backfill runs, as for users.
        let (handle, mut events) = crate::matrix::spawn_app(paths, false);
        handle.send(MatrixCmd::LoginPassword {
            homeserver,
            username,
            password: password.into(),
        });

        // Waits for a room list in which the room is marked or not, as wanted.
        // `None` for the room: any joined room that both clients know.
        async fn listed(
            events: &mut crate::matrix::MatrixEventRx,
            other: &Client,
            room_id: Option<&str>,
            marked: bool,
        ) -> String {
            let wait = async {
                loop {
                    match events.recv().await.expect("worker stopped") {
                        MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                        MatrixEvent::ActionFailed(err) => panic!("{err}"),
                        MatrixEvent::Rooms(rooms) => {
                            let found = rooms.iter().find(|summary| match room_id {
                                Some(id) => summary.id == id,
                                None => {
                                    !summary.is_pending()
                                        && RoomId::parse(&summary.id)
                                            .ok()
                                            .and_then(|id| other.get_room(&id))
                                            .is_some_and(|room| {
                                                room.state() == matrix_sdk::RoomState::Joined
                                            })
                                }
                            });
                            if let Some(summary) = found
                                && (room_id.is_none() || summary.marked_unread == marked)
                            {
                                return summary.id.clone();
                            }
                        }
                        _ => {}
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(30), wait)
                .await
                .unwrap_or_else(|_| panic!("the room list never said marked: {marked}"))
        }

        // Syncs the other client until it sees the room marked or not, as wanted.
        async fn seen(other: &Client, room: &Room, marked: bool) {
            let quick = SyncSettings::default().timeout(Duration::from_secs(1));
            for _ in 0..30 {
                other.sync_once(quick.clone()).await.expect("sync");
                if room.is_marked_unread() == marked {
                    return;
                }
            }
            panic!("the other client never saw marked: {marked}");
        }

        let room_id = listed(&mut events, &other, None, false).await;
        let other_room = other.get_room(&RoomId::parse(&room_id).unwrap()).unwrap();
        // Start from a room that is not marked, whatever an earlier run left.
        other_room.set_unread_flag(false).await.expect("unmark");
        seen(&other, &other_room, false).await;
        listed(&mut events, &other, Some(&room_id), false).await;

        // Marked in the other client: the worker's room list says so.
        other_room.set_unread_flag(true).await.expect("mark");
        listed(&mut events, &other, Some(&room_id), true).await;
        // Taken back through the worker: the other client sees it gone.
        handle.send(MatrixCmd::SetUnread {
            room_id: room_id.clone(),
            unread: false,
        });
        seen(&other, &other_room, false).await;
        listed(&mut events, &other, Some(&room_id), false).await;

        // Marked through the worker: the other client sees it, and so does the list.
        handle.send(MatrixCmd::SetUnread {
            room_id: room_id.clone(),
            unread: true,
        });
        seen(&other, &other_room, true).await;
        listed(&mut events, &other, Some(&room_id), true).await;
        // Taken back there. (The other client goes by what its last sync said, so
        // it syncs before it is asked for the next change.)
        other_room.set_unread_flag(false).await.expect("unmark");
        listed(&mut events, &other, Some(&room_id), false).await;
        seen(&other, &other_room, false).await;

        // Marking many rooms as read takes the mark back as well, without the room
        // being open; a room that is not known is passed over.
        other_room.set_unread_flag(true).await.expect("mark");
        listed(&mut events, &other, Some(&room_id), true).await;
        handle.send(MatrixCmd::MarkRoomsRead {
            room_ids: vec!["!nowhere:example.org".into(), room_id.clone()],
            public: false,
        });
        seen(&other, &other_room, false).await;
        listed(&mut events, &other, Some(&room_id), false).await;

        // Marked once more, and then read here: a message is sent first, so that
        // there is a newest message that is known for certain.
        other_room.set_unread_flag(true).await.expect("mark");
        listed(&mut events, &other, Some(&room_id), true).await;
        let text = format!("unread test {}", std::process::id());
        handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });
        handle.send(MatrixCmd::Send {
            send: 0,
            room_id: room_id.clone(),
            message: crate::format::parse(&text),
            reply_to: None,
        });
        let sent = async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Timeline { messages, .. } => {
                        let ours = messages.iter().find(|m| m.body == text);
                        if let Some(ItemRef::Event(id)) = ours.and_then(|m| m.item.as_ref()) {
                            return id.clone();
                        }
                    }
                    MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    _ => {}
                }
            }
        };
        let newest = tokio::time::timeout(Duration::from_secs(30), sent)
            .await
            .expect("our message was not sent");
        handle.send(MatrixCmd::MarkRead {
            room_id: room_id.clone(),
            public: false,
        });
        seen(&other, &other_room, false).await;
        listed(&mut events, &other, Some(&room_id), false).await;
        // The read marker is on the newest message, for all clients of the user.
        // (Our message counts as the room's newest once the server has sent it
        // back; marking again until then is what reading on does in the app.)
        let mut marker = None;
        for _ in 0..30 {
            handle.send(MatrixCmd::MarkRead {
                room_id: room_id.clone(),
                public: false,
            });
            other.sync_once(quick()).await.expect("sync");
            marker = other_room
                .account_data_static::<FullyReadEventContent>()
                .await
                .expect("account data")
                .and_then(|raw| raw.deserialize().ok())
                .map(|event| event.content.event_id.to_string());
            if marker.as_deref() == Some(newest.as_str()) {
                break;
            }
        }
        assert_eq!(marker.as_deref(), Some(newest.as_str()));

        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = other.matrix_auth().logout().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// Where the "new" line comes from: the timeline carries a read marker in front
    /// of what someone else wrote since the room was last marked as read, also when
    /// the room is opened afresh; marking the room as read takes it away.
    /// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn the_read_marker_stands_before_what_was_not_read() {
        use matrix_sdk::Client;
        use matrix_sdk::ruma::RoomId;
        use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

        use crate::model::{Message, MsgKind};

        let var = |name: &str| std::env::var(name).ok();
        let homeserver =
            var("MATRIX_RAT_TEST_HOMESERVER").unwrap_or_else(|| "http://127.0.0.1:6167".into());
        let username = var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let other_name = var("MATRIX_RAT_TEST_USER2").unwrap_or_else(|| "bob".into());
        let other_password = var("MATRIX_RAT_TEST_PASSWORD2").unwrap_or_else(|| "bobpass".into());

        let other = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .expect("client");
        other
            .matrix_auth()
            .login_username(&other_name, &other_password)
            .initial_device_display_name("matrix-rat marker test")
            .send()
            .await
            .expect("login of the second user");
        other
            .sync_once(SyncSettings::default())
            .await
            .expect("sync");

        let root = std::env::temp_dir().join(format!("matrix-rat-marker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();
        // With the app's options: the read-receipt backfill runs, as for users.
        let (handle, mut events) = crate::matrix::spawn_app(paths, false);
        handle.send(MatrixCmd::LoginPassword {
            homeserver,
            username,
            password: password.into(),
        });

        // A room both have joined, without encryption (the other client is a plain
        // one and could not write there). By then the worker has also said that the
        // first sync is through.
        let find_room = async {
            let mut caught_up = false;
            let mut found = None;
            loop {
                if let (true, Some(room_id)) = (caught_up, &found) {
                    return String::clone(room_id);
                }
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::CaughtUp => {
                        assert!(!caught_up, "reported twice");
                        caught_up = true;
                    }
                    MatrixEvent::Rooms(rooms) => {
                        let shared = rooms.iter().find(|summary| {
                            !summary.is_pending()
                                && RoomId::parse(&summary.id)
                                    .ok()
                                    .and_then(|id| other.get_room(&id))
                                    .is_some_and(|room| {
                                        room.state() == matrix_sdk::RoomState::Joined
                                            && !room.encryption_state().is_encrypted()
                                    })
                        });
                        if let Some(summary) = shared {
                            found = Some(summary.id.clone());
                        }
                    }
                    _ => {}
                }
            }
        };
        let room_id = tokio::time::timeout(Duration::from_secs(30), find_room)
            .await
            .expect(
                "no unencrypted room that both users have joined, or no word of the first sync",
            );
        let other_room = other.get_room(&RoomId::parse(&room_id).unwrap()).unwrap();

        // Waits for messages of the room, as asked for with `generation`, that
        // `check` accepts.
        async fn until<T>(
            events: &mut crate::matrix::MatrixEventRx,
            generation: u64,
            what: &str,
            check: impl Fn(&[Message]) -> Option<T>,
        ) -> T {
            let wait = async {
                loop {
                    match events.recv().await.expect("worker stopped") {
                        MatrixEvent::Timeline {
                            messages,
                            generation: of,
                            ..
                        } if of == generation => {
                            if let Some(found) = check(&messages) {
                                return found;
                            }
                        }
                        MatrixEvent::ActionFailed(err) => panic!("{err}"),
                        _ => {}
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(30), wait)
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
        }
        let markers = |messages: &[Message]| {
            messages
                .iter()
                .filter(|m| m.kind == MsgKind::ReadMarker)
                .count()
        };

        // We write and have read everything.
        let run = std::process::id();
        let ours = format!("marker test {run}: ours");
        handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });
        handle.send(MatrixCmd::Send {
            send: 0,
            room_id: room_id.clone(),
            message: crate::format::parse(&ours),
            reply_to: None,
        });
        until(&mut events, 1, "our message to be sent", |messages| {
            let sent = messages.iter().find(|m| m.body == ours)?;
            matches!(sent.item, Some(crate::model::ItemRef::Event(_))).then_some(())
        })
        .await;
        handle.send(MatrixCmd::MarkRead {
            room_id: room_id.clone(),
            public: false,
        });

        // Reading is not answered: give it the time to reach the server, or what
        // comes next would be read along with the rest.
        tokio::time::sleep(Duration::from_secs(2)).await;

        // The other user writes twice: the marker stands right before the first.
        let first = format!("marker test {run}: first");
        let second = format!("marker test {run}: second");
        for text in [&first, &second] {
            other_room
                .send(RoomMessageEventContent::text_plain(text.as_str()))
                .await
                .expect("message of the second user");
        }
        let before_first = |messages: &[Message]| {
            let at = messages.iter().position(|m| m.body == first)?;
            messages.iter().find(|m| m.body == second)?;
            (at > 0 && messages[at - 1].kind == MsgKind::ReadMarker && markers(messages) == 1)
                .then_some(())
        };
        until(&mut events, 1, "the marker before the news", before_first).await;

        // Opened afresh (as after going to another room and back), the first thing
        // the worker sends has it there as well: that is what the app places its
        // "new" line by.
        handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 2,
        });
        let at_once = until(&mut events, 2, "the room's messages", |messages| {
            Some(before_first(messages).is_some())
        })
        .await;
        assert!(at_once, "the first update after opening had no marker");

        // Read: the marker goes (to the end, where it is not shown).
        handle.send(MatrixCmd::MarkRead {
            room_id: room_id.clone(),
            public: false,
        });
        until(&mut events, 2, "the marker to go", |messages| {
            (markers(messages) == 0).then_some(())
        })
        .await;
        handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 3,
        });
        let gone = until(&mut events, 3, "the room's messages", |messages| {
            Some(markers(messages) == 0)
        })
        .await;
        assert!(gone, "a marker though everything was read");

        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = other.matrix_auth().logout().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn alice_jumps_to_unloaded_message_across_more_than_60_events() {
        use matrix_sdk::Client;
        use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
        use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
        use std::time::Duration;

        let _ = tracing_subscriber::fmt()
            .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
            .with_test_writer()
            .try_init();
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let user = std::env::var("MATRIX_RAT_TEST_USER").unwrap_or_else(|_| "alice".to_owned());
        let password =
            std::env::var("MATRIX_RAT_TEST_PASSWORD").unwrap_or_else(|_| "alicepass".to_owned());

        let setup = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .expect("build temp client");
        setup
            .matrix_auth()
            .login_username(&user, &password)
            .await
            .expect("login temp client");
        let created = setup
            .create_room(CreateRoom::new())
            .await
            .expect("create room");
        let room_id = created.room_id().to_string();

        let mut first_event_id = None;
        for i in 0..65 {
            let sent = created
                .send(RoomMessageEventContent::text_plain(format!("msg-{i:03}")))
                .await
                .expect("send message");
            if i == 0 {
                first_event_id = Some(sent.response.event_id.to_string());
            }
        }
        let first_event_id = first_event_id.expect("recorded msg-000 event id");
        let _ = setup.matrix_auth().logout().await;

        let root = std::env::temp_dir().join(format!("matrix-rat-jump-{}", std::process::id()));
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
            homeserver,
            username: user,
            password: password.into(),
        });

        tokio::time::timeout(Duration::from_secs(30), async {
            let mut synced = false;
            let mut saw_room = false;
            while !(synced && saw_room) {
                match events.recv().await.expect("worker event") {
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::Sync(crate::matrix::SyncStatus::Synced) => synced = true,
                    MatrixEvent::Rooms(list) if list.iter().any(|r| r.id == room_id) => {
                        saw_room = true;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for sync and room list");

        // Open the room normally: initial live slice contains msg-064 and omits msg-000.
        handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match events.recv().await.expect("worker event") {
                    MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::Timeline {
                        room_id: ev_room,
                        generation: 1,
                        messages,
                        detached: None,
                        ..
                    } if ev_room == room_id && messages.iter().any(|m| m.body == "msg-064") => {
                        assert!(
                            !messages.iter().any(|m| m.body == "msg-000"),
                            "initial live slice should not already hold msg-000"
                        );
                        return;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for initial live timeline");

        // Jump to msg-000 across >60 events via /context detached timeline.
        handle.send(MatrixCmd::OpenEvent {
            room_id: room_id.clone(),
            event_id: first_event_id.clone(),
            thread_root: None,
            generation: 2,
        });
        let initial_slice_len = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match events.recv().await.expect("worker event") {
                    MatrixEvent::JumpFailed { reason, .. } => panic!("jump failed: {reason}"),
                    MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::Timeline {
                        room_id: ev_room,
                        generation: 2,
                        messages,
                        detached: Some(detached),
                        ..
                    } if ev_room == room_id => {
                        assert_eq!(detached.target_event, first_event_id);
                        assert!(!detached.reached_end);
                        assert!(
                            messages.iter().any(|m| m.body == "msg-000"),
                            "detached slice should load target msg-000"
                        );
                        return messages.len();
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for detached event timeline");

        // Paginate forwards from the detached slice and observe growth.
        handle.send(MatrixCmd::PaginateForwards {
            room_id: room_id.clone(),
            generation: 2,
        });
        tokio::time::timeout(Duration::from_secs(30), async {
            let mut saw_forward_ack = false;
            let mut latest_len = initial_slice_len;
            loop {
                match events.recv().await.expect("worker event") {
                    MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::PaginatedForwards { generation: 2, .. } => {
                        saw_forward_ack = true;
                    }
                    MatrixEvent::Timeline {
                        room_id: ev_room,
                        generation: 2,
                        messages,
                        ..
                    } if ev_room == room_id => {
                        latest_len = messages.len();
                    }
                    _ => {}
                }
                if saw_forward_ack && latest_len > initial_slice_len {
                    return;
                }
            }
        })
        .await
        .expect("timed out waiting for forward growth in detached timeline");

        // Return to the live timeline for the room.
        handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 3,
        });
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match events.recv().await.expect("worker event") {
                    MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::Timeline {
                        room_id: ev_room,
                        generation: 3,
                        messages,
                        detached: None,
                        ..
                    } if ev_room == room_id && messages.iter().any(|m| m.body == "msg-064") => {
                        return;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out returning to live timeline");

        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn detached_timeline_reports_new_live_messages() {
        use matrix_sdk::Client;
        use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
        use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
        use std::time::Duration;

        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let user = std::env::var("MATRIX_RAT_TEST_USER").unwrap_or_else(|_| "alice".to_owned());
        let password =
            std::env::var("MATRIX_RAT_TEST_PASSWORD").unwrap_or_else(|_| "alicepass".to_owned());
        let bob_name = std::env::var("MATRIX_RAT_TEST_USER2").unwrap_or_else(|_| "bob".to_owned());
        let bob_pass =
            std::env::var("MATRIX_RAT_TEST_PASSWORD2").unwrap_or_else(|_| "bobpass".to_owned());

        let alice_setup = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        alice_setup
            .matrix_auth()
            .login_username(&user, &password)
            .await
            .unwrap();
        let bob = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        bob.matrix_auth()
            .login_username(&bob_name, &bob_pass)
            .await
            .unwrap();

        let created = alice_setup.create_room(CreateRoom::new()).await.unwrap();
        let room_id = created.room_id().to_string();
        created
            .invite_user_by_id(bob.user_id().unwrap())
            .await
            .unwrap();
        let bob_room = bob.join_room_by_id(created.room_id()).await.unwrap();

        let mut first_event_id = None;
        for i in 0..65 {
            let sent = created
                .send(RoomMessageEventContent::text_plain(format!("old-{i:03}")))
                .await
                .unwrap();
            if i == 0 {
                first_event_id = Some(sent.response.event_id.to_string());
            }
        }
        let first_event_id = first_event_id.unwrap();

        let root =
            std::env::temp_dir().join(format!("matrix-rat-detached-new-{}", std::process::id()));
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
            homeserver,
            username: user,
            password: password.into(),
        });

        tokio::time::timeout(Duration::from_secs(30), async {
            let mut synced = false;
            let mut saw_room = false;
            while !(synced && saw_room) {
                match events.recv().await.expect("worker event") {
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::Sync(crate::matrix::SyncStatus::Synced) => synced = true,
                    MatrixEvent::Rooms(list) if list.iter().any(|r| r.id == room_id) => {
                        saw_room = true;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for sync");

        // Open live first so the live timeline is warm and cached.
        handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match events.recv().await.expect("worker event") {
                    MatrixEvent::Timeline {
                        room_id: r,
                        generation: 1,
                        messages,
                        ..
                    } if r == room_id && messages.iter().any(|m| m.body == "old-064") => return,
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out opening live room");

        // Jump to msg-000 into a detached `/context` timeline.
        handle.send(MatrixCmd::OpenEvent {
            room_id: room_id.clone(),
            event_id: first_event_id,
            thread_root: None,
            generation: 2,
        });
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match events.recv().await.expect("worker event") {
                    MatrixEvent::Timeline {
                        room_id: r,
                        generation: 2,
                        detached: Some(_),
                        ..
                    } if r == room_id => return,
                    MatrixEvent::JumpFailed { reason, .. } => panic!("{reason}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out opening detached timeline");

        // Alice sending from another client should NOT increment new count; Bob sending 2 should.
        created
            .send(RoomMessageEventContent::text_plain("own later message"))
            .await
            .unwrap();
        bob_room
            .send(RoomMessageEventContent::text_plain("bob while detached 1"))
            .await
            .unwrap();
        bob_room
            .send(RoomMessageEventContent::text_plain("bob while detached 2"))
            .await
            .unwrap();

        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match events.recv().await.expect("worker event") {
                    MatrixEvent::DetachedNew {
                        generation: 2,
                        count,
                    } if count >= 2 => {
                        assert_eq!(count, 2);
                        return;
                    }
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for DetachedNew count == 2");

        let _ = created.leave().await;
        let _ = alice_setup.matrix_auth().logout().await;
        let _ = bob.matrix_auth().logout().await;
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(root);
    }

    /// Files whose send the session stops before the first is in the send queue (here
    /// it waits for the server's upload limit, which never comes) are answered as not
    /// sent, so that they and their caption go back to the composer. Before, the answer
    /// never came: the files were neither sent nor given back.
    #[tokio::test(flavor = "multi_thread")]
    async fn files_stopped_before_the_send_queue_has_them_are_answered_as_not_sent() {
        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};

        const ROOM: &str = "!stopped:localhost";
        let server = fake::Server::answering(
            serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
            Box::new(|request| {
                request
                    .path
                    .ends_with("/media/config")
                    .then_some(fake::Reply::Never)
            }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) =
            live_timelines_of(client.clone(), &LeftRooms::default());
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: ROOM.to_owned(),
                generation: 1,
            })
            .await;
        timeline_where(&mut events, ROOM, 1, |_| true).await;
        let scratch = crate::upload::tests::Scratch::new("stopped-files");
        let path = scratch.file("notes.txt", b"notes");
        timelines
            .handle(MatrixCmd::SendFiles {
                metadata: crate::picture_metadata::Metadata::Keep,
                send: 4,
                room_id: ROOM.to_owned(),
                files: vec![path.into()],
                caption: Some(crate::format::parse("the caption")),
                reply_to: None,
                noted: Vec::new(),
            })
            .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        // The session ends (stopped, as after a logout: the timelines stay until the
        // worker lets go of them).
        timelines.stop().await;
        let answer = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Some(MatrixEvent::FilesNotSent { send, reason }) => return (send, reason),
                    Some(MatrixEvent::FilesSent(_)) => panic!("the files were not sent"),
                    Some(_) => {}
                    None => panic!("no answer"),
                }
            }
        })
        .await
        .expect("files stopped half-way are answered");
        drop(timelines);
        assert_eq!(answer.0, 4);
        assert_eq!(answer.1, "The connection stopped before it was sent");
    }

    /// Files whose send the session stops after the first, with the caption, is in the
    /// send queue: the files not reached yet are answered as not sent, from the second
    /// on, so that they wait in the composer again. Before, the answer said that all of
    /// them were sent.
    #[tokio::test(flavor = "multi_thread")]
    async fn files_stopped_after_the_first_is_queued_are_answered_as_partly_sent() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};

        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};

        const ROOM: &str = "!partly:localhost";
        let server = fake::Server::start(
            serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) =
            live_timelines_of(client.clone(), &LeftRooms::default());
        // The second file is made ready only once the test lets it: the session ends
        // while it waits.
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = Mutex::new(held);
        let made = Arc::new(AtomicUsize::new(0));
        timelines.uploads.prepare_with(Arc::new({
            let made = Arc::clone(&made);
            move |file, metadata, limit, progress| {
                if made.fetch_add(1, Ordering::SeqCst) == 1 {
                    let _ = held.lock().unwrap().recv();
                }
                super::super::upload::prepare(file, metadata, limit, progress)
            }
        }));
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: ROOM.to_owned(),
                generation: 1,
            })
            .await;
        timeline_where(&mut events, ROOM, 1, |_| true).await;
        let files = ["one.txt", "two.txt", "three.txt"].map(in_memory).into();
        timelines
            .handle(MatrixCmd::SendFiles {
                metadata: crate::picture_metadata::Metadata::Keep,
                send: 5,
                room_id: ROOM.to_owned(),
                files,
                caption: Some(crate::format::parse("the caption")),
                reply_to: None,
                noted: Vec::new(),
            })
            .await;
        // The first is in the send queue once the second is being made ready.
        tokio::time::timeout(Duration::from_secs(10), async {
            while made.load(Ordering::SeqCst) < 2 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the second file is made ready");
        // The session ends (stopped, as after a logout).
        timelines.stop().await;
        let answer = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Some(MatrixEvent::FilesPartlySent { send, from, reason }) => {
                        return (send, from, reason);
                    }
                    Some(MatrixEvent::FilesSent(_)) => panic!("not all of them were sent"),
                    Some(MatrixEvent::FilesNotSent { .. }) => panic!("the first was sent"),
                    Some(_) => {}
                    None => panic!("no answer"),
                }
            }
        })
        .await
        .expect("files stopped part-way are answered");
        drop(timelines);
        let _ = release.send(());
        assert_eq!(
            answer,
            (5, 1, "The connection stopped before it was sent".to_owned())
        );
    }

    /// A send is stopped, as a crash stops it, just as the note of a file that had waited its
    /// turn is being taken from the store. The app was not told of that file yet, so the
    /// answer that is owed says how it went: one that went is not among those not sent, and
    /// one that was refused still is. Its note is still there, for the app to know it by.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_send_stopped_as_the_note_of_a_file_goes_counts_that_file_once() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};

        use crate::matrix::big_upload::{WaitingFile, take_interrupted};
        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};

        const ROOM: &str = "!noted:localhost";
        let names = ["one.txt", "two.txt", "three.txt"];
        let stopped = "The connection stopped before it was sent";
        let partly = |from: usize| MatrixEvent::FilesPartlySent {
            send: 7,
            from,
            reason: stopped.to_owned(),
        };
        let gone = MatrixEvent::FilesNotSent {
            send: 7,
            reason: "one.txt does not exist".to_owned(),
        };
        // The file whose note goes, whether it was refused, and the answer owed then.
        for (at, refused, owed) in [
            (1, false, partly(2)),
            (2, false, MatrixEvent::FilesSent(7)),
            (1, true, partly(1)),
            (0, true, gone),
        ] {
            let server = fake::Server::start(
                serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
            )
            .await;
            let client = fake_client_with_cache(&server.url).await;
            let (mut timelines, mut events, _watches) =
                live_timelines_of(client.clone(), &LeftRooms::default());
            let (release, held) = std::sync::mpsc::channel::<()>();
            let held = Mutex::new(held);
            let made = Arc::new(AtomicUsize::new(0));
            timelines.uploads.prepare_with(Arc::new({
                let made = Arc::clone(&made);
                move |file, metadata, limit, progress| {
                    if made.fetch_add(1, Ordering::SeqCst) == at {
                        let _ = held.lock().unwrap().recv();
                        if refused {
                            let why = format!("{} does not exist", names[at]);
                            return Err(crate::upload::NotReady::Reason(why));
                        }
                    }
                    super::super::upload::prepare(file, metadata, limit, progress)
                }
            }));
            let waiting = (101..).zip(names).map(|(upload, name)| WaitingFile {
                upload,
                name: name.to_owned(),
                size: 3,
            });
            let waiting = waiting.collect();
            timelines.big_uploads.note_waiting(ROOM, waiting).await;
            timelines
                .handle(MatrixCmd::SendFiles {
                    metadata: crate::picture_metadata::Metadata::Keep,
                    send: 7,
                    room_id: ROOM.to_owned(),
                    files: names.map(in_memory).into(),
                    caption: None,
                    reply_to: None,
                    noted: vec![101, 102, 103],
                })
                .await;
            timelines.settle_builds().await;
            let reaches = |count: Arc<AtomicUsize>, most: usize| async move {
                let there = async {
                    while count.load(Ordering::SeqCst) < most {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                };
                tokio::time::timeout(Duration::from_secs(10), there)
                    .await
                    .expect("the send goes on");
            };
            reaches(Arc::clone(&made), at + 1).await;
            // Each file before it is told of, and its note gone: the next one begun says so.
            let (notes, forgets) = timelines.big_uploads.hold_notes().await;
            let so_far = forgets.load(Ordering::SeqCst);
            release.send(()).unwrap();
            reaches(forgets, so_far + 1).await;
            // Nothing is told of it as long as the note is there.
            let mut told = Vec::new();
            while let Ok(event) = events.try_recv() {
                match event {
                    MatrixEvent::FileOfSend { at, .. } => told.push(at),
                    MatrixEvent::FilesSent(_)
                    | MatrixEvent::FilesNotSent { .. }
                    | MatrixEvent::FilesPartlySent { .. } => panic!("answered before a stop"),
                    _ => {}
                }
            }
            drop(timelines);
            let answer = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    match events.recv().await.expect("an answer") {
                        MatrixEvent::FileOfSend { at, .. } => told.push(at),
                        answer @ (MatrixEvent::FilesSent(_)
                        | MatrixEvent::FilesNotSent { .. }
                        | MatrixEvent::FilesPartlySent { .. }) => return answer,
                        _ => {}
                    }
                }
            })
            .await
            .expect("a send that was stopped is answered");
            assert_eq!(told, (0..at).collect::<Vec<_>>(), "refused: {refused}");
            assert_eq!(saying(&answer), saying(&owed));
            drop(notes);
            let cut = take_interrupted(&client, &AtomicBool::default()).await.0;
            let cut: Vec<&str> = cut.iter().map(|cut| cut.name.as_str()).collect();
            assert_eq!(cut, names[at..]);
        }
    }

    /// What an answer on a send says, reasons and all, which its `Debug` output leaves out.
    fn saying(answer: &crate::matrix::MatrixEvent) -> (u64, Option<usize>, Option<&str>) {
        use crate::matrix::MatrixEvent;

        match answer {
            MatrixEvent::FilesSent(send) => (*send, None, None),
            MatrixEvent::FilesPartlySent { send, from, reason } => {
                (*send, Some(*from), Some(reason))
            }
            MatrixEvent::FilesNotSent { send, reason } => (*send, None, Some(reason)),
            _ => panic!("no answer on a send"),
        }
    }

    /// An app, signed in as the client of [`fake_client_with_cache`], with `room` open, and
    /// what it asks of its worker.
    pub(super) fn app_in(
        room: &str,
    ) -> (
        crate::app::App,
        tokio::sync::mpsc::UnboundedReceiver<crate::matrix::MatrixCmd>,
    ) {
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

        let (handle, asked) = MatrixHandle::for_test();
        let mut app = crate::app::App::new_in_scheme(
            &crate::config::Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: fake::ME.to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
            id: room.to_owned(),
            name: "Alpha".to_owned(),
            category: RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: false,
            call_participants: 0,
            lineage: crate::replaced::Lineage::default(),
        }]));
        (app, asked)
    }

    /// Of three files sent together the second is gone by the time its turn comes: the
    /// others go, with the caption, and the user is told which one did not and why. It is
    /// back in the composer, and what was begun there meanwhile is as it was.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_later_file_that_is_refused_is_named_and_back_in_the_composer() {
        use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};

        const ROOM: &str = "!refused:localhost";
        let server = fake::Server::start(
            serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) =
            live_timelines_of(client.clone(), &LeftRooms::default());
        let (mut app, mut asked) = app_in(ROOM);
        let scratch = crate::upload::tests::Scratch::new("refused-later");
        let paths = ["one.txt", "two.txt", "three.txt"].map(|name| scratch.file(name, b"notes"));
        let pasted = paths.each_ref().map(|path| path.display().to_string());
        let typed = |app: &mut crate::app::App, text: &str| {
            for c in text.chars() {
                app.on_event(InputEvent::Key(KeyEvent::new(
                    KeyCode::Char(c),
                    KeyModifiers::NONE,
                )));
            }
        };
        app.on_event(InputEvent::Paste(pasted.join("\n")));
        assert_eq!(app.attachments().len(), 3);
        typed(&mut app, "the caption");
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        assert!(app.attachments().is_empty());
        std::fs::remove_file(&paths[1]).unwrap();
        while let Ok(command) = asked.try_recv() {
            if matches!(command, MatrixCmd::SendFiles { .. }) {
                timelines.handle(command).await;
            }
        }
        timelines.settle_builds().await;
        typed(&mut app, "something new");
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let event = events.recv().await.expect("an answer");
                let done = matches!(event, MatrixEvent::FilesSent(_));
                assert!(!matches!(event, MatrixEvent::FilesNotSent { .. }));
                app.on_matrix(event);
                if done {
                    break;
                }
            }
        })
        .await
        .expect("an answer in time");
        timelines.stop().await;
        let back: Vec<&str> = app
            .attachments()
            .iter()
            .map(|file| file.name.as_str())
            .collect();
        assert_eq!(back, ["two.txt"]);
        let told = app.toast.as_ref().map_or("", |(text, _)| text.as_str());
        assert_eq!(told, "two.txt does not exist. It is back in the composer");
        assert_eq!(app.composer.text(), "something new");
    }

    /// With the setting on none of several files goes if one is a picture whose metadata
    /// cannot be removed, wherever it stands among them: all of them and the caption come
    /// back. Pictures that can be cleaned go clean, from the disk as from memory; with the
    /// setting off all go as they are.
    #[tokio::test(flavor = "multi_thread")]
    async fn no_file_of_a_send_goes_if_a_picture_among_them_cannot_be_cleaned() {
        use std::sync::{Arc, Mutex};

        use matrix_sdk_ui::timeline::AttachmentSource;

        use crate::files::Source;
        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent, OutgoingFile};
        use crate::picture_metadata::Metadata;
        use crate::picture_metadata::tests::{full, heic, tells};

        const ROOM: &str = "!clean:localhost";
        let server = fake::Server::start(
            serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) =
            live_timelines_of(client.clone(), &LeftRooms::default());
        // What is made ready goes into the send queue as it is.
        let ready = Arc::new(Mutex::new(Vec::new()));
        timelines.uploads.prepare_with(Arc::new({
            let ready = Arc::clone(&ready);
            move |file, metadata, limit, progress| {
                let made = super::super::upload::prepare(file, metadata, limit, progress);
                if let Ok((_, AttachmentSource::Data { bytes, .. }, ..)) = &made {
                    ready.lock().unwrap().push(bytes.clone());
                }
                made
            }
        }));
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: ROOM.to_owned(),
                generation: 1,
            })
            .await;
        timeline_where(&mut events, ROOM, 1, |_| true).await;

        let scratch = crate::upload::tests::Scratch::new("metadata-send");
        let on_disk = |name: &str, bytes: &[u8]| OutgoingFile::from(scratch.file(name, bytes));
        let in_memory = |name: &str, bytes: &[u8]| {
            OutgoingFile::from(Source::Bytes {
                name: name.to_owned(),
                mime: String::new(),
                data: bytes.into(),
                video: None,
                small: None,
            })
        };
        let photo = full(image::ImageFormat::Jpeg, 6);
        let refused = [
            vec![on_disk("IMG_1.heic", &heic())],
            vec![in_memory("IMG_1.heic", &heic())],
            vec![
                on_disk("photo.jpg", &photo),
                on_disk("notes.txt", b"notes"),
                on_disk("IMG_1.heic", &heic()),
            ],
            vec![
                in_memory("photo.jpg", &photo),
                in_memory("IMG_1.heic", &heic()),
                in_memory("notes.txt", b"notes"),
            ],
        ];
        let sends = refused.len() as u64;
        for (send, files) in (1..).zip(refused) {
            timelines
                .handle(MatrixCmd::SendFiles {
                    send,
                    room_id: ROOM.to_owned(),
                    files,
                    caption: Some(crate::format::parse("the caption")),
                    reply_to: None,
                    metadata: Metadata::Remove,
                    noted: Vec::new(),
                })
                .await;
            let answer = tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    match events.recv().await.expect("an answer") {
                        MatrixEvent::FilesNotSent { send, reason } => return (send, reason),
                        MatrixEvent::FilesSent(_) => panic!("something was sent"),
                        MatrixEvent::FileOfSend { .. } => panic!("only a part was sent"),
                        _ => {}
                    }
                }
            })
            .await
            .expect("an answer in time");
            let why = "Not sent, its metadata could not be removed: IMG_1.heic. Turn off \
                       Remove picture metadata to send it as it is";
            assert_eq!(answer, (send, why.to_owned()));
        }
        assert!(ready.lock().unwrap().is_empty());

        let clean = crate::picture_metadata::clean("photo.jpg", None, photo.clone()).unwrap();
        assert!(tells(&photo) && !tells(&clean));
        for (n, metadata, expected) in [(1, Metadata::Remove, &clean), (2, Metadata::Keep, &photo)]
        {
            timelines
                .handle(MatrixCmd::SendFiles {
                    send: sends + n,
                    room_id: ROOM.to_owned(),
                    files: vec![
                        on_disk("photo.jpg", &photo),
                        in_memory("photo.jpg", &photo),
                        on_disk("notes.txt", b"notes"),
                    ],
                    caption: None,
                    reply_to: None,
                    metadata,
                    noted: Vec::new(),
                })
                .await;
            tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    match events.recv().await.expect("an answer") {
                        MatrixEvent::FilesSent(send) => return assert_eq!(send, sends + n),
                        MatrixEvent::FilesNotSent { reason, .. }
                        | MatrixEvent::FileOfSend {
                            result: Err(reason),
                            ..
                        } => panic!("{reason}"),
                        _ => {}
                    }
                }
            })
            .await
            .expect("an answer in time");
            let ready = std::mem::take(&mut *ready.lock().unwrap());
            assert!(ready == [&expected[..], &expected[..], b"notes"]);
        }
        timelines.stop().await;
    }

    /// A file for a send that is stopped while it is made ready. Not one from the disk: a
    /// read held up takes one of the few there may be at a time, and stopped before it
    /// began it counts as one of a hung mount. Both hold for all reads of the process, and
    /// the files of a test that runs beside this one would be refused.
    pub(in crate::matrix) fn in_memory(name: &str) -> crate::matrix::OutgoingFile {
        crate::upload::Source::Bytes {
            name: name.to_owned(),
            mime: String::new(),
            data: name.as_bytes().into(),
            video: None,
            small: None,
        }
        .into()
    }

    /// Files that waited their turn behind a big upload, and now go on as a send, stay
    /// noted as waiting until each reaches the send queue: the worker forgets each note
    /// as its file gets there, and those left when the session ends meanwhile (the app
    /// is told of those not sent; what it would say back reaches a worker that has left
    /// the session). The next start tells of none of them: not the file that went, nor
    /// those the app told of. A file still waiting stays noted. Before, the notes were
    /// the app's to forget, too late at the end of a session: the next start told every
    /// file of the send as not sent, the one that went too.
    #[tokio::test(flavor = "multi_thread")]
    async fn files_that_waited_their_turn_are_not_told_as_not_sent_after_the_session_ends() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};

        use crate::matrix::big_upload::{WaitingFile, take_interrupted};
        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};

        const ROOM: &str = "!waited:localhost";
        let server = fake::Server::start(
            serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) =
            live_timelines_of(client.clone(), &LeftRooms::default());
        // The second file is made ready only once the test lets it: the session ends
        // while it waits.
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = Mutex::new(held);
        let made = Arc::new(AtomicUsize::new(0));
        timelines.uploads.prepare_with(Arc::new({
            let made = Arc::clone(&made);
            move |file, metadata, limit, progress| {
                if made.fetch_add(1, Ordering::SeqCst) == 1 {
                    let _ = held.lock().unwrap().recv();
                }
                super::super::upload::prepare(file, metadata, limit, progress)
            }
        }));
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: ROOM.to_owned(),
                generation: 1,
            })
            .await;
        timeline_where(&mut events, ROOM, 1, |_| true).await;
        let names = ["one.txt", "two.txt", "three.txt", "later.txt"];
        let waiting = names
            .iter()
            .zip(101..)
            .map(|(name, upload)| WaitingFile {
                upload,
                name: (*name).to_owned(),
                size: 3,
            })
            .collect();
        timelines.big_uploads.note_waiting(ROOM, waiting).await;
        let noted = |timelines: &super::Timelines| -> Vec<String> {
            timelines
                .big_uploads
                .noted()
                .into_iter()
                .map(|(_, name)| name)
                .collect()
        };
        assert_eq!(noted(&timelines), names);
        let files = names[..3].iter().map(|name| in_memory(name)).collect();
        timelines
            .handle(MatrixCmd::SendFiles {
                metadata: crate::picture_metadata::Metadata::Keep,
                send: 6,
                room_id: ROOM.to_owned(),
                files,
                caption: None,
                reply_to: None,
                noted: vec![101, 102, 103],
            })
            .await;
        // The first is in the send queue once the second is being made ready: no longer
        // noted as waiting.
        tokio::time::timeout(Duration::from_secs(10), async {
            while made.load(Ordering::SeqCst) < 2 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the second file is made ready");
        assert_eq!(noted(&timelines), ["two.txt", "three.txt", "later.txt"]);
        // The session ends (stopped, as after a soft logout, which keeps the store).
        timelines.stop().await;
        let answer = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Some(MatrixEvent::FilesPartlySent { send, from, .. }) => return (send, from),
                    Some(MatrixEvent::FilesSent(_)) => panic!("not all of them were sent"),
                    Some(MatrixEvent::FilesNotSent { .. }) => panic!("the first was sent"),
                    Some(_) => {}
                    None => panic!("no answer"),
                }
            }
        })
        .await
        .expect("files stopped part-way are answered");
        assert_eq!(answer, (6, 1));
        drop(timelines);
        let _ = release.send(());
        let told: Vec<String> = take_interrupted(&client, &AtomicBool::default())
            .await
            .0
            .into_iter()
            .map(|cut| cut.name)
            .collect();
        assert_eq!(told, ["later.txt"]);
    }

    /// A big upload under way is noted in the store of the login, so that one a
    /// closed or killed page cut off is told of at the next start, once. One sent, or
    /// put away by the user, is not; one that failed stays noted until it is put away.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_big_upload_cut_off_is_told_at_the_next_start_once() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU8, Ordering};

        use crate::files::PickedFile;
        use crate::matrix::big_upload::take_interrupted;
        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{BigUploadCmd, BigUploadState, MatrixCmd, MatrixEvent};

        const ROOM: &str = "!big:localhost";
        // How the server takes the file: 0 takes it, 1 never answers, 2 refuses it.
        let taking = Arc::new(AtomicU8::new(0));
        let server = fake::Server::answering(
            serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
            Box::new({
                let taking = Arc::clone(&taking);
                move |request| {
                    let path = request.path.as_str();
                    if request.method == "GET" && path.contains("/state/m.room.encryption") {
                        return Some(fake::Reply::Status(
                            404,
                            serde_json::json!({ "errcode": "M_NOT_FOUND", "error": "no" })
                                .to_string(),
                        ));
                    }
                    if path.ends_with("/media/config") {
                        return Some(fake::Reply::Json(
                            serde_json::json!({ "m.upload.size": 1_000_000 }).to_string(),
                        ));
                    }
                    if request.method != "POST" || !path.ends_with("/media/v3/upload") {
                        return None;
                    }
                    Some(match taking.load(Ordering::SeqCst) {
                        0 => fake::Reply::Json(
                            serde_json::json!({ "content_uri": "mxc://localhost/big" }).to_string(),
                        ),
                        1 => fake::Reply::Never,
                        _ => fake::Reply::Status(
                            403,
                            serde_json::json!({ "errcode": "M_FORBIDDEN", "error": "no" })
                                .to_string(),
                        ),
                    })
                }
            }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) =
            live_timelines_of(client.clone(), &LeftRooms::default());
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: ROOM.to_owned(),
                generation: 1,
            })
            .await;
        timeline_where(&mut events, ROOM, 1, |_| true).await;
        let start = |upload: u64, name: &str| {
            MatrixCmd::BigUpload(BigUploadCmd::Start {
                metadata: crate::picture_metadata::Metadata::Keep,
                upload,
                attempt: 1,
                room_id: ROOM.to_owned(),
                file: PickedFile::from_bytes(name, "application/pdf", vec![7; 1000]),
                caption: None,
                reply_to: None,
            })
        };
        // Waits for upload `upload` to be where `at` says.
        async fn until(
            events: &mut crate::matrix::MatrixEventRx,
            upload: u64,
            at: impl Fn(&BigUploadState) -> bool,
        ) {
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    match events.recv().await {
                        Some(MatrixEvent::BigUpload(update))
                            if update.upload == upload && at(&update.state) =>
                        {
                            return;
                        }
                        Some(_) => {}
                        None => panic!("no answer"),
                    }
                }
            })
            .await
            .expect("the upload gets there");
        }

        // Sent.
        timelines.handle(start(1, "one.pdf")).await;
        until(&mut events, 1, |state| *state == BigUploadState::Sent).await;
        // Refused by the server, and not put away.
        taking.store(2, Ordering::SeqCst);
        timelines.handle(start(2, "two.pdf")).await;
        until(&mut events, 2, |state| {
            matches!(state, BigUploadState::Failed(_))
        })
        .await;
        // On its way, and cancelled.
        taking.store(1, Ordering::SeqCst);
        timelines.handle(start(3, "three.pdf")).await;
        until(&mut events, 3, |state| {
            matches!(state, BigUploadState::Uploading { .. })
        })
        .await;
        timelines
            .handle(MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: 3 }))
            .await;
        // Refused, then put away by the user (the app cancels it).
        taking.store(2, Ordering::SeqCst);
        timelines.handle(start(5, "five.pdf")).await;
        until(&mut events, 5, |state| {
            matches!(state, BigUploadState::Failed(_))
        })
        .await;
        timelines
            .handle(MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: 5 }))
            .await;
        // On its way when the session ends.
        taking.store(1, Ordering::SeqCst);
        timelines.handle(start(4, "four.pdf")).await;
        until(&mut events, 4, |state| {
            matches!(state, BigUploadState::Uploading { .. })
        })
        .await;
        drop(timelines);

        // The next start: what did not go, by room, name and size.
        let (told, more) =
            take_interrupted(&client, &std::sync::atomic::AtomicBool::default()).await;
        assert_eq!(more, 0);
        assert_eq!(
            told.iter()
                .map(|cut| (cut.room_id.as_str(), cut.name.as_str(), cut.size))
                .collect::<Vec<_>>(),
            [(ROOM, "two.pdf", 1000), (ROOM, "four.pdf", 1000)]
        );
        // Once the app has told of them, nothing more.
        let (answers, _) = crate::matrix::matrix_event_channel();
        crate::matrix::big_upload::BigUploads::new(client.clone(), answers)
            .told()
            .await;
        assert!(
            take_interrupted(&client, &std::sync::atomic::AtomicBool::default())
                .await
                .0
                .is_empty()
        );
    }

    /// A big upload is noted as under way before the worker takes its next command (a
    /// cancel, say), under its file's own name only: one thread, so the upload's task
    /// has not run yet when that is looked at. Before, its task noted it, which could
    /// come after the cancel had removed the note, and the note stayed.
    #[tokio::test]
    async fn a_big_upload_is_noted_under_a_clean_name_before_it_starts() {
        use crate::files::PickedFile;
        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{BigUploadCmd, MatrixCmd};

        const ROOM: &str = "!noted:localhost";
        let server = fake::Server::answering(
            serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
            Box::new(|request| {
                let path = request.path.as_str();
                if request.method == "GET" && path.contains("/state/m.room.encryption") {
                    return Some(fake::Reply::Status(
                        404,
                        serde_json::json!({ "errcode": "M_NOT_FOUND", "error": "no" }).to_string(),
                    ));
                }
                if path.ends_with("/media/config") {
                    return Some(fake::Reply::Json(
                        serde_json::json!({ "m.upload.size": 1_000_000 }).to_string(),
                    ));
                }
                (request.method == "POST" && path.ends_with("/media/v3/upload"))
                    .then_some(fake::Reply::Never)
            }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) =
            live_timelines_of(client.clone(), &LeftRooms::default());
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: ROOM.to_owned(),
                generation: 1,
            })
            .await;
        timeline_where(&mut events, ROOM, 1, |_| true).await;
        timelines
            .handle(MatrixCmd::BigUpload(BigUploadCmd::Start {
                metadata: crate::picture_metadata::Metadata::Keep,
                upload: 1,
                attempt: 1,
                room_id: ROOM.to_owned(),
                file: PickedFile::from_bytes(
                    "../../dir/clip\u{7}.pdf",
                    "application/pdf",
                    vec![7; 1000],
                ),
                caption: None,
                reply_to: None,
            }))
            .await;
        assert_eq!(timelines.big_uploads.noted(), [(1, "clip.pdf".to_owned())]);
        timelines
            .handle(MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: 1 }))
            .await;
        assert!(timelines.big_uploads.noted().is_empty());
        timelines.stop().await;
    }

    /// A file on its way shows in the room at once as ours and being sent, with how much
    /// of it has gone (what the line under it is made from), and nothing of its message
    /// goes out before the file is up. The stand-in server takes the upload and never
    /// answers, so the file stays on its way for as long as the test looks.
    /// (`upload::tests::files_are_sent_and_arrive` cannot ask this of a real server: a
    /// small file can be up and its message sent between two looks at the room, and
    /// the interface is only shown the room as it is at each look.)
    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_on_its_way_shows_as_being_sent_with_how_much_has_gone() {
        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{MatrixCmd, MatrixEvent};
        use crate::model::{ItemRef, SendState};

        const ROOM: &str = "!upload:localhost";
        let server = fake::Server::answering(
            serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
            Box::new(|request| {
                let path = request.path.as_str();
                // The room is not encrypted: sending asks before it sends.
                if request.method == "GET" && path.contains("/state/m.room.encryption") {
                    return Some(fake::Reply::Status(
                        404,
                        serde_json::json!({ "errcode": "M_NOT_FOUND", "error": "not found" })
                            .to_string(),
                    ));
                }
                if path.ends_with("/media/config") {
                    return Some(fake::Reply::Json(
                        serde_json::json!({ "m.upload.size": 1_000_000 }).to_string(),
                    ));
                }
                // The file is taken, and never answered for. (Not the keys, which are
                // uploaded too.)
                (request.method == "POST" && path.ends_with("/media/v3/upload"))
                    .then_some(fake::Reply::Never)
            }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) =
            live_timelines_of(client.clone(), &LeftRooms::default());
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: ROOM.to_owned(),
                generation: 1,
            })
            .await;
        timeline_where(&mut events, ROOM, 1, |_| true).await;

        // More than one piece of the SDK's (8 KiB each): it tells how far it is after each.
        let scratch = crate::upload::tests::Scratch::new("on-its-way");
        let path = scratch.file("notes.txt", &[b'n'; 20_000]);
        timelines
            .handle(MatrixCmd::SendFiles {
                metadata: crate::picture_metadata::Metadata::Keep,
                send: 7,
                room_id: ROOM.to_owned(),
                files: vec![path.into()],
                caption: None,
                reply_to: None,
                noted: Vec::new(),
            })
            .await;
        let is_ours =
            |m: &crate::model::Message| m.file.as_ref().is_some_and(|f| f.name == "notes.txt");
        // All of it went to the server, which has not answered: how it stays.
        let all_gone = |m: &crate::model::Message| {
            m.upload
                .is_some_and(|(sent, total)| total > 0 && sent == total)
        };
        let mut handed_on = false;
        let mut on_its_way = None;
        tokio::time::timeout(Duration::from_secs(15), async {
            while !handed_on || on_its_way.is_none() {
                match events.recv().await {
                    // The file was read and handed to the send queue, which keeps it
                    // from here on.
                    Some(MatrixEvent::FilesSent(7)) => handed_on = true,
                    Some(MatrixEvent::FilesNotSent { reason, .. }) => panic!("{reason}"),
                    Some(MatrixEvent::ActionFailed(reason)) => panic!("{reason}"),
                    Some(MatrixEvent::Timeline {
                        room_id,
                        generation: 1,
                        messages,
                        ..
                    }) if room_id == ROOM && messages.iter().any(|m| is_ours(m) && all_gone(m)) => {
                        on_its_way = Some(messages);
                    }
                    Some(_) => {}
                    None => panic!("the worker stopped"),
                }
            }
        })
        .await
        .expect("the file never showed as on its way");
        let messages = on_its_way.unwrap();
        let file = messages.iter().find(|m| is_ours(m)).unwrap();
        assert_eq!(file.state, SendState::Sending);
        assert!(file.own);
        assert!(matches!(file.item, Some(ItemRef::Transaction(_))));
        assert_eq!(file.upload, Some((20_000, 20_000)));
        assert_eq!(messages.iter().filter(|m| is_ours(m)).count(), 1);
        // The file went to the server; its message waits for it. Waited for: the SDK
        // counts a piece as gone when it hands it to the connection, and the stand-in
        // server notes a request once it has read all of it, so the room can show the
        // whole file gone a moment before the server has it noted.
        let uploaded =
            |r: &fake::Request| r.method == "POST" && r.path.ends_with("/media/v3/upload");
        tokio::time::timeout(Duration::from_secs(10), async {
            while !server.requests().iter().any(uploaded) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the file never reached the server");
        assert!(
            !server
                .requests()
                .iter()
                .any(|r| r.method == "PUT" && r.path.contains("/send/")),
            "the message went out before its file"
        );
    }

    #[test]
    fn is_timestamp_unsupported_http_classifies_http_errors() {
        use super::is_timestamp_unsupported_http;
        use matrix_sdk::HttpError;
        use matrix_sdk::reqwest::StatusCode;
        use matrix_sdk::ruma::api::error::{
            ErrorBody, ErrorKind, FromHttpResponseError, StandardErrorBody,
        };

        let unrecognized = HttpError::from(FromHttpResponseError::Server(
            matrix_sdk::RumaApiError::MatrixError(matrix_sdk::ruma::api::error::Error::new(
                StatusCode::NOT_FOUND,
                ErrorBody::Standard(StandardErrorBody::new(
                    ErrorKind::Unrecognized,
                    "unrecognized".to_owned(),
                )),
            )),
        ));
        assert!(is_timestamp_unsupported_http(&unrecognized));

        let bare_404 = HttpError::from(FromHttpResponseError::Server(
            matrix_sdk::RumaApiError::MatrixError(matrix_sdk::ruma::api::error::Error::new(
                StatusCode::NOT_FOUND,
                ErrorBody::Json(serde_json::json!({})),
            )),
        ));
        assert!(is_timestamp_unsupported_http(&bare_404));

        let bare_405 = HttpError::from(FromHttpResponseError::Server(
            matrix_sdk::RumaApiError::MatrixError(matrix_sdk::ruma::api::error::Error::new(
                StatusCode::METHOD_NOT_ALLOWED,
                ErrorBody::Json(serde_json::json!({})),
            )),
        ));
        assert!(is_timestamp_unsupported_http(&bare_405));

        let html_404 = HttpError::from(FromHttpResponseError::Server(
            matrix_sdk::RumaApiError::MatrixError(matrix_sdk::ruma::api::error::Error::new(
                StatusCode::NOT_FOUND,
                ErrorBody::NotJson {
                    bytes: b"<html>404</html>".as_slice().into(),
                    deserialization_error: std::sync::Arc::new(
                        serde_json::from_str::<serde_json::Value>("<html>").unwrap_err(),
                    ),
                },
            )),
        ));
        assert!(is_timestamp_unsupported_http(&html_404));

        let deser = HttpError::from(
            FromHttpResponseError::<matrix_sdk::RumaApiError>::Deserialization(
                serde_json::from_str::<serde_json::Value>("<html>")
                    .unwrap_err()
                    .into(),
            ),
        );
        assert!(is_timestamp_unsupported_http(&deser));

        let not_found = HttpError::from(FromHttpResponseError::Server(
            matrix_sdk::RumaApiError::MatrixError(matrix_sdk::ruma::api::error::Error::new(
                StatusCode::NOT_FOUND,
                ErrorBody::Standard(StandardErrorBody::new(
                    ErrorKind::NotFound,
                    "not found".to_owned(),
                )),
            )),
        ));
        assert!(!is_timestamp_unsupported_http(&not_found));

        let forbidden = HttpError::from(FromHttpResponseError::Server(
            matrix_sdk::RumaApiError::MatrixError(matrix_sdk::ruma::api::error::Error::new(
                StatusCode::FORBIDDEN,
                ErrorBody::Standard(StandardErrorBody::new(
                    ErrorKind::Forbidden,
                    "forbidden".to_owned(),
                )),
            )),
        ));
        assert!(!is_timestamp_unsupported_http(&forbidden));
    }

    #[test]
    fn date_fallback_scan_handles_out_of_order_timestamps_whole_older_page_and_future_date() {
        use super::DateFallbackScan;

        let ev = |id: &str, ty: &str, ts: u64| {
            serde_json::json!({
                "event_id": id,
                "type": ty,
                "origin_server_ts": ts,
            })
            .to_string()
        };

        // Out-of-order federated timestamps: a skewed older event (1000) before valid >= 1500
        // events on the same page must not abort scanning that page; earliest >= ts_ms wins,
        // ties prefer the later-scanned (earlier in timeline) event, and message-like wins over state.
        let mut scan = DateFallbackScan::new(1500);
        let page1 = [
            ev("$skewed_old:remote", "m.room.message", 1000),
            ev("$newer:local", "m.room.message", 2500),
            ev("$tie_later_in_tl:local", "m.room.message", 2000),
            ev("$tie_earlier_in_tl:local", "m.room.message", 2000),
            ev("$state_earlier:local", "m.room.name", 1900),
        ];
        assert!(!scan.scan_page(page1.iter().map(String::as_str)));

        // A whole page strictly older than ts_ms stops paging cleanly.
        let page2 = [
            ev("$old_a:local", "m.room.message", 1499),
            ev("$old_b:local", "m.room.message", 1200),
        ];
        assert!(scan.scan_page(page2.iter().map(String::as_str)));
        assert_eq!(scan.finish().as_deref(), Some("$tie_earlier_in_tl:local"));

        // Future date: first page has only older events -> stops immediately with None (NotFound).
        let mut future_scan = DateFallbackScan::new(999_999);
        assert!(
            future_scan.scan_page(
                [ev("$latest:local", "m.room.message", 5000)]
                    .iter()
                    .map(String::as_str)
            )
        );
        assert_eq!(future_scan.finish(), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn event_by_timestamp_maps_ok_not_found_and_failures_over_http() {
        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{DateJumpError, MatrixCmd, MatrixEvent};

        const ROOM: &str = "!date:localhost";
        let server = fake::Server::answering(
            serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
            Box::new(|request| {
                if request.method == "GET" && request.path.contains("/messages") {
                    return Some(fake::Reply::Json(
                        serde_json::json!({
                            "start": "s0",
                            "end": serde_json::Value::Null,
                            "chunk": [{
                                "event_id": "$fallback:localhost",
                                "type": "m.room.message",
                                "sender": "@alice:localhost",
                                "origin_server_ts": 5000,
                                "content": {}
                            }]
                        })
                        .to_string(),
                    ));
                }
                if request.method != "GET" || !request.path.contains("/timestamp_to_event") {
                    return None;
                }
                if request.query.contains("ts=1000") {
                    return Some(fake::Reply::Json(
                        serde_json::json!({
                            "event_id": "$found:localhost",
                            "origin_server_ts": 1234
                        })
                        .to_string(),
                    ));
                }
                if request.query.contains("ts=2000") {
                    return Some(fake::Reply::Status(
                        404,
                        serde_json::json!({ "errcode": "M_NOT_FOUND", "error": "none" })
                            .to_string(),
                    ));
                }
                if request.query.contains("ts=3000") {
                    return Some(fake::Reply::Status(404, "{}".to_owned()));
                }
                if request.query.contains("ts=4000") {
                    return Some(fake::Reply::Status(
                        404,
                        serde_json::json!({ "errcode": "M_UNRECOGNIZED", "error": "unsupported" })
                            .to_string(),
                    ));
                }
                if request.query.contains("ts=4050") {
                    return Some(fake::Reply::Status(
                        405,
                        "<html>405 Not Allowed</html>".to_owned(),
                    ));
                }
                if request.query.contains("ts=4060") {
                    return Some(fake::Reply::Status(
                        404,
                        "<html>404 Not Found</html>".to_owned(),
                    ));
                }
                if request.query.contains("ts=4070") {
                    return Some(fake::Reply::Json("<html>200 Proxy Error</html>".to_owned()));
                }
                Some(fake::Reply::Status(
                    403,
                    serde_json::json!({ "errcode": "M_FORBIDDEN", "error": "forbidden" })
                        .to_string(),
                ))
            }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) =
            live_timelines_of(client.clone(), &LeftRooms::default());

        let cases = [
            (1u64, 1000u64, Ok("$found:localhost".to_owned())),
            (2, 2000, Err(DateJumpError::NotFound)),
            (3, 3000, Ok("$fallback:localhost".to_owned())),
            (4, 4000, Ok("$fallback:localhost".to_owned())),
            (5, 4050, Ok("$fallback:localhost".to_owned())),
            (6, 4060, Ok("$fallback:localhost".to_owned())),
            (7, 4070, Ok("$fallback:localhost".to_owned())),
            (8, 5000, Err(DateJumpError::Failed)),
        ];
        for (req, ts_ms, expected) in cases {
            timelines
                .handle(MatrixCmd::EventByTimestamp {
                    request: req,
                    room_id: ROOM.to_owned(),
                    ts_ms,
                })
                .await;
            let got = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Some(MatrixEvent::DateEvent {
                        request,
                        room_id,
                        result,
                    }) = events.recv().await
                        && request == req
                        && room_id == ROOM
                    {
                        break result;
                    }
                }
            })
            .await
            .expect("timed out waiting for DateEvent");
            assert_eq!(got, expected, "ts_ms={ts_ms}");
        }
        assert!(server.requests().iter().any(|r| {
            r.method == "GET" && r.path.contains("/timestamp_to_event") && r.query.contains("dir=f")
        }));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn event_by_timestamp_falls_back_to_backward_messages_when_unrecognized() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::matrix::left::LeftRooms;
        use crate::matrix::spaces::fake;
        use crate::matrix::{DateJumpError, MatrixCmd, MatrixEvent};

        const ROOM: &str = "!datefb:localhost";
        let mode = std::sync::Arc::new(AtomicUsize::new(0));
        let mode_srv = mode.clone();
        let make_ev = |id: &str, ty: &str, ts: u64| {
            serde_json::json!({
                "event_id": id,
                "type": ty,
                "sender": "@alice:localhost",
                "origin_server_ts": ts,
                "content": {},
            })
        };

        let server = fake::Server::answering(
            serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
            Box::new(move |request| {
                if request.method == "GET" && request.path.contains("/timestamp_to_event") {
                    return Some(fake::Reply::Status(
                        404,
                        serde_json::json!({ "errcode": "M_UNRECOGNIZED", "error": "unsupported" })
                            .to_string(),
                    ));
                }
                if request.method != "GET" || !request.path.contains("/messages") {
                    return None;
                }
                let m = mode_srv.load(Ordering::Relaxed);
                let from_q = request
                    .query
                    .split('&')
                    .find_map(|p| p.strip_prefix("from="))
                    .unwrap_or("");
                match m {
                    // Mode 0: multi-page plain messages (page 1 -> t2, page 2 -> msg_earliest + old).
                    0 => {
                        if from_q.is_empty() {
                            Some(fake::Reply::Json(
                                serde_json::json!({
                                    "start": "s0",
                                    "end": "p2",
                                    "chunk": [make_ev("$msg_new:localhost", "m.room.message", 3000)],
                                })
                                .to_string(),
                            ))
                        } else {
                            Some(fake::Reply::Json(
                                serde_json::json!({
                                    "start": "p2",
                                    "end": "p3",
                                    "chunk": [
                                        make_ev("$msg_early:localhost", "m.room.message", 2000),
                                        make_ev("$state_in_range:localhost", "m.room.name", 1900),
                                        make_ev("$before:localhost", "m.room.message", 1000),
                                    ],
                                })
                                .to_string(),
                            ))
                        }
                    }
                    // Mode 1: encrypted event is recognized as message-like.
                    1 => Some(fake::Reply::Json(
                        serde_json::json!({
                            "start": "s0",
                            "end": "p2",
                            "chunk": [
                                make_ev("$enc_target:localhost", "m.room.encrypted", 5000),
                                make_ev("$enc_old:localhost", "m.room.encrypted", 1000),
                            ],
                        })
                        .to_string(),
                    )),
                    // Mode 2: start-of-room reached (`end: null`) with events >= ts_ms -> earliest.
                    2 => Some(fake::Reply::Json(
                        serde_json::json!({
                            "start": "s0",
                            "end": serde_json::Value::Null,
                            "chunk": [
                                make_ev("$latest:localhost", "m.room.message", 8000),
                                make_ev("$first_msg:localhost", "m.room.message", 6000),
                                make_ev("$create:localhost", "m.room.create", 5500),
                            ],
                        })
                        .to_string(),
                    )),
                    // Mode 3: exceeds MAX_DATE_FALLBACK_PAGES without crossing ts_ms -> Unsupported.
                    3 => {
                        let next = from_q.parse::<usize>().unwrap_or(0) + 1;
                        Some(fake::Reply::Json(
                            serde_json::json!({
                                "start": from_q,
                                "end": next.to_string(),
                                "chunk": [make_ev(&format!("$p{next}:localhost"), "m.room.message", 9000)],
                            })
                            .to_string(),
                        ))
                    }
                    // Mode 4: /messages HTTP 4xx error -> Failed (avoids 5xx backoff retries).
                    _ => Some(fake::Reply::Status(
                        403,
                        serde_json::json!({ "errcode": "M_FORBIDDEN", "error": "forbidden" })
                            .to_string(),
                    )),
                }
            }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) =
            live_timelines_of(client.clone(), &LeftRooms::default());

        async fn run_case(
            timelines: &mut super::Timelines,
            events: &mut crate::matrix::MatrixEventRx,
            req: u64,
            ts_ms: u64,
        ) -> std::result::Result<String, DateJumpError> {
            timelines
                .handle(MatrixCmd::EventByTimestamp {
                    request: req,
                    room_id: ROOM.to_owned(),
                    ts_ms,
                })
                .await;
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Some(MatrixEvent::DateEvent {
                        request,
                        room_id,
                        result,
                    }) = events.recv().await
                        && request == req
                        && room_id == ROOM
                    {
                        break result;
                    }
                }
            })
            .await
            .expect("timed out waiting for DateEvent")
        }

        // 1. Multi-page backward search finds earliest message-like event >= 1500 (prefers
        //    m.room.message over state event m.room.name at 1900).
        mode.store(0, Ordering::Relaxed);
        assert_eq!(
            run_case(&mut timelines, &mut events, 1, 1500).await,
            Ok("$msg_early:localhost".to_owned())
        );

        // 2. Future timestamp returns NotFound immediately on page 1.
        assert_eq!(
            run_case(&mut timelines, &mut events, 2, 999_999).await,
            Err(DateJumpError::NotFound)
        );

        // 3. Encrypted m.room.encrypted event matches.
        mode.store(1, Ordering::Relaxed);
        assert_eq!(
            run_case(&mut timelines, &mut events, 3, 4000).await,
            Ok("$enc_target:localhost".to_owned())
        );

        // 4. Start-of-room (`end: null`) returns earliest message-like event.
        mode.store(2, Ordering::Relaxed);
        assert_eq!(
            run_case(&mut timelines, &mut events, 4, 5000).await,
            Ok("$first_msg:localhost".to_owned())
        );

        // 5. Exceeding page cap returns Unsupported.
        mode.store(3, Ordering::Relaxed);
        assert_eq!(
            run_case(&mut timelines, &mut events, 5, 1000).await,
            Err(DateJumpError::Unsupported)
        );

        // 6. /messages server failure returns Failed.
        mode.store(4, Ordering::Relaxed);
        assert_eq!(
            run_case(&mut timelines, &mut events, 6, 1000).await,
            Err(DateJumpError::Failed)
        );
    }

    #[test]
    fn friendly_jump_message_recognises_ignored_sender_over_404() {
        use super::friendly_jump_message;

        // Tuwunel 2.x wraps `M_SENDER_IGNORED` inside an HTTP 404 response.
        assert_eq!(
            friendly_jump_message(
                "404 Not Found: {\"errcode\":\"M_SENDER_IGNORED\",\"error\":\"You have ignored the user that sent this event\"}"
            ),
            "That message is from an ignored user."
        );
        // Continuwuity MSC4406 wording (26.9).
        assert_eq!(
            friendly_jump_message("M_UNKNOWN: You have ignored this sender"),
            "That message is from an ignored user."
        );
        // Continuwuity 26.11: a plain 404 M_NOT_FOUND, the reason only in the words.
        assert_eq!(
            friendly_jump_message(
                "the server returned an error: [404 / M_NOT_FOUND] You have ignored the sender of this event."
            ),
            "That message is from an ignored user."
        );
        assert_eq!(
            friendly_jump_message("404 Not Found: M_NOT_FOUND"),
            "Message could not be found."
        );
        assert_eq!(
            friendly_jump_message("403 Forbidden: M_FORBIDDEN"),
            "You do not have permission to view that message."
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn reaction_senders_and_event_by_timestamp_against_server() {
        use std::panic::AssertUnwindSafe;

        use futures::FutureExt;

        use crate::matrix::manage::tests::{ServerWorker, test_server_and_accounts};
        use crate::matrix::manage::{ManageCmd, ManageEvent};
        use crate::model::ItemRef;

        let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
        let mut alice = ServerWorker::login("extras-alice", &hs, &alice_user, &alice_pass).await;
        let mut bob = ServerWorker::login("extras-bob", &hs, &bob_user, &bob_pass).await;
        let mut cleanup_rooms = Vec::new();
        let mut bob_cleanup_rooms = Vec::new();

        let outcome = AssertUnwindSafe(async {
            let tag = std::process::id();
            alice.manage(ManageCmd::Create {
                request: 1,
                name: format!("matrix-rat extras {tag}"),
                topic: None,
                alias: None,
                encrypted: false,
            });
            let room_id = loop {
                if let MatrixEvent::Manage(ManageEvent::Opened { result, .. }) =
                    tokio::time::timeout(Duration::from_secs(30), alice.events.recv())
                        .await
                        .expect("timed out waiting for room creation")
                        .expect("alice worker stopped")
                {
                    break result.expect("room creation failed");
                }
            };
            cleanup_rooms.push(room_id.clone());

            alice.manage(ManageCmd::Invite {
                request: 1,
                room_id: room_id.clone(),
                user_id: bob.user_id.clone(),
                share: true,
                despite: None,
            });
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Manage(ManageEvent::Invited { .. })) =
                        alice.events.recv().await
                    {
                        break;
                    }
                }
            })
            .await
            .expect("timed out waiting for invite");

            // Bob waits for the invite, joins, and opens the room.
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Rooms(rooms)) = bob.events.recv().await
                        && rooms.iter().any(|r| r.id == room_id)
                    {
                        break;
                    }
                }
            })
            .await
            .expect("timed out waiting for invite on bob");

            bob.handle.send(MatrixCmd::Join {
                room_id: room_id.clone(),
            });
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Rooms(rooms)) = bob.events.recv().await
                        && rooms.iter().any(|r| {
                            r.id == room_id && r.category == super::super::RoomCategory::Room
                        })
                    {
                        break;
                    }
                }
            })
            .await
            .expect("timed out waiting for bob to join");
            bob_cleanup_rooms.push(room_id.clone());

            alice.handle.send(MatrixCmd::OpenRoom {
                room_id: room_id.clone(),
                generation: 1,
            });
            bob.handle.send(MatrixCmd::OpenRoom {
                room_id: room_id.clone(),
                generation: 1,
            });

            // Alice sends a message.
            let body = format!("extras test message {tag}");
            alice.handle.send(MatrixCmd::Send {
                send: 0,
                room_id: room_id.clone(),
                message: crate::format::Outgoing::Text {
                    plain: body.clone(),
                    html: None,
                    mentions: Default::default(),
                },
                reply_to: None,
            });

            let target_item = tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Timeline {
                        room_id: rid,
                        messages,
                        ..
                    }) = alice.events.recv().await
                        && rid == room_id
                        && let Some(msg) = messages.iter().find(|m| m.body == body)
                        && let Some(ItemRef::Event(id)) = &msg.item
                    {
                        break ItemRef::Event(id.clone());
                    }
                }
            })
            .await
            .expect("timed out waiting for alice message");

            // Wait for Bob to see the message too, then both react with 👍.
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Timeline {
                        room_id: rid,
                        messages,
                        ..
                    }) = bob.events.recv().await
                        && rid == room_id
                        && messages
                            .iter()
                            .any(|m| m.body == body && matches!(m.item, Some(ItemRef::Event(_))))
                    {
                        break;
                    }
                }
            })
            .await
            .expect("timed out waiting for bob to see message");

            alice.handle.send(MatrixCmd::ToggleReaction {
                room_id: room_id.clone(),
                item: target_item.clone(),
                key: "👍".into(),
                shortcode: None,
            });
            bob.handle.send(MatrixCmd::ToggleReaction {
                room_id: room_id.clone(),
                item: target_item.clone(),
                key: "👍".into(),
                shortcode: None,
            });

            // Wait until Alice's timeline shows count == 2 for 👍.
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Timeline {
                        room_id: rid,
                        messages,
                        ..
                    }) = alice.events.recv().await
                        && rid == room_id
                        && messages.iter().any(|m| {
                            m.item.as_ref() == Some(&target_item)
                                && m.reactions.iter().any(|r| r.key == "👍" && r.count == 2)
                        })
                    {
                        break;
                    }
                }
            })
            .await
            .expect("timed out waiting for both reactions");

            // FetchSource must return EventSource.reactions naming both Alice and Bob.
            alice.handle.send(MatrixCmd::FetchSource {
                request: 77,
                room_id: room_id.clone(),
                item: target_item.clone(),
            });
            let src = tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    if let Some(MatrixEvent::Source {
                        request: 77,
                        result,
                    }) = alice.events.recv().await
                    {
                        break result.expect("FetchSource failed");
                    }
                }
            })
            .await
            .expect("timed out waiting for FetchSource");
            let thumbs = src
                .reactions
                .iter()
                .find(|r| r.key == "👍")
                .expect("expected 👍 reaction senders");
            assert_eq!(thumbs.more, 0);
            assert_eq!(thumbs.senders.len(), 2, "{:?}", thumbs.senders);
            assert!(
                thumbs.senders.iter().any(|s| s
                    .to_ascii_lowercase()
                    .contains(&alice_user.to_ascii_lowercase())),
                "alice missing from {:?}",
                thumbs.senders
            );
            assert!(
                thumbs.senders.iter().any(|s| s
                    .to_ascii_lowercase()
                    .contains(&bob_user.to_ascii_lowercase())),
                "bob missing from {:?}",
                thumbs.senders
            );

            // EventByTimestamp for today's local midnight returns an event ID in the room
            // (or Err(Failed) on servers like Continuwuity 26.9.4 that omit Matrix 1.6 v1.6
            // `timestamp_to_event` and answer 404 M_UNRECOGNIZED).
            let today = crate::time::Zone::Local.now().date();
            let today_ms = crate::time::Zone::Local
                .earliest(today.to_datetime(jiff::civil::Time::midnight()))
                .unwrap()
                .as_millisecond() as u64;
            alice.handle.send(MatrixCmd::EventByTimestamp {
                request: 88,
                room_id: room_id.clone(),
                ts_ms: today_ms,
            });
            let today_res = tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    if let Some(MatrixEvent::DateEvent {
                        request: 88,
                        room_id: rid,
                        result,
                    }) = alice.events.recv().await
                        && rid == room_id
                    {
                        break result;
                    }
                }
            })
            .await
            .expect("timed out waiting for EventByTimestamp today");

            // Far-future timestamp (year 2099) returns Err(NotFound) when supported,
            // or Err(Failed) when the server does not implement the endpoint.
            let future_ms = 4_070_908_800_000u64; // 2099-01-01T00:00:00Z
            alice.handle.send(MatrixCmd::EventByTimestamp {
                request: 89,
                room_id: room_id.clone(),
                ts_ms: future_ms,
            });
            let future_res = tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    if let Some(MatrixEvent::DateEvent {
                        request: 89,
                        room_id: rid,
                        result,
                    }) = alice.events.recv().await
                        && rid == room_id
                    {
                        break result;
                    }
                }
            })
            .await
            .expect("timed out waiting for EventByTimestamp future");

            let found_event = today_res.expect(
                "EventByTimestamp for today must succeed (via endpoint or /messages fallback)",
            );
            assert!(found_event.starts_with('$'), "{found_event}");
            assert_eq!(future_res, Err(super::super::DateJumpError::NotFound));
        })
        .catch_unwind()
        .await;

        alice.cleanup(&cleanup_rooms).await;
        bob.cleanup(&bob_cleanup_rooms).await;
        if let Err(payload) = outcome {
            std::panic::resume_unwind(payload);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn duplicate_reaction_race_against_server() {
        use std::panic::AssertUnwindSafe;

        use futures::FutureExt;
        use matrix_sdk::Client;
        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoomRequest;
        use matrix_sdk::ruma::events::reaction::ReactionEventContent;
        use matrix_sdk::ruma::events::relation::Annotation;
        use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

        use crate::matrix::manage::tests::test_server_and_accounts;
        use crate::model::{ItemRef, SendState};

        let (hs, alice_user, alice_pass, _, _) = test_server_and_accounts();
        let make_client = |label: &str| {
            let hs = hs.clone();
            let user = alice_user.clone();
            let pass = alice_pass.clone();
            let label = label.to_owned();
            async move {
                let client = Client::builder()
                    .homeserver_url(&hs)
                    .build()
                    .await
                    .expect("build client");
                client
                    .matrix_auth()
                    .login_username(&user, &pass)
                    .initial_device_display_name(&label)
                    .send()
                    .await
                    .expect("login alice");
                client
            }
        };

        let alice1 = make_client("dup-rxn-alice1").await;
        let alice2 = make_client("dup-rxn-alice2").await;
        let mut created_room: Option<matrix_sdk::ruma::OwnedRoomId> = None;

        let outcome = AssertUnwindSafe(async {
            let mut req = CreateRoomRequest::new();
            req.name = Some(format!("matrix-rat dup-rxn {}", std::process::id()));
            let room1 = alice1.create_room(req).await.expect("create room");
            let room_id = room1.room_id().to_owned();
            created_room = Some(room_id.clone());

            let msg_ev = room1
                .send(RoomMessageEventContent::text_plain("race target"))
                .await
                .expect("alice1 send message")
                .response
                .event_id;

            // alice2 syncs once to see the message BEFORE alice1 reacts.
            let mut sync_token = alice2
                .sync_once(SyncSettings::default())
                .await
                .expect("alice2 initial sync")
                .next_batch;

            let (mut timelines, mut events, _watches) =
                live_timelines_of(alice2.clone(), &crate::matrix::left::LeftRooms::default());
            timelines
                .handle(MatrixCmd::OpenRoom {
                    room_id: room_id.to_string(),
                    generation: 1,
                })
                .await;

            // Wait for alice2's timeline to show "race target".
            let mut latest_messages = Vec::new();
            tokio::time::timeout(Duration::from_secs(15), async {
                loop {
                    if let Some(MatrixEvent::Timeline {
                        room_id: rid,
                        messages,
                        ..
                    }) = events.recv().await
                        && rid == room_id.as_str()
                    {
                        let found = messages
                            .iter()
                            .any(|m| m.item == Some(ItemRef::Event(msg_ev.to_string())));
                        latest_messages = messages;
                        if found {
                            break;
                        }
                    }
                }
            })
            .await
            .expect("alice2 sees race target");

            // Device 1 reacts 👍 on the server. Device 2 has NOT synced yet.
            room1
                .send(ReactionEventContent::new(Annotation::new(
                    msg_ev.clone(),
                    "👍".to_owned(),
                )))
                .await
                .expect("alice1 send 👍");

            // Device 2 races to react 👍 locally before seeing Device 1's reaction.
            timelines
                .handle(MatrixCmd::ToggleReaction {
                    room_id: room_id.to_string(),
                    item: ItemRef::Event(msg_ev.to_string()),
                    key: "👍".to_owned(),
                    shortcode: None,
                })
                .await;

            // Drain events briefly so Device 2's send queue hits the server (Tuwunel replies
            // 400 M_DUPLICATE_ANNOTATION and matrix-sdk cancels the local echo quietly;
            // Continuwuity accepts the duplicate). Either way, no failed chip or toast appears
            // and the room's send queue stays enabled.
            let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
            while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, events.recv()).await {
                match ev {
                    MatrixEvent::Timeline {
                        room_id: rid,
                        messages,
                        ..
                    } if rid == room_id.as_str() => {
                        latest_messages = messages;
                    }
                    MatrixEvent::ActionFailed(msg) => {
                        panic!("unexpected ActionFailed during duplicate reaction race: {msg}");
                    }
                    _ => {}
                }
            }
            let room2 = alice2.get_room(&room_id).expect("room2");
            assert!(
                room2.send_queue().is_enabled(),
                "send queue must stay enabled after duplicate reaction"
            );
            let phase1_msg = latest_messages
                .iter()
                .find(|m| m.item == Some(ItemRef::Event(msg_ev.to_string())))
                .expect("target message in phase 1");
            assert!(
                !phase1_msg.failed_any() && phase1_msg.reactions.iter().all(|r| !r.failed),
                "duplicate reaction must not leave a failed chip: {:?}",
                phase1_msg.reactions
            );

            // Phase 2: alice2 syncs and receives Device 1's remote 👍 reaction.
            sync_token = alice2
                .sync_once(SyncSettings::default().token(sync_token))
                .await
                .expect("alice2 sync 2")
                .next_batch;
            let deadline2 = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                let ready = latest_messages.iter().any(|m| {
                    m.item == Some(ItemRef::Event(msg_ev.to_string()))
                        && m.reactions
                            .iter()
                            .any(|r| r.key == "👍" && r.count == 1 && r.own && !r.failed)
                });
                if ready {
                    break;
                }
                match tokio::time::timeout_at(deadline2, events.recv()).await {
                    Ok(Some(MatrixEvent::Timeline {
                        room_id: rid,
                        messages,
                        ..
                    })) if rid == room_id.as_str() => {
                        latest_messages = messages;
                    }
                    Ok(Some(MatrixEvent::ActionFailed(msg))) => {
                        panic!("unexpected ActionFailed after sync: {msg}");
                    }
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => panic!(
                        "timed out waiting for synced 👍 reaction: {:?}",
                        latest_messages
                            .iter()
                            .find(|m| m.item == Some(ItemRef::Event(msg_ev.to_string())))
                            .map(|m| &m.reactions)
                    ),
                }
            }
            let phase2_msg = latest_messages
                .iter()
                .find(|m| m.item == Some(ItemRef::Event(msg_ev.to_string())))
                .expect("target message in phase 2");
            assert!(!phase2_msg.failed_any());
            assert!(room2.send_queue().is_enabled());

            // Phase 3: alice2 sends a follow-up message; the send queue must not be wedged.
            timelines
                .handle(MatrixCmd::Send {
                    send: 0,
                    room_id: room_id.to_string(),
                    message: crate::format::Outgoing::Text {
                        plain: "after dup reaction".to_owned(),
                        html: None,
                        mentions: Default::default(),
                    },
                    reply_to: None,
                })
                .await;
            let mut sent_ok = false;
            for _ in 0..10 {
                let _ = alice2
                    .sync_once(SyncSettings::default().token(sync_token.clone()))
                    .await
                    .map(|res| sync_token = res.next_batch);
                let step_end = tokio::time::Instant::now() + Duration::from_millis(500);
                while let Ok(Some(ev)) = tokio::time::timeout_at(step_end, events.recv()).await {
                    if let MatrixEvent::Timeline {
                        room_id: rid,
                        messages,
                        ..
                    } = ev
                        && rid == room_id.as_str()
                    {
                        latest_messages = messages;
                    }
                }
                if latest_messages.iter().any(|m| {
                    m.body == "after dup reaction" && m.state == SendState::Sent && !m.held
                }) {
                    sent_ok = true;
                    break;
                }
            }
            let followup = latest_messages
                .iter()
                .find(|m| m.body == "after dup reaction");
            let phase3_target = latest_messages
                .iter()
                .find(|m| m.item == Some(ItemRef::Event(msg_ev.to_string())));
            assert!(
                sent_ok,
                "follow-up message was blocked by duplicate reaction: followup={:?} target={:?}",
                followup.map(|m| (m.state, m.held)),
                phase3_target.map(|m| &m.reactions),
            );
            assert!(
                phase3_target.is_some_and(|m| !m.failed_any()
                    && m.reactions
                        .iter()
                        .any(|r| r.key == "👍" && r.count == 1 && r.own && !r.failed)),
                "unexpected final target reactions: {:?}",
                phase3_target.map(|m| &m.reactions),
            );
        })
        .catch_unwind()
        .await;

        if let Some(rid) = created_room
            && let Some(r) = alice1.get_room(&rid)
        {
            let _ = r.leave().await;
        }
        let _ = alice1.matrix_auth().logout().await;
        let _ = alice2.matrix_auth().logout().await;
        if let Err(payload) = outcome {
            std::panic::resume_unwind(payload);
        }
    }

    #[test]
    fn outgoing_notice_builds_m_notice_plain_and_html() {
        use matrix_sdk::ruma::events::room::message::MessageType;

        let plain = super::content(&crate::format::parse("/notice server ok")).unwrap();
        assert!(
            matches!(plain.msgtype, MessageType::Notice(ref n) if n.body == "server ok" && n.formatted.is_none()),
            "{plain:?}"
        );
        let html = super::content(&crate::format::parse("/notice **deploy** done")).unwrap();
        assert!(
            matches!(
                html.msgtype,
                MessageType::Notice(ref n)
                    if n.body == "**deploy** done"
                        && n.formatted.as_ref().is_some_and(|f| f.body.contains("<strong>deploy</strong>"))
            ),
            "{html:?}"
        );
    }

    #[tokio::test]
    async fn edit_history_task_survives_list_threads_and_aborts_on_new_lookup_or_stop() {
        use crate::matrix::MatrixCmd;
        use crate::matrix::left::{LeftRooms, testing::Server};
        use crate::model::ItemRef;
        use matrix_sdk::ruma::room_id;

        let room = room_id!("!open:localhost");
        let client = Server {
            joined: vec![room.as_str()],
            ..Server::default()
        }
        .client()
        .await;
        let left = LeftRooms::default();
        let (mut timelines, _events) = timelines_of(client, &left);

        // 1. Listing threads must NOT abort a running edit-history lookup.
        let running = crate::rt::spawn(std::future::pending::<()>());
        let running_handle = running.abort_handle();
        timelines.edit_history = Some(running);
        timelines.list_threads(room.to_string(), None, false, 1);
        tokio::task::yield_now().await;
        assert!(
            !running_handle.is_finished(),
            "list_threads must leave an in-flight edit_history lookup running"
        );

        // 2. Starting a new FetchEditHistory aborts the earlier lookup.
        timelines
            .handle(MatrixCmd::FetchEditHistory {
                request: 2,
                room_id: room.to_string(),
                item: ItemRef::Event("$ev:localhost".into()),
            })
            .await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while !running_handle.is_finished() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("new FetchEditHistory aborts the previous lookup");

        // 3. stop() aborts any running edit-history lookup.
        let running2 = crate::rt::spawn(std::future::pending::<()>());
        let running2_handle = running2.abort_handle();
        timelines.edit_history = Some(running2);
        timelines.stop().await;
        assert!(timelines.edit_history.is_none());
        tokio::time::timeout(Duration::from_secs(5), async {
            while !running2_handle.is_finished() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("stop() aborts a running edit_history lookup");
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn edit_history_returns_four_versions_newest_first_and_ignores_other_sender_replace() {
        use std::panic::AssertUnwindSafe;

        use futures::FutureExt;
        use matrix_sdk::Client;
        use matrix_sdk::config::SyncSettings;

        use crate::matrix::manage::tests::{ServerWorker, test_server_and_accounts};
        use crate::matrix::manage::{ManageCmd, ManageEvent};
        use crate::model::ItemRef;

        let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
        let mut alice = ServerWorker::login("edithist-alice", &hs, &alice_user, &alice_pass).await;
        let bob = Client::builder()
            .homeserver_url(&hs)
            .build()
            .await
            .expect("build bob client");
        bob.matrix_auth()
            .login_username(&bob_user, &bob_pass)
            .initial_device_display_name("edithist-bob")
            .send()
            .await
            .expect("login bob");
        let bob_user_id = bob.user_id().expect("bob user_id").to_string();

        let mut cleanup_rooms = Vec::new();
        let mut bob_joined_room: Option<matrix_sdk::ruma::OwnedRoomId> = None;

        let outcome = AssertUnwindSafe(async {
            let tag = std::process::id();
            alice.manage(ManageCmd::Create {
                request: 1,
                name: format!("matrix-rat edit-history {tag}"),
                topic: None,
                alias: None,
                encrypted: true,
            });
            let room_id = loop {
                if let MatrixEvent::Manage(ManageEvent::Opened { result, .. }) =
                    tokio::time::timeout(Duration::from_secs(30), alice.events.recv())
                        .await
                        .expect("timed out waiting for room creation")
                        .expect("alice worker stopped")
                {
                    break result.expect("room creation failed");
                }
            };
            cleanup_rooms.push(room_id.clone());

            alice.manage(ManageCmd::Invite {
                request: 1,
                room_id: room_id.clone(),
                user_id: bob_user_id.clone(),
                share: true,
                despite: None,
            });
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Manage(ManageEvent::Invited { .. })) =
                        alice.events.recv().await
                    {
                        break;
                    }
                }
            })
            .await
            .expect("timed out waiting for invite");

            // Bob syncs and joins the encrypted room.
            let parsed_room_id: matrix_sdk::ruma::OwnedRoomId =
                room_id.as_str().try_into().expect("valid room id");
            let mut bob_sync = bob
                .sync_once(SyncSettings::default())
                .await
                .expect("bob initial sync")
                .next_batch;
            let bob_room = loop {
                if let Some(r) = bob.get_room(&parsed_room_id) {
                    break r;
                }
                bob_sync = bob
                    .sync_once(SyncSettings::default().token(bob_sync))
                    .await
                    .expect("bob wait invite sync")
                    .next_batch;
            };
            bob_room.join().await.expect("bob join room");
            bob_joined_room = Some(parsed_room_id.clone());
            let _ = bob
                .sync_once(SyncSettings::default().token(bob_sync))
                .await
                .expect("bob post-join sync");

            alice.handle.send(MatrixCmd::OpenRoom {
                room_id: room_id.clone(),
                generation: 1,
            });

            // Alice sends the original message and edits it three times.
            let orig_body = format!("v0 original {tag}");
            alice.handle.send(MatrixCmd::Send {
                send: 0,
                room_id: room_id.clone(),
                message: crate::format::Outgoing::Text {
                    plain: orig_body.clone(),
                    html: None,
                    mentions: Default::default(),
                },
                reply_to: None,
            });
            let (orig_item, orig_event_id) = tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Timeline {
                        room_id: rid,
                        messages,
                        ..
                    }) = alice.events.recv().await
                        && rid == room_id
                        && let Some(msg) = messages.iter().find(|m| m.body == orig_body)
                        && let Some(ItemRef::Event(id)) = &msg.item
                    {
                        break (ItemRef::Event(id.clone()), id.clone());
                    }
                }
            })
            .await
            .expect("timed out waiting for alice original message");

            let revisions = [
                format!("v1 first edit {tag}"),
                format!("v2 second edit {tag}"),
                format!("v3 third edit {tag}"),
            ];
            for rev in &revisions {
                // Ensure distinct server timestamps across edits even on fast local servers.
                tokio::time::sleep(Duration::from_millis(20)).await;
                alice.handle.send(MatrixCmd::Edit {
                    room_id: room_id.clone(),
                    item: orig_item.clone(),
                    message: crate::format::Outgoing::Text {
                        plain: rev.clone(),
                        html: None,
                        mentions: Default::default(),
                    },
                });
                tokio::time::timeout(Duration::from_secs(30), async {
                    loop {
                        if let Some(MatrixEvent::Timeline {
                            room_id: rid,
                            messages,
                            ..
                        }) = alice.events.recv().await
                            && rid == room_id
                            && messages.iter().any(|m| {
                                m.item.as_ref() == Some(&orig_item) && m.body == *rev && m.edited
                            })
                        {
                            break;
                        }
                    }
                })
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for edit {rev}"));
            }

            // Bob sends a forged m.replace targeting Alice's event in the same encrypted room.
            tokio::time::sleep(Duration::from_millis(20)).await;
            let bob_joined = bob.get_room(&parsed_room_id).expect("bob room after join");
            bob_joined
                .send_raw(
                    "m.room.message",
                    serde_json::json!({
                        "msgtype": "m.text",
                        "body": "* forged by bob",
                        "m.new_content": {
                            "msgtype": "m.text",
                            "body": "forged by bob"
                        },
                        "m.relates_to": {
                            "rel_type": "m.replace",
                            "event_id": orig_event_id
                        }
                    }),
                )
                .await
                .expect("bob forged m.replace send_raw");
            // Give the homeserver a moment to index Bob's relation before Alice queries /relations.
            tokio::time::sleep(Duration::from_millis(200)).await;

            alice.handle.send(MatrixCmd::FetchEditHistory {
                request: 91,
                room_id: room_id.clone(),
                item: orig_item.clone(),
            });
            let history = tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    if let Some(MatrixEvent::EditHistory {
                        request: 91,
                        result,
                    }) = alice.events.recv().await
                    {
                        break result.expect("FetchEditHistory failed");
                    }
                }
            })
            .await
            .expect("timed out waiting for FetchEditHistory");

            let bodies: Vec<&str> = history.versions.iter().map(|v| v.body.as_str()).collect();
            assert_eq!(
                bodies,
                vec![
                    revisions[2].as_str(),
                    revisions[1].as_str(),
                    revisions[0].as_str(),
                    orig_body.as_str(),
                ],
                "expected 4 versions newest first without Bob's forged edit: {bodies:?}"
            );
            assert!(!history.versions[0].original);
            assert!(!history.versions[1].original);
            assert!(!history.versions[2].original);
            assert!(history.versions[3].original);
            assert!(
                history
                    .versions
                    .iter()
                    .all(|v| v.timestamp.is_some() && !v.undecryptable),
                "all decrypted versions should carry timestamps"
            );
            assert!(
                history.stopped.is_none(),
                "unexpected stop: {:?}",
                history.stopped
            );
        })
        .catch_unwind()
        .await;

        if let Some(rid) = bob_joined_room
            && let Some(r) = bob.get_room(&rid)
        {
            let _ = r.leave().await;
        }
        let _ = bob.matrix_auth().logout().await;
        alice.cleanup(&cleanup_rooms).await;
        if let Err(payload) = outcome {
            std::panic::resume_unwind(payload);
        }
    }

    #[test]
    fn timeline_cache_limits_are_tighter_on_browser_than_native() {
        assert_eq!(
            super::timeline_cache_limits(true),
            (3, Duration::from_secs(5 * 60))
        );
        assert_eq!(
            super::timeline_cache_limits(false),
            (6, Duration::from_secs(20 * 60))
        );
        #[cfg(not(target_family = "wasm"))]
        {
            assert_eq!(super::KEEP_TIMELINES, 6);
            assert_eq!(super::IDLE_TIMELINE, Duration::from_secs(20 * 60));
        }
    }

    /// Discriminates `L-1` / `R3-9` (`rooms.rs:1478`): `MatrixCmd::ForwardMessage` passes
    /// `self.media.budget_handle()` into `moderation::forward_message`, so a cross-boundary
    /// media forward waits on the shared `ByteBudget` until released and then succeeds.
    #[tokio::test(flavor = "multi_thread")]
    async fn forward_message_command_hands_media_budget_handle_to_moderation() {
        use std::io::Read as _;
        use std::sync::Arc;

        use matrix_sdk::authentication::matrix::MatrixSession;
        use matrix_sdk::ruma::events::room::EncryptedFile;
        use matrix_sdk::{AuthSession, Client, SessionMeta, SessionTokens};
        use matrix_sdk_base::crypto::AttachmentEncryptor;
        use serde_json::json;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        use crate::matrix::left::LeftRooms;

        let plain = b"forwarded-via-timelines".to_vec();
        let mut cursor = std::io::Cursor::new(plain.clone());
        let mut encryptor = AttachmentEncryptor::new(&mut cursor);
        let mut ciphertext = Vec::new();
        encryptor.read_to_end(&mut ciphertext).unwrap();
        let keys = encryptor.finish();
        let enc_file = EncryptedFile::new(
            "mxc://localhost/enc-fwd".into(),
            keys.encryption_info,
            keys.hashes,
        );
        let enc_file_json = serde_json::to_value(&enc_file).unwrap();
        let event_json = json!({
            "type": "m.room.message",
            "event_id": "$src1:localhost",
            "room_id": "!src:localhost",
            "sender": "@alice:localhost",
            "origin_server_ts": 1_700_000_000_000u64,
            "content": {
                "msgtype": "m.file",
                "body": "note.bin",
                "filename": "note.bin",
                "file": enc_file_json,
                "info": { "mimetype": "application/octet-stream", "size": plain.len() }
            }
        });

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ct = Arc::new(ciphertext);
        let ev = Arc::new(event_json);
        let state_checked = Arc::new(tokio::sync::Notify::new());
        let enc_hit = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let enc_hit_notify = Arc::new(tokio::sync::Notify::new());
        let state_checked_srv = Arc::clone(&state_checked);
        let enc_hit_srv = Arc::clone(&enc_hit);
        let enc_hit_notify_srv = Arc::clone(&enc_hit_notify);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let ct = Arc::clone(&ct);
                let ev = Arc::clone(&ev);
                let state_checked = Arc::clone(&state_checked_srv);
                let enc_hit = Arc::clone(&enc_hit_srv);
                let enc_hit_notify = Arc::clone(&enc_hit_notify_srv);
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let head_end = loop {
                        match sock.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => {
                                req.extend_from_slice(&chunk[..n]);
                                if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                                    break at + 4;
                                }
                            }
                        }
                    };
                    let head = String::from_utf8_lossy(&req[..head_end]).into_owned();
                    let content_len: usize = head
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    let mut body_read = req.len() - head_end;
                    while body_read < content_len {
                        match sock.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => body_read += n,
                        }
                    }
                    let path = head.split(' ').nth(1).unwrap_or("");
                    let path_only = path.split('?').next().unwrap_or("");
                    let write_json = |val: serde_json::Value| -> Vec<u8> {
                        let s = val.to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{s}",
                            s.len()
                        )
                        .into_bytes()
                    };
                    let mut notify_state_checked = false;
                    if path_only.ends_with("/sync") {
                        let sync = json!({
                            "next_batch": "b1",
                            "rooms": {
                                "join": {
                                    "!src:localhost": { "state": { "events": [] }, "timeline": { "events": [] } },
                                    "!dst:localhost": { "state": { "events": [] }, "timeline": { "events": [] } }
                                }
                            }
                        });
                        let _ = sock.write_all(&write_json(sync)).await;
                    } else if path_only.ends_with("/versions") {
                        let _ = sock
                            .write_all(&write_json(json!({ "versions": ["v1.11"] })))
                            .await;
                    } else if path_only.ends_with("/config") {
                        let _ = sock
                            .write_all(&write_json(json!({ "m.upload.size": 500_000_000u64 })))
                            .await;
                    } else if path_only.contains("/event/") {
                        let _ = sock.write_all(&write_json((*ev).clone())).await;
                    } else if path_only.contains("/relations/") {
                        let _ = sock.write_all(&write_json(json!({ "chunk": [] }))).await;
                    } else if path_only.ends_with("/enc-fwd") {
                        enc_hit.store(true, std::sync::atomic::Ordering::SeqCst);
                        enc_hit_notify.notify_one();
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            ct.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(&ct).await;
                    } else if path_only.contains("/media/") && path_only.contains("/upload") {
                        let _ = sock
                            .write_all(&write_json(
                                json!({ "content_uri": "mxc://localhost/reup" }),
                            ))
                            .await;
                    } else if path_only.contains("/send/") {
                        let _ = sock
                            .write_all(&write_json(json!({ "event_id": "$dst1:localhost" })))
                            .await;
                    } else if path_only.contains("/state/m.room.encryption") {
                        let body = r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#;
                        let resp = format!(
                            "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                        notify_state_checked = true;
                    } else {
                        let _ = sock.write_all(&write_json(json!({}))).await;
                    }
                    let _ = sock.flush().await;
                    let _ = sock.shutdown().await;
                    if notify_state_checked {
                        state_checked.notify_one();
                    }
                });
            }
        });

        let client = Client::builder()
            .homeserver_url(format!("http://{addr}"))
            .build()
            .await
            .unwrap();
        client
            .restore_session(AuthSession::Matrix(MatrixSession {
                meta: SessionMeta {
                    user_id: "@alice:localhost".try_into().unwrap(),
                    device_id: "TEST".into(),
                },
                tokens: SessionTokens {
                    access_token: "tok".into(),
                    refresh_token: None,
                },
            }))
            .await
            .unwrap();
        client.sync_once(SyncSettings::default()).await.unwrap();

        let (event_tx, mut events) = crate::matrix::matrix_event_channel();
        let (_ignored_tx, ignored) = tokio::sync::watch::channel(super::IgnoredSet::default());
        let (_own_refresh_tx, own_refresh) = tokio::sync::watch::channel(0);
        let mut timelines = super::Timelines::new(
            client.clone(),
            event_tx.clone(),
            ignored,
            own_refresh,
            crate::matrix::people::OwnRoomNames::default(),
            LeftRooms::default(),
        );
        let budget = crate::matrix::media::ByteBudget::new(128);
        timelines.media =
            crate::matrix::media::Media::with_budget_for_test(client, event_tx, budget.clone());

        let exclusive = budget.acquire(250_000_000).await.unwrap();
        timelines
            .handle(MatrixCmd::Forward {
                from_room_id: "!src:localhost".to_owned(),
                to_room_id: "!dst:localhost".to_owned(),
                event_id: "$src1:localhost".to_owned(),
            })
            .await;

        async fn next_forward_result(
            rx: &mut crate::matrix::MatrixEventRx,
        ) -> (String, Result<(), String>) {
            loop {
                let ev = rx.recv().await.expect("event channel open");
                if let MatrixEvent::ForwardResult {
                    to_room_id, result, ..
                } = ev
                {
                    return (to_room_id, result);
                }
            }
        }

        // Wait until the forward task has completed `/event/`, `/relations/`, and
        // `/state/m.room.encryption` so we know it has reached the media download step.
        tokio::time::timeout(Duration::from_secs(5), state_checked.notified())
            .await
            .expect("forward must finish room encryption check before waiting on budget");
        if tokio::time::timeout(Duration::from_millis(100), enc_hit_notify.notified())
            .await
            .is_ok()
        {
            panic!("ForwardMessage fetched encrypted media while download budget was held");
        }
        assert!(
            !enc_hit.load(std::sync::atomic::Ordering::SeqCst),
            "encrypted media endpoint must not be hit while download budget is held"
        );
        drop(exclusive);

        let (to_room_id, result) =
            tokio::time::timeout(Duration::from_secs(5), next_forward_result(&mut events))
                .await
                .expect("ForwardResult timed out after releasing budget");
        assert!(
            enc_hit.load(std::sync::atomic::Ordering::SeqCst),
            "encrypted media endpoint must be hit once budget is released"
        );
        assert_eq!(to_room_id, "!dst:localhost");
        result.expect("forwarded message must succeed once budget is released");
    }
}
