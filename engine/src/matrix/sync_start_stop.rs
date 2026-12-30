//! Starting and stopping the sync, the long request in which the server tells what is new. Every
//! start and stop of the worker goes through [`start_sync`] and [`stop_sync`], which know the traps of
//! the SDK's own; the others here are when that happens: a sync that has gone quiet, a paused page, a
//! session that ends or crashes. Those that take long run beside the session's loop
//! ([`SyncOpRunner`]).
//!
//! When a sync that failed is tried again is in `sync_retry.rs`, what its states mean in
//! `sync_state.rs`.

use std::time::Duration;

use matrix_sdk_ui::sync_service::{State, SyncService};

use super::outbox;
use crate::rt;

/// Only restart a `Running` sync on `NudgeSync` if no sync response landed for this long.
pub(super) const SYNC_NUDGE_STALE: Duration = Duration::from_secs(10);

/// The same for [`MatrixCmd::NudgeSyncAfterFocus`](crate::matrix::MatrixCmd::NudgeSyncAfterFocus):
/// longer than a long poll of a quiet account (30 s), so that switching windows does not stop a
/// sync that is fine.
pub(super) const SYNC_FOCUS_STALE: Duration = Duration::from_secs(40);

/// How long after a start the sync is stopped at the soonest (on the terminal), and how
/// often a stop that has not ended is told again to the room list's loop ([`stop_sync`]).
pub(super) const SYNC_STOP_AGAIN: Duration = Duration::from_millis(50);

/// A sync that runs and has had no answer of the server for this long has stalled, and
/// is started again: a long poll comes back within 30 s however quiet the
/// account, the room list's and the encryption's alike. Without this the bar said
/// "Synced" while nothing came: in the browser for good (nothing ends a request there),
/// natively for about three minutes (the SDK gives a sync request 60 s and three tries),
/// or twice the `retry_after` of a 429 (20 minutes for 600 s): a stall caps that wait.
pub const SYNC_STALL: Duration = Duration::from_secs(90);

pub(super) fn should_restart_running_sync(since_last_response: Duration, stale: Duration) -> bool {
    since_last_response >= stale
}

/// Ensures `SyncService::stop()` still runs if `run_session` exits early (`?`) or unwinds
/// on panic, so the SDK's background sliding-sync and encryption-sync tasks drop their
/// strong `Client` clones instead of remaining alive over SingleProcess SQLite stores.
pub(super) struct SyncStopGuard {
    sync: Option<std::sync::Arc<SyncService>>,
    started: SyncStarted,
}

impl SyncStopGuard {
    pub(super) fn new(sync: std::sync::Arc<SyncService>, started: SyncStarted) -> Self {
        Self {
            sync: Some(sync),
            started,
        }
    }

    pub(super) fn disarm(&mut self) {
        self.sync = None;
    }
}

impl Drop for SyncStopGuard {
    fn drop(&mut self) {
        let Some(sync) = self.sync.take() else {
            return;
        };
        let started = self.started.clone();
        #[cfg(not(target_family = "wasm"))]
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = rt::timeout(SYNC_STOP_TIMEOUT, stop_sync(&sync, &started)).await;
            });
        }
        #[cfg(target_family = "wasm")]
        rt::spawn(async move {
            let _ = rt::timeout(SYNC_STOP_TIMEOUT, stop_sync(&sync, &started)).await;
        });
    }
}

/// Timeout budgets for off-loop `SyncService` control operations (`A4-8`).
pub(super) const SYNC_STOP_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) const SYNC_START_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) const SYNC_REPAIR_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(not(target_family = "wasm"))]
type SyncOpFuture = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>>;

#[cfg(target_family = "wasm")]
type SyncOpFuture = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + 'static>>;

/// Sequential off-loop runner for `SyncService` control operations (`start`, `stop`,
/// `expire_sessions`, `clear_caches`). Operations chain in FIFO order so a second nudge
/// never aborts an in-flight `stop -> start`; `cancel()` aborts immediately on `Shutdown`,
/// `Logout`, or `Drop` (`A4-8`).
#[derive(Default)]
pub(super) struct SyncOpRunner {
    tx: Option<tokio::sync::mpsc::Sender<SyncOpFuture>>,
    task: Option<rt::JoinHandle<()>>,
}

