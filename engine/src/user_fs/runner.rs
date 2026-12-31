//! One read of a user's file on a thread of its own, from its start to its answer
//! ([`WorkerFsRunner`]).
//!
//! The thread first follows the links of the path, then does the work that it was given: open the
//! file, read it, make something of it. It tells how far it is ([`ReadProgress`]), and the one who
//! waits for it gives it up when a step takes longer than it may. Only a file that does not open in
//! time marks its mount as hanging. A read that was given up on hears so at its next report, stops,
//! and frees its slot; it does not read on to the end of the file.

use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::limits::{ReadBounds, UserPathError};
use super::links::resolve_symlinks_keyed;
use super::mounts::{MountEntry, read_mount_points, resolve_mount_key};
use super::slots::{GIVEN_UP_WAIT, WhenFull, WorkerFsState};
use crate::locks::lock_or_recover;
use crate::time::Instant;

#[derive(Clone, Copy)]
enum ProgressEvent {
    Opened,
    Bytes(usize),
    Decoding,
}

/// Progress handle passed to worker file-read closures running on detached OS threads.
/// Each report answers whether the read is still wanted: `false` once the waiter gave up
/// on it (it timed out, or a restart dropped it), and the reader then stops.
#[derive(Clone)]
pub(crate) struct ReadProgress {
    tx: UnboundedSender<ProgressEvent>,
    state: Arc<Mutex<WorkerFsState>>,
    token: u64,
    cancel: Arc<AtomicBool>,
    /// [`ReadBounds::decode_timeout`].
    decode_timeout: Duration,
    /// When it is given up whatever it does ([`ReadBounds::max_total`]).
    total_deadline: Instant,
}

impl ReadProgress {
    /// Marks that `open` + `metadata` succeeded on the mount (mount is answering; future
    /// read/decode stalls will report [`UserPathError::SlowRead`] without marking the
    /// mount hung). Whether to read on.
    pub(crate) fn opened(&self) -> bool {
        {
            let mut guard = lock_or_recover(&self.state);
            if let Some(entry) = guard.active.get_mut(&self.token) {
                entry.opened = true;
            }
            // (If it was given up on, others may wait to see whether the mount answers.)
            guard.wake_line();
        }
        let _ = self.tx.send(ProgressEvent::Opened);
        !self.cancelled()
    }

    /// Records `count` bytes read from the open file. Whether to read on.
    pub(crate) fn bytes(&self, count: usize) -> bool {
        if count > 0 {
            let _ = self.tx.send(ProgressEvent::Bytes(count));
        }
        !self.cancelled()
    }

    /// Marks that reading finished and post-read decoding (thumbnail/avatar) has begun.
    /// Whether to decode.
    pub(crate) fn decoding(&self) -> bool {
        if let Some(entry) = lock_or_recover(&self.state).active.get_mut(&self.token)
            && !entry.is_given_up()
        {
            let until = Instant::now() + self.decode_timeout;
            entry.works_until = Some(until.min(self.total_deadline));
        }
        let _ = self.tx.send(ProgressEvent::Decoding);
        !self.cancelled()
    }

    /// Whether the waiter gave up on this read.
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
}

/// The mount table a worker thread keys paths with.
fn worker_mounts(state: &Mutex<WorkerFsState>) -> Vec<MountEntry> {
    #[cfg(test)]
    if let Some(mounts) = lock_or_recover(state).mounts_override.clone() {
        return mounts;
    }
    #[cfg(not(test))]
    let _ = state;
    read_mount_points()
}

pub(super) struct WorkerFsRunner {
    pub(super) state: Arc<Mutex<WorkerFsState>>,
    pub(super) max_in_flight: usize,
    /// [`GIVEN_UP_WAIT`].
    pub(super) given_up_wait: Duration,
}

