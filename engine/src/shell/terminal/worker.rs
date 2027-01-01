//! The Matrix worker as the shell sees it: its news on the way to the app, and starting it
//! again when it crashed. A new one starts only once the stores of the old one are closed, and
//! not without end.

use std::collections::VecDeque;
use std::time::Duration;

use super::external_editor;
use crate::app::App;
use crate::matrix::{self, MatrixEvent};
use crate::paths::Paths;
use crate::shell::event_batch::{BatchLimits, EventBatch, WorkerStop};
use crate::time::Instant;

/// How much of the worker's news the app gets per loop turn before drawing, so that bursts
/// still paint frames.
pub(super) const MATRIX_BATCH: BatchLimits = BatchLimits {
    taken: 64,
    given: 64,
    time: Duration::from_millis(4),
    // A login waits until the drafts that an earlier run has left are read
    // ([`WorkerLoopState::may_hear`]). What the terminal is to let go of when a session ends the
    // app asks of it, after it has heard of the end.
    alone: |event| matches!(event, MatrixEvent::LoggedIn { .. }),
};

/// Gives the app the worker's news in one go, as much as `limits` allow: `first`, what waits
/// in `held`, and what is ready in the channel. A login that is to wait for the drafts file
/// stays in `held`, and all that comes after it ([`WorkerLoopState::may_hear`]). If the worker has
/// stopped, how: the shell then runs its bounded restart, or says that matrix-rat must be started
/// again.
pub(super) fn drain_matrix_events(
    first: MatrixEvent,
    held: &mut external_editor::HeldEvents,
    events: Option<&mut crate::matrix::MatrixEventRx>,
    app: &mut App,
    limits: BatchLimits,
) -> Option<WorkerStop> {
    if held.is_empty() && app.drafts_file_before(&first).is_some() {
        held.push(first);
        return None;
    }
    // Made here, so that what the channel takes counts too.
    let mut batch = EventBatch::begin(limits, |event| {
        app.on_matrix(event);
        app.should_quit()
    });
    if held.is_empty() {
        // `first` came straight from the channel: a newer snapshot that is ready there takes
        // its place before the app sees it.
        held.push(first);
    } else {
        // `first` was the oldest of those that waited (the last go left them, or `$EDITOR` had
        // the terminal): the app gets it before newer ones are put behind the rest.
        batch.give(first);
    }
    if let Some(events) = events {
        held.take_from(events, limits.taken);
    }
    batch.give_held(held);
    batch.end()
}

/// Sliding-window restart budget for unexpected Matrix worker exits: at most 3
/// automatic restarts within 5 minutes with exponential backoff `2 s -> 5 s -> 15 s`.
const WORKER_RESTART_WINDOW: Duration = Duration::from_secs(300);

const WORKER_RESTART_BACKOFFS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
];

#[derive(Default)]
pub(super) struct WorkerRestartBudget {
    recent: VecDeque<Instant>,
}

impl WorkerRestartBudget {
    /// Records a worker crash at `now` and returns the backoff delay before the next
    /// automatic restart, or `None` once 3 restarts have already occurred inside the
    /// sliding 5-minute window.
    fn record_crash(&mut self, now: Instant) -> Option<Duration> {
        while self
            .recent
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= WORKER_RESTART_WINDOW)
        {
            self.recent.pop_front();
        }
        let delay = *WORKER_RESTART_BACKOFFS.get(self.recent.len())?;
        self.recent.push_back(now);
        Some(delay)
    }

    pub(super) fn reset(&mut self) {
        self.recent.clear();
    }
}

/// The most of what a worker that went said before it, applied at a quit: what is held
/// and the channel are bounded already, this only bounds the loop.
const QUIT_ANSWERS_MOST: usize = 4096;

/// Maximum grace time to wait for a crashed worker's previous `Client` (and its
/// SingleProcess SQLite/crypto stores) to finish dropping before respawning.
pub(super) const WORKER_CLIENT_DROP_FENCE: Duration = Duration::from_secs(4);

/// Non-blocking poll interval while waiting on `WORKER_CLIENT_DROP_FENCE`.
const WORKER_CLIENT_FENCE_POLL: Duration = Duration::from_millis(50);

pub(super) struct WorkerLoopState {
    pub(super) matrix: Option<matrix::MatrixHandle>,
    pub(super) events: Option<crate::matrix::MatrixEventRx>,
    pub(super) alive: bool,
    pub(super) held: external_editor::HeldEvents,
    pub(super) budget: WorkerRestartBudget,
    pub(super) restart_at: Option<Instant>,
    /// Weak `Client` slot from the crashed worker; respawn is fenced until `!is_alive()`
    /// so we never open a second `Client` on the same SingleProcess SQLite stores.
    pub(super) dying_client: Option<matrix::ActiveClientSlot>,
    /// Deadline after which an un-dropped `dying_client` transitions directly to `Stopped`
    /// with a manual-restart notice instead of auto-respawning.
    pub(super) fence_deadline: Option<Instant>,
}

impl WorkerLoopState {
    /// Whether the app may hear the worker's next news now: not of a login whose drafts file is
    /// not read yet (`drafts_file.rs`).
    pub(super) fn may_hear(&self, app: &App) -> bool {
        let next = self.held.peek();
        self.alive && next.is_none_or(|next| app.drafts_file_before(next).is_none())
    }

