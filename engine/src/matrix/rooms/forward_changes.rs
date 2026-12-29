//! Tells the app what changes in the timeline it shows. While a room, a thread or the view around
//! a message is open, one task ([`forward`]) follows the changes the SDK reports, gathers those
//! that come close together, and sends the list of messages as it is then. Answers that must not
//! overtake that list, such as the one to a page of older messages, go through the same task
//! ([`ForwardCtl`]).
//!
//! This has nothing to do with forwarding a message to another room: that is `forward_message` in
//! [`crate::matrix::moderation`]. How the messages themselves are made is in [`super::to_show`].

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures::{StreamExt, pin_mut};
use matrix_sdk::ruma::{OwnedEventId, OwnedUserId};
use matrix_sdk::{Room, SendOutsideWasm};
use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
use matrix_sdk_ui::timeline::{
    MsgLikeKind, Timeline, TimelineDetails, TimelineItem, TimelineItemContent,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::watch;

use super::older_messages::{PageEffectFence, first_event_id, page_back, start_loaded};
use super::to_show::prepare_messages;
use super::{DetachedForward, is_joined, polls, to_send};
use crate::logsafe;
use crate::matrix::safety::{IgnoredSet, is_ignored_in};
use crate::matrix::{DetachedTimeline, MatrixEvent, threads};
use crate::rt;
use crate::time::Instant;

/// Coalesce window for bursts of timeline diffs inside [`forward`] (20 ms; independent
/// of `RoomsDue`'s 30 ms room-list settle) so reconnect decryption waves or big
/// back-pages emit at most one snapshot per frame instead of queuing one full
/// `Vec<Message>` copy per diff.
pub(super) const TIMELINE_SETTLE: Duration = Duration::from_millis(20);

/// Upper bound on immediately ready diff batches drained per loop turn
/// (`wakers::next_now`).
const MAX_DRAIN_DIFF_BATCHES: usize = 1024;

/// Upper bound [`forward`] waits for `matrix-sdk-ui`'s async event-cache update task to
/// deliver a live back-page's diffs when `live_paginate_backwards` returned before the
/// diffs reached the timeline stream.
pub(super) const LIVE_PAGE_DIFF_WAIT: Duration = Duration::from_millis(250);

/// Upper bound on the off-startup initial `load_pinned_events` GET so a 502 reverse proxy
/// retrying for 15 minutes never holds pins or stalls pagination answers.
const INITIAL_PIN_LOAD_TIMEOUT: Duration = Duration::from_secs(10);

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

/// Coalescing timer and reset flags for timeline diffs inside [`forward`].
#[derive(Default)]
pub(super) struct TimelineDue {
    last_emit: Option<Instant>,
    pub(super) at: Option<Instant>,
    pub(super) saw_clear: bool,
    pub(super) had_start: bool,
}

impl TimelineDue {
    /// Notes newly applied diff batches at `now`. Returns `true` when the snapshot
    /// should go out immediately (idle for at least [`TIMELINE_SETTLE`]); otherwise
    /// schedules [`Self::at`] for the end of the current settle window.
    pub(super) fn note(&mut self, now: Instant, saw_clear: bool, had_start_before: bool) -> bool {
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

    pub(super) fn pending(&self) -> bool {
        self.at.is_some()
    }

    /// Consumes pending diff flags and records the emission timestamp `now`.
    pub(super) fn take_emitted(&mut self, now: Instant) -> (bool, bool) {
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

/// Control messages sent into the active [`forward`] task (pagination ordering, browser
/// refocus).
pub(super) enum ForwardCtl {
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
pub(super) fn deliver_after_forward_flush(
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
pub(super) enum ForwardDeadline {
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

pub(super) enum DiffPinEvent<T, P> {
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
pub(super) async fn next_diff_or_pin<T, S, P, PS>(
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
pub(super) struct ForwardStepOutcome<P> {
    flush_snapshot: Option<(bool, bool)>,
    emit_after: Vec<MatrixEvent>,
    pinned: Option<P>,
    exit: bool,
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_forward_stream_event<T, S, P>(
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
pub(super) trait ForwardHooks {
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
pub(super) fn drain_ctl_on_exit(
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
pub(super) async fn run_forward_loop<H, S, PS, LS, PinLoad, PinFut, I, R>(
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
    own_room_names: crate::matrix::people::OwnRoomNames,
    bridges: crate::matrix::bridge::BridgeStates,
    bridge: crate::matrix::bridge::RoomBridge,
    bridge_fetcher: Option<crate::matrix::bridge::BridgeFetcher>,
    seen_lag: u64,
    left: crate::matrix::left::LeftRooms,
    readers: crate::matrix::receipts::Names,
    dedup: crate::matrix::convert::EventDedup,
    reuse: crate::matrix::convert::Reuse,
    requests: crate::matrix::asked::Requests,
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
            names.push(crate::matrix::search::member_name(&self.room, user).await);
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
pub(super) async fn forward(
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
    own_room_names: crate::matrix::people::OwnRoomNames,
    bridges: crate::matrix::bridge::BridgeStates,
    bridge_fetcher: Option<crate::matrix::bridge::BridgeFetcher>,
    left: crate::matrix::left::LeftRooms,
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
        readers: crate::matrix::receipts::Names::default(),
        dedup: crate::matrix::convert::EventDedup::default(),
        reuse: crate::matrix::convert::Reuse::default(),
        requests: crate::matrix::asked::Requests::default(),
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
    crate::matrix::manage::emit_room_power(&events, &room).await;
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
mod tests;
