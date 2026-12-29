//! How the rest of the program starts a worker, and what it holds of it: [`spawn_with`] starts one
//! with its [`WorkerOptions`] (the app's or `serve`'s) and gives back a [`MatrixHandle`], which takes
//! the commands, beside the events to listen to. A worker that crashes is announced here too.
//!
//! What the worker does from then on starts at `Worker::run` in `matrix/mod.rs`.

use std::time::Duration;

#[cfg(not(target_family = "wasm"))]
use matrix_sdk::Client;
#[cfg(any(test, feature = "fuzzing"))]
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::terminal_or_browser::is_browser_write_fenced_any;
use super::{SYNC_STALL, Worker, fence, outbox, recovery, safety, session, sync_retry};
#[cfg(not(target_family = "wasm"))]
use crate::matrix::MatrixEvent;
use crate::matrix::ended::Ended;
use crate::matrix::{MatrixCmd, MatrixEventRx, SecretStoreMode, matrix_event_channel};
use crate::paths::Paths;
use crate::picture_metadata::Metadata;
use crate::rt;

/// How long what is to be sent waits for the sync after its start or an outage, and then for the
/// room list (see `outbox`). That takes a second or two as a rule; a server that answers no
/// sync may still take a message.
pub(super) const LIST_PATIENCE: Duration = Duration::from_secs(10);

#[cfg(not(target_family = "wasm"))]
type ClientLivenessFn = Box<dyn Fn() -> bool + Send + Sync>;

/// Tracks the live worker's `Client` weakly so a crash-respawn or daemon shutdown never
/// opens a second `Client` on the same SQLite/crypto stores (`SingleProcess`) while the
/// previous `SyncService` is still tearing down.
#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Default)]
pub struct ActiveClientSlot(
    std::sync::Arc<std::sync::Mutex<Option<ClientLivenessFn>>>,
    #[cfg(test)] Option<HeldClient>,
);

/// Where a test holds a client, as one of the SDK's own tasks may ([`ActiveClientSlot::holding`]).
#[cfg(test)]
type HeldClient = std::sync::Arc<std::sync::Mutex<Option<Client>>>;

#[cfg(not(target_family = "wasm"))]
impl std::fmt::Debug for ActiveClientSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActiveClientSlot")
            .field("alive", &self.is_alive())
            .finish()
    }
}

#[cfg(not(target_family = "wasm"))]
impl ActiveClientSlot {
    pub(crate) fn set(&self, client: &Client) {
        let weak = client.downgrade();
        *crate::locks::lock_or_recover(&self.0) = Some(Box::new(move || weak.get().is_some()));
        #[cfg(test)]
        if let Some(held) = &self.1 {
            *crate::locks::lock_or_recover(held) = Some(client.clone());
        }
    }

    /// One that also holds the client it tracks last, and where.
    #[cfg(test)]
    pub(crate) fn holding() -> (Self, HeldClient) {
        let held = HeldClient::default();
        (Self(std::sync::Arc::default(), Some(held.clone())), held)
    }

    #[cfg(test)]
    pub(crate) fn set_for_test(&self, client: &Client) {
        self.set(client);
    }

    /// Returns `true` while the tracked `Client` (and its SQLite/crypto store handles)
    /// still has at least one strong reference alive.
    pub fn is_alive(&self) -> bool {
        let mut slot = crate::locks::lock_or_recover(&self.0);
        let alive = slot.as_ref().is_some_and(|probe| probe());
        if !alive {
            *slot = None;
        }
        alive
    }

    /// Waits up to `timeout` for the previous `Client` to drop, polling briefly.
    /// Returns `true` once no strong `Client` remains, `false` if still alive.
    pub async fn wait_until_dropped(&self, timeout: Duration) -> bool {
        let deadline = crate::time::Instant::now() + timeout;
        loop {
            if !self.is_alive() {
                return true;
            }
            let now = crate::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let step = Duration::from_millis(25).min(deadline.saturating_duration_since(now));
            rt::sleep(step).await;
        }
    }
}