impl SyncOpRunner {
    pub(super) fn enqueue<F>(&mut self, work: F)
    where
        F: std::future::Future<Output = ()> + matrix_sdk::SendOutsideWasm + 'static,
    {
        if self.task.as_ref().is_none_or(|task| task.is_finished()) {
            let (tx, mut rx) = tokio::sync::mpsc::channel::<SyncOpFuture>(16);
            self.tx = Some(tx);
            self.task = Some(rt::spawn(async move {
                while let Some(op) = rx.recv().await {
                    let _ = crate::crash::catch_unwind_future(op).await;
                }
            }));
        }
        if let Some(tx) = &self.tx
            && tx.try_send(Box::pin(work)).is_err()
        {
            tracing::warn!("sync control queue full; dropping redundant op");
        }
    }

    pub(super) fn cancel(&mut self) {
        self.tx = None;
        if let Some(old) = self.task.take() {
            old.abort();
        }
    }

    /// As [`Self::cancel`], and natively returns once the task has ended: there it may be at
    /// work on another thread right now, where an abort stops it only at its next wait, and
    /// a start it makes then would come during the stop that follows (see [`stop_sync`]).
    /// The browser runs one task at a time, so an aborted task does not run again; and the
    /// stop of a page about to freeze waits for nothing it need not.
    pub(super) async fn end(&mut self) {
        self.tx = None;
        if let Some(old) = self.task.take() {
            old.abort();
            #[cfg(not(target_family = "wasm"))]
            let _ = old.await;
        }
    }
}