    pub(super) fn on_crash(&mut self, paths: &Paths, app: &mut App, now: Instant) {
        let prev_slot = self.matrix.take().map(|handle| handle.client_slot());
        if self
            .dying_client
            .as_ref()
            .is_none_or(|slot| !slot.is_alive())
        {
            self.dying_client = prev_slot;
        }
        self.events = None;
        self.alive = false;
        self.held = external_editor::HeldEvents::default();
        self.fence_deadline = None;
        // Tiny bounded local file read (~300 B `last-crash.txt` in data dir).
        app.reload_crash_note_if_new(
            crate::crash::read_note_file(&paths.crash_note_file()).map(|note| note.format()),
        );
        match self.budget.record_crash(now) {
            Some(delay) => {
                self.restart_at = Some(now + delay);
                app.on_worker_crashed(true);
            }
            None => {
                self.restart_at = None;
                app.on_worker_crashed(false);
            }
        }
    }

    /// At quit: a worker whose command channel has closed has crashed, though its
    /// `WorkerCrashed` may still be held back until its stores' files close. The app
    /// takes it as down now, so the quit writes the open draft and the recent saves to
    /// `pending-drafts.json` instead of sending them into the closed channel. What the
    /// worker said before it went is applied first, as at a quit with a live worker
    /// (`wait_for_text_answers`): a message the send queue holds already is not given
    /// back, to be sent at the next start and stand in its composer too.
    pub(super) fn take_gone_worker_at_quit(&mut self, app: &mut App) {
        if !self
            .matrix
            .as_ref()
            .is_some_and(matrix::MatrixHandle::is_gone)
        {
            return;
        }
        let prev_slot = self.matrix.take().map(|handle| handle.client_slot());
        if self
            .dying_client
            .as_ref()
            .is_none_or(|slot| !slot.is_alive())
        {
            self.dying_client = prev_slot;
        }
        let mut events = self.events.take();
        let mut held = std::mem::take(&mut self.held);
        for _ in 0..QUIT_ANSWERS_MOST {
            let Some(event) = held
                .pop()
                .or_else(|| events.as_mut().and_then(|events| events.try_recv().ok()))
            else {
                break;
            };
            if matches!(
                event,
                MatrixEvent::WorkerCrashed | MatrixEvent::WorkerNeedsRestart
            ) {
                break;
            }
            app.on_matrix(event);
        }
        self.alive = false;
        self.restart_at = None;
        app.on_worker_crashed(false);
    }

    /// Handles [`MatrixEvent::WorkerNeedsRestart`] without scheduling an auto-restart or
    /// flashing a contradictory `"restarting…"` toast.
    pub(super) fn on_needs_restart(&mut self, app: &mut App) {
        let prev_slot = self.matrix.take().map(|handle| handle.client_slot());
        if self
            .dying_client
            .as_ref()
            .is_none_or(|slot| !slot.is_alive())
        {
            self.dying_client = prev_slot;
        }
        self.events = None;
        self.alive = false;
        self.held = external_editor::HeldEvents::default();
        self.restart_at = None;
        self.fence_deadline = None;
        app.on_worker_stopped_with(
            "Previous connection did not finish shutting down; please restart matrix-rat.",
        );
    }

    pub(super) fn try_respawn(
        &mut self,
        paths: &Paths,
        secret_store: crate::matrix::SecretStoreMode,
        app: &mut App,
        now: Instant,
    ) -> bool {
        let options = matrix::WorkerOptions::app(secret_store, app.search_history_enabled());
        self.try_respawn_with(paths, app, now, || {
            matrix::spawn_with(paths.clone(), options)
        })
    }

    fn try_respawn_with<F>(
        &mut self,
        paths: &Paths,
        app: &mut App,
        now: Instant,
        spawn_fn: F,
    ) -> bool
    where
        F: FnOnce() -> (matrix::MatrixHandle, crate::matrix::MatrixEventRx),
    {
        // Single fence for every respawn path: never start a second worker while one is
        // still alive/starting, or while the previous Client/SQLite stores have not dropped.
        if self.alive || self.matrix.is_some() {
            self.restart_at = None;
            return false;
        }
        if let Some(slot) = &self.dying_client
            && slot.is_alive()
        {
            let deadline = *self
                .fence_deadline
                .get_or_insert(now + WORKER_CLIENT_DROP_FENCE);
            if now >= deadline {
                tracing::error!(
                    "previous Client stayed alive past respawn fence; refusing auto-respawn"
                );
                self.restart_at = None;
                self.fence_deadline = None;
                app.on_worker_stopped_with(
                    "Previous connection did not finish shutting down; please restart matrix-rat.",
                );
            } else {
                self.restart_at = Some(now + WORKER_CLIENT_FENCE_POLL);
            }
            return false;
        }
        self.dying_client = None;
        self.fence_deadline = None;
        self.restart_at = None;
        let (handle, rx) = spawn_fn();
        self.matrix = Some(handle.clone());
        self.events = Some(rx);
        self.alive = true;
        app.attach_worker(handle);
        // Tiny bounded local file read (~300 B `last-crash.txt` in data dir).
        app.reload_crash_note_if_new(
            crate::crash::read_note_file(&paths.crash_note_file()).map(|note| note.format()),
        );
        true
    }
}

#[cfg(test)]
mod tests;