#[derive(Debug, Clone)]
pub struct MatrixHandle {
    commands: UnboundedSender<MatrixCmd>,
    /// Shared write fence (`H1` / `M1`): armed synchronously before releasing `mr.worker`
    /// on freeze, takeover after freeze, or fatal JS trap so `token_saver`, `SaveDraft`,
    /// `UnknownToken`, and shutdown cannot write to shared stores or `mr.session`.
    pub(super) fenced: std::sync::Arc<std::sync::atomic::AtomicBool>,
    fence_notify: std::sync::Arc<tokio::sync::Notify>,
    /// Whether the fence is up, for everyone who waits for it with an [`Unfenced`].
    pub(super) fence_is_up: tokio::sync::watch::Sender<bool>,
    #[cfg(not(target_family = "wasm"))]
    client_slot: ActiveClientSlot,
}

impl MatrixHandle {
    /// A handle whose commands can be inspected, for tests and the fuzzers.
    #[cfg(any(test, feature = "fuzzing"))]
    pub fn for_test() -> (Self, UnboundedReceiver<MatrixCmd>) {
        let (commands, receiver) = unbounded_channel();
        (
            Self {
                commands,
                fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
                fence_is_up: tokio::sync::watch::Sender::new(false),
                #[cfg(not(target_family = "wasm"))]
                client_slot: ActiveClientSlot::default(),
            },
            receiver,
        )
    }

    /// Weak reference slot for the worker's active `Client`, used to fence crash respawns
    /// and daemon restarts until the old `Client` and its SQLite stores have actually
    /// dropped.
    #[cfg(not(target_family = "wasm"))]
    pub fn client_slot(&self) -> ActiveClientSlot {
        self.client_slot.clone()
    }

    pub(crate) fn send(&self, command: MatrixCmd) {
        // A closed channel means the worker is gone: at shutdown, or after a crash whose
        // `WorkerCrashed` is still held back until the stores' files have closed. A save
        // sent then is lost here; the app stashes recent saves when the crash is told,
        // and the quit asks `is_gone` before it writes the drafts.
        let _ = self.commands.send(command);
    }

    /// Whether the worker is gone: its command channel is closed. A crash closes it at
    /// once, while its `WorkerCrashed` may wait seconds for the stores' files to close.
    pub fn is_gone(&self) -> bool {
        self.commands.is_closed()
    }

    /// Arms the session write fence synchronously (`H1` / `M1`): stops token saves, draft
    /// writes, sync retries, and `UnknownToken` session mutations immediately.
    pub fn arm_write_fence(&self) {
        // Before the word goes out, as in `disarm_write_fence`: whoever hears it finds it so.
        #[cfg(target_family = "wasm")]
        session::set_browser_write_fenced(true);
        fence::put_up(&self.fenced, &self.fence_is_up);
        self.fence_notify.notify_waiters();
    }

    /// Disarms the session write fence after this tab cleanly re-acquires `mr.worker`: the
    /// session is this page's again. Tokens refreshed meanwhile are saved now, by a task of
    /// their own, and wait for nothing the worker has under way: a page that was refused a
    /// write loads again soon after, and the old refresh token no longer works.
    pub fn disarm_write_fence(&self) {
        self.fenced
            .store(false, std::sync::atomic::Ordering::SeqCst);
        #[cfg(target_family = "wasm")]
        session::set_browser_write_fenced(false);
        // Told only if it was up: whoever has something under way gives it up as the fence moves.
        self.fence_is_up.send_if_modified(std::mem::take);
    }