impl Drop for SyncOpRunner {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Waits until `sync` leaves `State::Running` (used after a timed-out `sync.stop()` so
/// `sync.start()` is not called while the supervisor is still `Running`).
pub(super) async fn wait_sync_not_running(sync: &SyncService) {
    let mut states = sync.state();
    if !matches!(states.get(), State::Running) {
        return;
    }
    while let Some(state) = states.next().await {
        if !matches!(state, State::Running) {
            return;
        }
    }
}

/// Runs a stale-sync restart (`stop` -> optional bounded wait to leave `Running` ->
/// `start`) with explicit timeouts on every step so a stalled `sync.stop()` cannot hang
/// the worker or leave sync stuck `Idle`.
pub(super) async fn run_nudge_restart<Stop, WaitIdle, Start>(
    stop: Stop,
    wait_not_running: WaitIdle,
    start: Start,
    stop_timeout: Duration,
    start_timeout: Duration,
) where
    Stop: std::future::Future<Output = ()>,
    WaitIdle: std::future::Future<Output = ()>,
    Start: std::future::Future<Output = ()>,
{
    if rt::timeout(stop_timeout, stop).await.is_err() {
        tracing::warn!("sync.stop timed out during nudge");
        let _ = rt::timeout(stop_timeout, wait_not_running).await;
    }
    if rt::timeout(start_timeout, start).await.is_err() {
        tracing::warn!("sync.start timed out during nudge");
    }
}

/// Whether the session loop's watchdog starts a sync again that got no answer for long:
/// only one that runs, and never while the session is paused (a frozen tab) or fenced,
/// when nothing may start the sync.
pub(super) fn restarts_stalled(running: bool, paused: bool, fenced: bool) -> bool {
    running && !paused && !fenced
}

/// Starts a sync again that runs but got no answer for long (the session loop's
/// watchdog): its request is dropped with the stop. As every stop and start of the
/// worker's, the stop is [`stop_sync`]'s and the start is noted in `started`
/// ([`start_sync`]), so that a stop right after this start (a pause) waits for its loops.
/// Each step bounded, as for a nudge.
pub(super) async fn restart_stalled(sync: std::sync::Arc<SyncService>, started: SyncStarted) {
    if rt::timeout(SYNC_STOP_TIMEOUT, stop_sync(&sync, &started))
        .await
        .is_err()
    {
        tracing::warn!("sync.stop timed out after a stall");
        let _ = rt::timeout(SYNC_STOP_TIMEOUT, wait_sync_not_running(&sync)).await;
    }
    if rt::timeout(SYNC_START_TIMEOUT, start_sync(&sync, &started))
        .await
        .is_err()
    {
        tracing::warn!("sync.start timed out after a stall");
    }
}

/// When the sync was last started, for [`stop_sync`], which waits a moment after it. The
/// session's loop starts the sync, and so do the tasks of [`SyncOpRunner`], so it is shared;
/// [`start_sync`] sets it.
#[derive(Clone)]
pub(super) struct SyncStarted {
    at: std::sync::Arc<std::sync::Mutex<crate::time::Instant>>,
    /// See [`Self::times`].
    times: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Who hears of each start, in a session.
    outbox: Option<outbox::Outbox>,
}

impl SyncStarted {
    /// As if started now.
    pub(super) fn now() -> Self {
        let now = crate::time::Instant::now();
        Self {
            at: std::sync::Arc::new(std::sync::Mutex::new(now)),
            times: std::sync::Arc::default(),
            outbox: None,
        }
    }

    /// The same, and this `outbox` hears of each start.
    pub(super) fn telling(outbox: outbox::Outbox) -> Self {
        Self {
            outbox: Some(outbox),
            ..Self::now()
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, crate::time::Instant> {
        self.at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A sync begins, and its first answer may come as soon as it is started: so this is told right
    /// before that. An answer that comes before the word that it began is taken for one of the sync
    /// before.
    pub(super) fn begins(&self) {
        if let Some(outbox) = &self.outbox {
            outbox.tell(outbox::Input::Restarts);
            outbox.tell(outbox::Input::Began);
        }
        self.times.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// How many syncs have begun.
    pub(super) fn times(&self) -> u64 {
        self.times.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Started now.
    fn mark(&self) {
        *self.lock() = crate::time::Instant::now();
    }

    /// How long ago the last start was.
    pub(super) fn elapsed(&self) -> Duration {
        self.lock().elapsed()
    }

    /// Started at `at` (a test tells a stop the start was long ago).
    #[cfg(test)]
    pub(super) fn set(&self, at: crate::time::Instant) {
        *self.lock() = at;
    }
}

/// Starts the sync, and notes when in `started`: every start of the worker goes through
/// here, so that [`stop_sync`] knows how long ago the last one was.
pub(super) async fn start_sync(sync: &SyncService, started: &SyncStarted) {
    // (One that runs is left as it is, and does not begin.)
    if !matches!(sync.state().get(), State::Running) {
        started.begins();
    }
    sync.start().await;
    // The start has spawned the sync's task by now, and awaits nothing after it, so this
    // comes in the same turn: a task aborted later has noted its start all the same. A
    // start that a timeout cut short spawned nothing, and notes nothing.
    started.mark();
}

/// Stops the sync, and returns once both of its loops (the room list's and the
/// encryption's) have ended: no sync request starts after it. `started` is when the sync
/// last started ([`start_sync`]).
///
/// `SyncService::stop` alone can miss (matrix-sdk-ui 0.21.0): the SDK tells each loop to stop
/// on a channel that keeps the word only for a loop that already listens, and a loop
/// listens once it has had its first turn. Stopped right after a start, the word is lost,
/// and `stop` waits for that loop while it syncs on, until the sync fails (a test of
/// `PauseSync`, which came a moment after the start, saw it). So:
/// - on the terminal the stop comes `SYNC_STOP_AGAIN` after the start at the soonest: by
///   then both loops have had their first turn, and listen (not in the browser, see
///   [`STOP_WAITS_AFTER_START`]);
/// - should the room list's loop miss the word all the same, it is told again while the
///   stop is under way, with `RoomListService::stop_sync`. The SDK hides that one from its
///   documentation ("only for testing") but sends just that itself; the SDK is pinned
///   (`=0.21.0`), so a change of it shows here first. Once that loop has ended, the SDK
///   stops the encryption's;
/// - a stop cut short before (by a timeout, or with the task of [`SyncOpRunner`] it ran
///   in) has left the SDK's supervisor ending the loops on its own, and `stop` then finds
///   nothing to stop and returns at once: the sync has stopped only once its state says
///   so, and the room list's loop is told again meanwhile.
///
/// The word told again cannot stop a later start, as no start comes while this runs: a
/// pause, a fence and a session's end first end the tasks that start the sync
/// ([`SyncOpRunner::end`]); a restart and a repair stop the sync in that task, before
/// they start it; a setup that failed stops it before any such task. Only the stop after a
/// crash may meet a start of a task still at work on another thread, and stops that too,
/// as the session is over.
///
/// What remains: the encryption loop's word is the SDK's alone (its `stop_sync` is not
/// public). On the terminal it is lost only when a thread was held up for
/// `SYNC_STOP_AGAIN` right after the start, so that the loop had no turn in that time, or
/// when a start came during the stop after a crash. The browser runs its tasks on one
/// thread, first in, first out: a loop spawned before an event comes has had its first turn
/// by then. A stop whose word is lost so would wait for ever; each caller bounds it:
/// - a pause and a fence (they come from the browser's page): `SYNC_PAUSE_STOP_TIMEOUT`
///   ([`stop_for_pause`]);
/// - a setup that failed, and a crash ([`SyncStopGuard`]): `SYNC_STOP_TIMEOUT`;
/// - a stale sync's restart (`NudgeSync`): `SYNC_STOP_TIMEOUT`, then as long again for the
///   state ([`run_nudge_restart`]); the same for a stalled sync's ([`restart_stalled`]);
/// - a repair by expiry: `SYNC_REPAIR_TIMEOUT`, the expiry included;
/// - a session's end: 2 s.
///
/// Where an earlier stop was cut short, the SDK logs once, when this one finds its
/// supervisor gone, its fixed error "The sync service was not properly started, the
/// supervisor task doesn't exist": expected then, and seen only with the SDK's logs on
/// (`MATRIX_RAT_LOG`).
///
/// Remove this once an SDK release makes a loop's stop channel before the loop's first
/// turn (upstream main of 2026-12-18 still makes it in the loop).
pub(super) async fn stop_sync(sync: &SyncService, started: &SyncStarted) {
    let running = matches!(sync.state().get(), State::Running | State::Offline);
    if let Some(rest) = stop_wait(STOP_WAITS_AFTER_START, running, started.elapsed()) {
        rt::sleep(rest).await;
    }
    let mut told_again = false;
    let mut stop = std::pin::pin!(sync.stop());
    while rt::timeout(SYNC_STOP_AGAIN, stop.as_mut()).await.is_err() {
        tell_room_list_again(sync, &mut told_again);
    }
    // Ended normally, the stop leaves the sync `Idle`, and this waits for nothing.
    let mut states = sync.state();
    while matches!(states.get(), State::Running | State::Offline) {
        // `None` says the service is gone, and with it its loops.
        if let Ok(None) = rt::timeout(SYNC_STOP_AGAIN, states.next()).await {
            break;
        }
        tell_room_list_again(sync, &mut told_again);
    }
}

/// Whether a stop waits a moment after the sync's start ([`stop_sync`]). Natively a loop
/// can wait for its first turn on a thread that is busy, and the wait gives it that turn.
/// The browser runs its tasks on one thread, first in, first out, so a loop spawned before
/// has had its turn by the time any event comes; there a timer would only hold up the stop
/// of a page about to freeze (a frozen page runs none, a hidden one about once a second),
/// and the loops would sync on into the freeze.
const STOP_WAITS_AFTER_START: bool = cfg!(not(target_family = "wasm"));

/// How long [`stop_sync`] waits before it stops the sync: where stops wait (`waits`), for a
/// sync that runs, what is left of `SYNC_STOP_AGAIN` since its start; else nothing, not
/// even a turn.
fn stop_wait(waits: bool, running: bool, since_start: Duration) -> Option<Duration> {
    if !(waits && running) {
        return None;
    }
    SYNC_STOP_AGAIN
        .checked_sub(since_start)
        .filter(|rest| !rest.is_zero())
}

/// Tells the room list's loop again to stop, for [`stop_sync`]; logs it the first time.
fn tell_room_list_again(sync: &SyncService, told_again: &mut bool) {
    // An error says no loop listens yet, or none any more: told again next time.
    if sync.room_list_service().stop_sync().is_ok() && !*told_again {
        *told_again = true;
        tracing::info!("the sync's stop had not ended the room list's loop; told it again");
    }
}

/// How long a pause's or a fence's stop of the sync is waited for at most
/// ([`stop_for_pause`]).
pub(super) const SYNC_PAUSE_STOP_TIMEOUT: Duration = Duration::from_secs(30);

/// Waits for `stop` ([`stop_sync`]) at a pause or a fence (`kind` says which), for
/// `SYNC_PAUSE_STOP_TIMEOUT` at most. Past it the worker carries on as paused, with one
/// warning: the fence still keeps it from writing, and a loop that syncs on would write
/// to the store whether the worker waits or not, while a worker that waits for ever would
/// handle no command, not even `Shutdown` or `Abandon`.
///
/// The SDK's supervisor that the timeout cut off still ends the loops on its own, and the
/// state says running until it has: a `ResumeSync` meanwhile starts nothing
/// (`SyncService::start` does nothing while running), and once that supervisor has ended,
/// the session's loop sees the sync idle and starts it again through `retry` (its
/// `sync_state` branch). Ended while still paused, it leaves the resume a start of its own.
pub(super) async fn stop_for_pause(
    stop: impl std::future::Future<Output = ()>,
    kind: &'static str,
) {
    if rt::timeout(SYNC_PAUSE_STOP_TIMEOUT, stop).await.is_err() {
        tracing::warn!(kind, "the sync did not stop in time; carrying on as paused");
    }
}

#[cfg(test)]
mod tests;
