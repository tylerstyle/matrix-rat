//! The timelines of the rooms: which are kept, how a room or a thread is opened and closed, and the
//! jump to a message. What is done in a room (sending, reactions, reading, polls, …) is in the files
//! of the folder `rooms/`.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use matrix_sdk::ruma::{EventId, RoomId};
use matrix_sdk::{Client, Room, SendOutsideWasm};
use matrix_sdk_ui::timeline::{
    MsgLikeKind, RoomExt, Timeline, TimelineEventFocusThreadMode, TimelineFocus,
    TimelineReadReceiptTracking,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{oneshot, watch};

use super::direct::Door;
use super::first_room::View;
use super::lanes::Lanes;
use super::outbox::Outbox;
use super::paging::Paging;
use super::safety::{IgnoredSet, is_ignored_in};
use super::{MatrixEvent, drafts, threads};
use crate::logsafe;
use crate::rt::{self, JoinHandle};
use crate::time::Instant;

mod as_written;
mod building;
mod commands;
mod forward_changes;
mod jump_to_date;
mod message_actions;
mod message_content;
mod older_messages;
mod polls;
mod sending;
pub(super) mod to_send;
mod to_show;
mod unread;

use forward_changes::{ForwardCtl, forward};
#[cfg(not(target_family = "wasm"))]
pub(super) use message_content::content;
use message_content::{content_without_relation, end_poll_fallback};
use older_messages::thread_needs_page;
use unread::UnreadFlags;
// (Only the tests name these here.)
#[cfg(test)]
use {
    super::paging::{self, PageError},
    building::{room_timeline, run_guarded_standalone_build},
    commands::{run_guarded_edit_history, run_guarded_list_threads},
    forward_changes::{
        DiffPinEvent, ForwardHooks, LIVE_PAGE_DIFF_WAIT, TIMELINE_SETTLE, TimelineDue,
        drain_ctl_on_exit, handle_forward_stream_event, next_diff_or_pin, run_forward_loop,
    },
    jump_to_date::{DateFallbackScan, is_timestamp_unsupported_http, run_guarded_date_lookup},
    message_content::{poll_start_block, sticker_content},
    older_messages::{
        PageEffectFence, forward_answer, paginate_back_with_fence, thread_page_needed,
    },
    to_show::{mark_held, prepare_messages},
};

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
}

/// Why nothing is sent in a room that was left, or that we are not in yet.
pub(super) const NOT_IN_THIS_ROOM: &str = "you are not in this room any more";

/// Whether the account is still joined to `room` (neither left/invited in the SDK nor
/// already marked left here while a stale sync catches up).
pub(super) fn is_joined(room: &Room, left: &super::left::LeftRooms) -> bool {
    room.state() == matrix_sdk::RoomState::Joined && !left.gone(room)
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