    /// Whether this handle's write fence is currently armed.
    pub fn is_write_fenced(&self) -> bool {
        self.fenced.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Tells the worker to end immediately without flushing drafts, uploads, or tokens
    /// (`H1` / `M1`): arms the write fence synchronously and sends [`MatrixCmd::Abandon`].
    pub fn abandon(&self) {
        self.arm_write_fence();
        self.send(MatrixCmd::Abandon);
    }

    /// Tells the worker to end (as `App::shut_down_worker`), for a shell that holds a
    /// handle of its own. Again after it ended: nothing.
    pub fn shut_down(&self) {
        self.send(MatrixCmd::Shutdown);
    }

    /// Waits until the worker has ended: it takes no more commands, and has let go
    /// of the store. For a program that ends when the worker does.
    pub async fn stopped(&self) {
        self.commands.closed().await;
    }
}

/// What a worker is for, and what that turns on: the app's or `serve`'s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkerOptions {
    /// Where the store's passphrase is kept.
    pub secret_store: SecretStoreMode,
    /// The client gets the SDK's back-pagination queue. Fixed when the client is built:
    /// with it come the latest-event and read-receipt backfills, and without it the
    /// search history cannot be fetched.
    pub back_pagination: bool,
    /// Fetch three months of history for search (the `search_history` setting). Only
    /// with `back_pagination`; changed at any time by [`MatrixCmd::SearchHistory`].
    pub search_history: bool,
    /// After login, find out whether to offer setting up recovery
    /// ([`DevicesEvent::RecoveryHint`]): a request to the server, and a wait of up to two
    /// minutes. Only where someone can see the offer.
    pub recovery_hint: bool,
    /// Look after the device that catches messages while the account is logged out
    /// (`dehydrated`). Only the app: a daemon has no use for it, nor a way to ask.
    pub catch_messages: bool,
    /// Bring back what waited to be sent when an earlier session ended ([`waited`]). Only the
    /// app: a daemon has nobody to look at a draft, and leaves it to the app.
    pub take_waited: bool,
    /// How long a running sync may go without an answer before it counts as stalled
    /// ([`SYNC_STALL`]; shorter in tests).
    pub sync_stall: Duration,
    /// How long it may before the bar says that no answer comes
    /// ([`sync_retry::PATIENCE`]; shorter in tests).
    pub sync_patience: Duration,
    /// How long what is to be sent waits for the sync and the room list ([`LIST_PATIENCE`];
    /// shorter in tests).
    pub list_patience: Duration,
    /// The pauses before a message is tried again that failed for a reason that may pass, by the
    /// failures in a row in its room ([`outbox::PAUSES`]; shorter in tests).
    pub send_retry_pauses: &'static [Duration],
    /// The pauses before each try to get this device signed after the start, and before each
    /// question whether its keys, which the server had lost, have arrived
    /// ([`recovery::SIGN_PAUSES`]; shorter in tests).
    pub sign_pauses: &'static [Duration],
    /// How long the sync gets to tell of a change to the ignore list made here before the server
    /// is asked ([`safety::LOCAL_IGNORE_GRACE`]; shorter in tests).
    pub ignore_grace: Duration,
    /// How much longer the worker takes from the start of the sync until it listens to it.
    #[cfg(test)]
    pub start_takes: Duration,
    /// How much longer the owner of the send queues takes for each of its turns.
    #[cfg(test)]
    pub owner_takes: Duration,
    /// What becomes of the metadata of pictures a client of the agent channel sends: for
    /// `serve`, whose clients have no say in it (the `remove_picture_metadata` setting).
    /// The app says it with each of its files.
    pub metadata: Metadata,
}

impl WorkerOptions {
    /// The terminal app's: always with the queue, so that the setting turned on later
    /// in a session still fetches; `search_history` is the setting.
    pub fn app(secret_store: SecretStoreMode, search_history: bool) -> Self {
        Self {
            secret_store,
            back_pagination: true,
            search_history,
            recovery_hint: true,
            catch_messages: true,
            take_waited: true,
            sync_stall: SYNC_STALL,
            sync_patience: sync_retry::PATIENCE,
            list_patience: LIST_PATIENCE,
            send_retry_pauses: &outbox::PAUSES,
            sign_pauses: &recovery::SIGN_PAUSES,
            ignore_grace: safety::LOCAL_IGNORE_GRACE,
            #[cfg(test)]
            start_takes: Duration::ZERO,
            #[cfg(test)]
            owner_takes: Duration::ZERO,
            metadata: Metadata::Keep,
        }
    }