impl WorkerFsRunner {
    pub(super) fn new(max_in_flight: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(WorkerFsState::default())),
            max_in_flight: max_in_flight.max(1),
            given_up_wait: GIVEN_UP_WAIT,
        }
    }

    pub(super) async fn run_with_progress<T: Send + 'static>(
        &self,
        path: PathBuf,
        bounds: ReadBounds,
        work: impl FnOnce(ReadProgress) -> T + Send + 'static,
    ) -> Result<T, UserPathError> {
        self.run(path, bounds, WhenFull::Refuse, || true, work)
            .await
    }

    /// `begins` is asked once it has a slot. If it says no, nothing is read.
    pub(super) async fn run<T: Send + 'static>(
        &self,
        path: PathBuf,
        bounds: ReadBounds,
        when_full: WhenFull,
        begins: impl FnOnce() -> bool,
        work: impl FnOnce(ReadProgress) -> T + Send + 'static,
    ) -> Result<T, UserPathError> {
        let (token, open_deadline, cancel) = self
            .take_slot(&path, bounds.open_timeout, when_full)
            .await?;
        if !begins() {
            lock_or_recover(&self.state).free_slot(token);
            return Err(UserPathError::Failed);
        }
        let total_deadline = Instant::now() + bounds.max_total;

        struct WorkerSlot {
            state: Arc<Mutex<WorkerFsState>>,
            token: u64,
        }
        impl Drop for WorkerSlot {
            fn drop(&mut self) {
                lock_or_recover(&self.state).free_slot(self.token);
            }
        }

        // If the async waiter is dropped (session restart/respawn, or the user takes the file
        // out of its message) before it has an answer, the read is told to stop. If its file is
        // not open yet, the next on the same mount claims no slot before it is seen whether that
        // answers (`WorkerFsState::in_the_way`).
        struct WaiterGuard {
            state: Arc<Mutex<WorkerFsState>>,
            cancel: Arc<AtomicBool>,
            done: bool,
        }
        impl Drop for WaiterGuard {
            fn drop(&mut self) {
                if self.done {
                    return;
                }
                let guard = lock_or_recover(&self.state);
                self.cancel.store(true, Ordering::Release);
                guard.wake_line();
            }
        }

        let (done_tx, mut done_rx) = tokio::sync::oneshot::channel();
        let (progress_tx, mut progress_rx) = unbounded_channel();
        let state = Arc::clone(&self.state);
        let thread_path = path.clone();
        let progress = ReadProgress {
            tx: progress_tx,
            state: Arc::clone(&state),
            token,
            cancel: Arc::clone(&cancel),
            decode_timeout: bounds.decode_timeout,
            total_deadline,
        };
        let spawn = std::thread::Builder::new()
            .name("matrix-rat-user-fs".to_owned())
            .spawn(move || {
                let _slot = WorkerSlot {
                    state: Arc::clone(&state),
                    token,
                };
                // Refresh Linux mountinfo on this detached thread (never on async threads),
                // record the lexical key first (in case the walk hangs on the link's own
                // folder), then follow the links, keying each hop's target before walking
                // into it.
                let mounts = worker_mounts(&state);
                {
                    let mut guard = lock_or_recover(&state);
                    if !mounts.is_empty() {
                        guard.mounts.clone_from(&mounts);
                    }
                    if let Some(entry) = guard.active.get_mut(&token) {
                        entry.key = resolve_mount_key(&thread_path, &mounts);
                    }
                }
                resolve_symlinks_keyed(&thread_path, &mounts, |hop, key| {
                    let mut guard = lock_or_recover(&state);
                    if let Some((link, target)) = hop {
                        guard.aliases.record(link, target);
                    }
                    if let Some(entry) = guard.active.get_mut(&token) {
                        entry.key = key;
                    }
                    #[cfg(test)]
                    {
                        let hook = if hop.is_some() {
                            guard.pause_after_hop.take()
                        } else {
                            None
                        };
                        drop(guard);
                        if let Some((at_hop, resume)) = hook {
                            at_hop.wait();
                            resume.wait();
                        }
                    }
                    ControlFlow::Continue(())
                });
                let result = crate::crash::catch_unwind_sync(move || work(progress));
                let _ = done_tx.send(result);
            });

        if spawn.is_err() {
            lock_or_recover(&self.state).free_slot(token);
            return Err(UserPathError::Failed);
        }

        let mut waiter = WaiterGuard {
            state: Arc::clone(&self.state),
            cancel: Arc::clone(&cancel),
            done: false,
        };

        enum Phase {
            Opening {
                deadline: Instant,
            },
            Reading {
                idle_deadline: Instant,
                bytes_since_reset: usize,
            },
            Decoding {
                deadline: Instant,
            },
        }
        let mut phase = Phase::Opening {
            deadline: open_deadline.min(total_deadline),
        };
        let mut progress_open = true;

        loop {
            let deadline = match phase {
                Phase::Opening { deadline } | Phase::Decoding { deadline } => deadline,
                Phase::Reading { idle_deadline, .. } => idle_deadline.min(total_deadline),
            };
            tokio::select! {
                biased;
                res = &mut done_rx => {
                    waiter.done = true;
                    return match res {
                        Ok(Ok(value)) => Ok(value),
                        Ok(Err(_panic)) => {
                            tracing::warn!("worker user-path filesystem thread panicked");
                            Err(UserPathError::Failed)
                        }
                        Err(_closed) => Err(UserPathError::Failed),
                    };
                }
                ev = progress_rx.recv(), if progress_open => {
                    match ev {
                        Some(ProgressEvent::Opened) => {
                            if matches!(phase, Phase::Opening { .. }) {
                                phase = Phase::Reading {
                                    idle_deadline: (Instant::now() + bounds.idle_timeout)
                                        .min(total_deadline),
                                    bytes_since_reset: 0,
                                };
                            }
                        }
                        Some(ProgressEvent::Bytes(count)) => {
                            if let Phase::Reading {
                                idle_deadline,
                                bytes_since_reset,
                            } = &mut phase
                            {
                                *bytes_since_reset = bytes_since_reset.saturating_add(count);
                                if *bytes_since_reset >= bounds.min_progress_bytes {
                                    *bytes_since_reset = 0;
                                    *idle_deadline = (Instant::now() + bounds.idle_timeout)
                                        .min(total_deadline);
                                }
                            }
                        }
                        Some(ProgressEvent::Decoding) => {
                            phase = Phase::Decoding {
                                deadline: (Instant::now() + bounds.decode_timeout)
                                    .min(total_deadline),
                            };
                        }
                        None => {
                            progress_open = false;
                        }
                    }
                }
                () = crate::rt::sleep_until(deadline) => {
                    if matches!(phase, Phase::Opening { .. }) {
                        let mut guard = lock_or_recover(&self.state);
                        let opened = guard.active.get(&token).is_some_and(|entry| entry.opened);
                        if opened {
                            // `opened()` ran just before the deadline and its event is
                            // still on its way: the mount answered, so the read goes on
                            // under its progress bound instead of marking the mount hung.
                            drop(guard);
                            phase = Phase::Reading {
                                idle_deadline: (Instant::now() + bounds.idle_timeout)
                                    .min(total_deadline),
                                bytes_since_reset: 0,
                            };
                            continue;
                        }
                        if let Some(entry) = guard.active.get_mut(&token) {
                            entry.hung = true;
                        }
                    }
                    waiter.done = true;
                    // Given up on: the reader stops at its next step and frees its slot.
                    cancel.store(true, Ordering::Release);
                    lock_or_recover(&self.state).wake_line();
                    return Err(match phase {
                        Phase::Opening { .. } => UserPathError::TimedOut,
                        // The mount answered open+metadata; it is not marked hung.
                        Phase::Reading { .. } => UserPathError::SlowRead,
                        Phase::Decoding { .. } => UserPathError::SlowDecode,
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
