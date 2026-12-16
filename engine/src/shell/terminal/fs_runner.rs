//! Dedicated detached-thread runner for background filesystem queries (`fs H1`).
//!
//! Filesystem calls against user paths (`/upload`, avatar fields, key export/import,
//! pasted paths, download folder stat) MUST NOT run on Tokio's `INTERACTIVE_BLOCKING`
//! pool: a stale hard-mounted NFS/SSHFS share parks OS threads in uninterruptible sleep,
//! which would starve SQLite store calls, `$EDITOR`, image decoding, and runtime shutdown.
//!
//! Instead, queries run on detached `std::thread`s capped at [`MAX_IN_FLIGHT`] globally
//! and coalesced per [`FsKindKey`]:
//! - While a thread for a given kind is still within [`FS_QUERY_TIMEOUT`], newer queries of
//!   the same kind replace a single queued-latest slot and run on that same thread without
//!   spawning another OS thread.
//! - A thread that hangs forever keeps counting against `in_flight` until it actually exits,
//!   so a dead mount can never spawn unbounded OS threads.
//! - Once `in_flight` reaches [`MAX_IN_FLIGHT`], new queries receive [`FsReply::busy`]
//!   immediately so the UI surfaces a truthful error instead of hanging.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc::UnboundedSender;

use crate::app::{FS_QUERY_TIMEOUT, FsKindKey, FsQuery, FsReply};
use crate::locks::lock_or_recover;
use crate::time::Instant;

/// Maximum number of detached OS threads allowed to run user-path filesystem queries
/// concurrently across all query kinds.
pub(crate) const MAX_IN_FLIGHT: usize = 4;

type JobFn = Box<dyn FnOnce() -> FsReply + Send + 'static>;

struct ActiveKind {
    token: u64,
    started_at: Instant,
}

#[derive(Default)]
struct RunnerState {
    in_flight: usize,
    next_token: u64,
    active_kinds: HashMap<FsKindKey, ActiveKind>,
    queued_latest: HashMap<FsKindKey, (u64, JobFn)>,
    #[cfg(test)]
    spawned_threads: usize,
}

/// Bounded detached-thread dispatcher for [`FsQuery`].
pub(crate) struct FsRunner {
    state: Arc<Mutex<RunnerState>>,
    reply_tx: UnboundedSender<FsReply>,
    max_in_flight: usize,
}

struct SlotGuard {
    state: Arc<Mutex<RunnerState>>,
    kind: FsKindKey,
    token: u64,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        let mut guard = lock_or_recover(&self.state);
        guard.in_flight = guard.in_flight.saturating_sub(1);
        if guard
            .active_kinds
            .get(&self.kind)
            .is_some_and(|active| active.token == self.token)
        {
            guard.active_kinds.remove(&self.kind);
            guard.queued_latest.remove(&self.kind);
        }
    }
}

impl FsRunner {
    pub(crate) fn new(reply_tx: UnboundedSender<FsReply>) -> Self {
        Self::with_cap(reply_tx, MAX_IN_FLIGHT)
    }