    /// `serve`'s, and most tests': no queue, no search history. A daemon bound to a
    /// room or two has no use for backfills of every room, nor for a search index, and
    /// has no screen to offer setting up recovery on.
    pub fn agent(secret_store: SecretStoreMode) -> Self {
        Self {
            secret_store,
            back_pagination: false,
            search_history: false,
            recovery_hint: false,
            catch_messages: false,
            take_waited: false,
            sync_stall: SYNC_STALL,
            sync_patience: sync_retry::PATIENCE,
            list_patience: LIST_PATIENCE,
            send_retry_pauses: &outbox::PAUSES,
            sign_pauses: &recovery::SIGN_PAUSES,
            ignore_grace: safety::LOCAL_IGNORE_GRACE,
            #[cfg(test)]
            start_takes: Duration::ZERO,
            #[cfg(test)]
            owner_takes: Duration::ZERO,
            metadata: Metadata::Keep,
        }
    }

    /// [`Self::agent`] as `serve` runs it: `metadata` is what the configuration says.
    #[cfg(not(target_family = "wasm"))]
    pub fn serve(secret_store: SecretStoreMode, metadata: Metadata) -> Self {
        Self {
            metadata,
            ..Self::agent(secret_store)
        }
    }
}

/// Starts the worker on the current tokio runtime using `SecretStoreMode::Auto`, with
/// `serve`'s options ([`WorkerOptions::agent`]).
#[allow(dead_code)]
pub fn spawn(paths: Paths) -> (MatrixHandle, crate::matrix::MatrixEventRx) {
    spawn_with(paths, WorkerOptions::agent(SecretStoreMode::Auto))
}

/// [`spawn`] with the app's options ([`WorkerOptions::app`]), for the tests of what the
/// app shows.
#[cfg(test)]
pub(crate) fn spawn_app(
    paths: Paths,
    search_history: bool,
) -> (MatrixHandle, crate::matrix::MatrixEventRx) {
    spawn_with(
        paths,
        WorkerOptions::app(SecretStoreMode::Auto, search_history),
    )
}

/// Count of live worker tasks currently running in the browser page.
#[cfg(target_family = "wasm")]
static ACTIVE_WORKERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether at least one worker task is currently running in the browser page.
#[cfg(target_family = "wasm")]
pub fn has_active_worker() -> bool {
    ACTIVE_WORKERS.load(std::sync::atomic::Ordering::SeqCst) > 0
}

#[cfg(target_family = "wasm")]
struct WorkerActiveGuard;

#[cfg(target_family = "wasm")]
impl WorkerActiveGuard {
    fn enter() -> Self {
        ACTIVE_WORKERS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self
    }
}

#[cfg(target_family = "wasm")]
impl Drop for WorkerActiveGuard {
    fn drop(&mut self) {
        let prev = ACTIVE_WORKERS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        if prev == 1 && session::is_browser_panic_abandoned() {
            session::notify_crash_worker_stopped();
        }
    }
}

#[cfg(not(target_family = "wasm"))]
struct WorkerActiveGuard;

#[cfg(not(target_family = "wasm"))]
impl WorkerActiveGuard {
    fn enter() -> Self {
        Self
    }
}

/// Starts the worker on the current tokio runtime with these options.
pub fn spawn_with(paths: Paths, options: WorkerOptions) -> (MatrixHandle, MatrixEventRx) {
    let (commands, command_rx) = unbounded_channel();
    let (events, event_rx) = matrix_event_channel();
    let fenced = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fence_notify = std::sync::Arc::new(tokio::sync::Notify::new());
    let worker_fenced = std::sync::Arc::clone(&fenced);
    let worker_notify = std::sync::Arc::clone(&fence_notify);
    // (The page may have put it up before.)
    let fence_is_up = tokio::sync::watch::Sender::new(is_browser_write_fenced_any());
    let worker_fence_is_up = fence_is_up.clone();
    let active_guard = WorkerActiveGuard::enter();
    #[cfg(not(target_family = "wasm"))]
    let client_slot = ActiveClientSlot::default();
    #[cfg(not(target_family = "wasm"))]
    {
        let events_for_supervisor = events.clone();
        let store_dir = paths.store_dir();
        let worker_slot = client_slot.clone();
        let inner = rt::spawn(crate::crash::supervise_worker_task(async move {
            let _active_guard = active_guard;
            Worker {
                paths,
                options,
                commands: command_rx,
                events,
                fenced: worker_fenced,
                fence_notify: worker_notify,
                fence_is_up: worker_fence_is_up,
                ended: Ended::default(),
                client_slot: worker_slot,
            }
            .run()
            .await;
        }));
        rt::spawn(supervise_spawned_worker(
            inner,
            events_for_supervisor,
            async move { session::until_closed(&store_dir).await },
            || {
                // Tiny bounded libc write (~300 B to local data dir) right after worker
                // unwind; acceptable on the supervisor task.
                let _ = crate::crash::record_worker_panic();
            },
        ));
    }
    #[cfg(target_family = "wasm")]
    rt::spawn(async move {
        let _active_guard = active_guard;
        Worker {
            paths,
            options,
            commands: command_rx,
            events,
            fenced: worker_fenced,
            fence_notify: worker_notify,
            fence_is_up: worker_fence_is_up,
            ended: Ended::default(),
        }
        .run()
        .await;
    });
    (
        MatrixHandle {
            commands,
            fenced,
            fence_notify,
            fence_is_up,
            #[cfg(not(target_family = "wasm"))]
            client_slot,
        },
        event_rx,
    )
}

/// How long a crash's announcement waits at most for the files of the stores to close:
/// the wait's own bound and a second for its last look.
#[cfg(not(target_family = "wasm"))]
pub(super) const SUPERVISOR_CLOSE_MOST: Duration =
    session::CLOSE_MOST.saturating_add(Duration::from_secs(1));

/// Awaits the inner worker task and, if it panicked, records the crash note and emits
/// [`MatrixEvent::WorkerCrashed`] after the worker (and its `Client`/SQLite stores) has
/// already finished unwinding (`A4-1`), `stores_closed` (the wait until the files of
/// the session's stores are closed, `true` once they are) has ended, and every answer
/// owed on `events` was given, or their bound has passed. A clean `Ok(())` exit closes
/// the channel silently.
#[cfg(not(target_family = "wasm"))]
async fn supervise_spawned_worker(
    inner: rt::JoinHandle<()>,
    events: crate::matrix::MatrixEventTx,
    stores_closed: impl Future<Output = bool> + Send,
    record_panic: impl FnOnce() + Send,
) {
    match inner.await {
        Ok(()) => {}
        Err(err) if err.is_panic() => {
            tracing::error!("matrix worker task panicked");
            record_panic();
            // The unwind dropped the session's client without closing it, and its stores'
            // files close on the blocking threads a moment later. The restart opens them
            // again (or sets them aside), so it waits for that, as every other end of a
            // session does before its stores are touched again (`session::close`). The
            // wait checks its deadline only between looks, and a look at a folder on a
            // mount that does not answer never returns: the crash is told regardless.
            // So it is once the work the unwind stopped has answered what it owed (the
            // runtime drops the tasks it aborted a moment later): the app gives back what
            // was not sent then, and reads no answer of this worker after.
            let (closed, given) = futures::join!(
                rt::timeout(SUPERVISOR_CLOSE_MOST, stores_closed),
                rt::timeout(SUPERVISOR_CLOSE_MOST, until_answers_given(&events)),
            );
            if !closed.unwrap_or(false) {
                tracing::warn!("the stores of a session that crashed were still open");
            }
            if given.is_err() {
                tracing::warn!("work of a session that crashed had not answered yet");
            }
            let _ = events.send(MatrixEvent::WorkerCrashed);
        }
        Err(_) => {}
    }
    drop(events);
}

/// Waits until every answer owed on `events` was given ([`Owed`]).
#[cfg(not(target_family = "wasm"))]
pub(super) async fn until_answers_given(events: &crate::matrix::MatrixEventTx) {
    while events.answers_owed() > 0 {
        rt::sleep(Duration::from_millis(10)).await;
    }
}

#[cfg(test)]
mod tests;