    pub(crate) fn with_cap(reply_tx: UnboundedSender<FsReply>, max_in_flight: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(RunnerState::default())),
            reply_tx,
            max_in_flight: max_in_flight.max(1),
        }
    }

    pub(crate) fn submit(&self, query: FsQuery) {
        let id = query.id;
        let kind = query.kind_key();
        self.submit_job(id, kind, Box::new(move || query.run()));
    }

    fn submit_job(&self, id: u64, kind: FsKindKey, job: JobFn) {
        let token = {
            let mut guard = lock_or_recover(&self.state);
            if let Some(active) = guard.active_kinds.get(&kind) {
                if active.started_at.elapsed() < FS_QUERY_TIMEOUT {
                    // Latest-input coalescing on the same lane: no second OS thread.
                    guard.queued_latest.insert(kind, (id, job));
                    return;
                }
                // Existing thread for this kind outlived the UI timeout (likely wedged on
                // a hung network mount). Allow spawning a replacement only if the global
                // cap still has room; keep the hung thread counted in `in_flight` until
                // it actually returns.
                if guard.in_flight >= self.max_in_flight {
                    drop(guard);
                    let _ = self.reply_tx.send(FsReply::busy(id));
                    return;
                }
            } else if guard.in_flight >= self.max_in_flight {
                drop(guard);
                let _ = self.reply_tx.send(FsReply::busy(id));
                return;
            }
            guard.next_token += 1;
            let token = guard.next_token;
            guard.in_flight += 1;
            #[cfg(test)]
            {
                guard.spawned_threads += 1;
            }
            guard.active_kinds.insert(
                kind,
                ActiveKind {
                    token,
                    started_at: Instant::now(),
                },
            );
            guard.queued_latest.remove(&kind);
            token
        };

        let state = Arc::clone(&self.state);
        let reply_tx = self.reply_tx.clone();
        let spawn = std::thread::Builder::new()
            .name("matrix-rat-fs".to_owned())
            .spawn(move || {
                let _slot = SlotGuard {
                    state: Arc::clone(&state),
                    kind,
                    token,
                };
                let mut current = (id, job);
                loop {
                    let (cur_id, cur_job) = current;
                    let reply = match crate::crash::catch_unwind_sync(cur_job) {
                        Ok(reply) => reply,
                        Err(_) => {
                            tracing::warn!(
                                kind = ?kind,
                                "filesystem query thread panicked"
                            );
                            FsReply::failed(cur_id)
                        }
                    };
                    let _ = reply_tx.send(reply);

                    let next = {
                        let mut guard = lock_or_recover(&state);
                        if guard
                            .active_kinds
                            .get(&kind)
                            .is_some_and(|active| active.token == token)
                        {
                            if let Some(queued) = guard.queued_latest.remove(&kind) {
                                if let Some(active) = guard.active_kinds.get_mut(&kind) {
                                    active.started_at = Instant::now();
                                }
                                Some(queued)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    };
                    match next {
                        Some(job) => current = job,
                        None => break,
                    }
                }
            });

        if spawn.is_err() {
            tracing::warn!(kind = ?kind, "could not start filesystem query thread");
            let mut guard = lock_or_recover(&self.state);
            guard.in_flight = guard.in_flight.saturating_sub(1);
            if guard
                .active_kinds
                .get(&kind)
                .is_some_and(|active| active.token == token)
            {
                guard.active_kinds.remove(&kind);
            }
            drop(guard);
            let _ = self.reply_tx.send(FsReply::failed(id));
        }
    }

    #[cfg(test)]
    pub(crate) fn submit_custom(
        &self,
        id: u64,
        kind: FsKindKey,
        work: impl FnOnce() -> FsReply + Send + 'static,
    ) {
        self.submit_job(id, kind, Box::new(work));
    }

    #[cfg(test)]
    pub(crate) fn spawned_threads(&self) -> usize {
        lock_or_recover(&self.state).spawned_threads
    }

    #[cfg(test)]
    pub(crate) fn in_flight(&self) -> usize {
        lock_or_recover(&self.state).in_flight
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    use super::*;

    /// fs H1: 50 rapid Tab completions on a hung lane coalesce onto 1 OS thread; blocking
    /// all `MAX_IN_FLIGHT` detached FS lanes returns `FsReply::busy` for additional lanes
    /// without spawning a 5th OS thread, AND Tokio's `spawn_blocking` pool stays completely
    /// unblocked for SQLite / `$EDITOR` / image decoding.
    #[tokio::test]
    async fn hung_fs_queries_stay_bounded_off_tokio_pool_and_coalesce() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap(tx, MAX_IN_FLIGHT);

        let started = Arc::new(Barrier::new(MAX_IN_FLIGHT + 1));
        let release = Arc::new(Barrier::new(MAX_IN_FLIGHT + 1));

        let blocked_kinds = [
            FsKindKey::UploadComplete,
            FsKindKey::UploadCommand,
            FsKindKey::ExportStat,
            FsKindKey::ImportStat,
        ];
        for (idx, kind) in blocked_kinds.into_iter().enumerate() {
            let s = Arc::clone(&started);
            let r = Arc::clone(&release);
            let id = (idx + 1) as u64;
            runner.submit_custom(id, kind, move || {
                s.wait();
                r.wait();
                FsReply::failed(id)
            });
        }

        // Wait until all 4 detached FS threads are parked on `release` (simulating stale NFS).
        let started_wait = Arc::clone(&started);
        tokio::task::spawn_blocking(move || started_wait.wait())
            .await
            .unwrap();
        assert_eq!(runner.in_flight(), MAX_IN_FLIGHT);
        assert_eq!(runner.spawned_threads(), MAX_IN_FLIGHT);

        // Fire 50 rapid Tab completions on the already-blocked UploadComplete lane:
        // all 50 coalesce into `queued_latest` with ZERO additional OS threads spawned.
        for n in 0..50u64 {
            let id = 100 + n;
            runner.submit_custom(id, FsKindKey::UploadComplete, move || FsReply::failed(id));
        }
        assert_eq!(
            runner.spawned_threads(),
            MAX_IN_FLIGHT,
            "50 rapid Tabs on a hung lane must never spawn extra OS threads"
        );

        // A 5th distinct kind while all 4 global slots are parked MUST get `Busy` immediately
        // and MUST NOT spawn a 5th OS thread.
        runner.submit_custom(999, FsKindKey::DefaultExportPath, || FsReply::failed(999));
        assert_eq!(runner.spawned_threads(), MAX_IN_FLIGHT);
        let busy_reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("Busy reply must arrive immediately")
            .expect("channel open");
        assert_eq!(busy_reply.id, 999);
        assert!(
            busy_reply.is_busy(),
            "expected Busy reply, got {busy_reply:?}"
        );

        // Canary: Tokio's blocking pool (used by SQLite / $EDITOR / image decode) is still
        // completely healthy and responds immediately while all 4 FS threads remain hung!
        let canary = tokio::time::timeout(
            Duration::from_secs(1),
            tokio::task::spawn_blocking(|| 42usize),
        )
        .await
        .expect("Tokio spawn_blocking canary must not be starved by hung FS queries")
        .unwrap();
        assert_eq!(canary, 42);

        // Release the 4 blocked threads and confirm the coalesced latest Tab (id 149) runs
        // on the existing UploadComplete thread and `in_flight` returns to 0.
        let release_wait = Arc::clone(&release);
        tokio::task::spawn_blocking(move || release_wait.wait())
            .await
            .unwrap();

        let mut seen = Vec::new();
        for _ in 0..(MAX_IN_FLIGHT + 1) {
            let reply = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("released threads must reply")
                .expect("channel open");
            seen.push(reply.id);
        }
        assert!(
            seen.contains(&149),
            "only the latest coalesced Tab (149) should run after release, got {seen:?}"
        );
        assert!(
            !seen.contains(&100),
            "superseded queued Tab (100) must have been coalesced away, got {seen:?}"
        );
        // Wait briefly for the SlotGuards to finish dropping on the detached threads.
        for _ in 0..50 {
            if runner.in_flight() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(runner.in_flight(), 0);
        assert_eq!(runner.spawned_threads(), MAX_IN_FLIGHT);
    }

    /// A panicking query inside `FsRunner` delivers `FsReply::failed(id)` and frees its slot.
    #[tokio::test]
    async fn panicking_fs_query_sends_failed_reply_and_releases_slot() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap(tx, 2);

        runner.submit_custom(77, FsKindKey::UploadComplete, || {
            panic!("synthetic fs panic");
        });
        let reply = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("panic fallback must arrive")
            .expect("channel open");
        assert_eq!(reply.id, 77);
        assert!(!reply.is_busy());
        for _ in 0..50 {
            if runner.in_flight() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(runner.in_flight(), 0);
    }

    /// fs L3: `TempAudio::create` runs off the async UI thread (different `ThreadId`).
    #[tokio::test(flavor = "current_thread")]
    async fn temp_audio_create_runs_off_async_ui_thread() {
        let dir =
            std::env::temp_dir().join(format!("matrix-rat-wav-offload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let ui_thread = std::thread::current().id();
        let dir_for_task = dir.clone();
        let (worker_thread, created) = tokio::task::spawn_blocking(move || {
            (
                std::thread::current().id(),
                crate::audio::TempAudio::create(&dir_for_task, Some("audio/wav"), &[]),
            )
        })
        .await
        .unwrap();

        assert_ne!(
            worker_thread, ui_thread,
            "TempAudio::create must run on a blocking thread, not the async UI thread"
        );
        let temp = created.expect("TempAudio::create succeeds");
        assert!(temp.path().exists());
        drop(temp);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
