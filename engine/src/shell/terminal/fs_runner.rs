//! Dedicated detached-thread runner for background filesystem queries (`fs H1`).
//!
//! Filesystem calls against user paths (`/upload`, avatar fields, key export/import,
//! pasted paths, download folder stat) MUST NOT run on Tokio's `INTERACTIVE_BLOCKING`
//! pool: a stale hard-mounted NFS/SSHFS share parks OS threads in uninterruptible sleep,
//! which would starve SQLite store calls, `$EDITOR`, image decoding, and runtime shutdown.
//!
//! Instead, queries run on detached `std::thread`s capped at [`MAX_IN_FLIGHT`] globally
//! and strictly **at most one thread per [`FsKindKey`]** (`Pass B N5`):
//! - While a thread for a given kind is still within that kind's timeout, newer queries of
//!   the same kind replace a single queued-latest slot and run on that same thread without
//!   spawning another OS thread.
//! - Once a kind's thread outlives its timeout (presumed hung on a dead folder/mount), new
//!   queries of that SAME kind immediately receive [`FsReply::hung`] without spawning a
//!   replacement thread or taking another global slot, so one dead folder holds at most 1
//!   slot for the entire session and other kinds keep running.
//! - A thread that hangs forever keeps counting against `in_flight` until it actually exits,
//!   so a dead mount can never spawn unbounded OS threads.
//! - Once `in_flight` reaches [`MAX_IN_FLIGHT`] across distinct lanes, new queries receive
//!   [`FsReply::busy`] immediately so the UI surfaces a truthful error instead of hanging.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
#[cfg(test)]
use std::time::Duration;

use tokio::sync::mpsc::UnboundedSender;

use crate::app::{FsKindKey, FsQuery, FsReply};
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
    /// Optional test hook pausing a worker thread in the exact window between exiting its
    /// loop (`break`) and running `SlotGuard::drop` (`Pass B N9`).
    #[cfg(test)]
    pause_before_slot_drop: Option<(Arc<std::sync::Barrier>, Arc<std::sync::Barrier>)>,
}

/// Bounded detached-thread dispatcher for [`FsQuery`].
pub(crate) struct FsRunner {
    state: Arc<Mutex<RunnerState>>,
    reply_tx: UnboundedSender<FsReply>,
    max_in_flight: usize,
    #[cfg(test)]
    timeout_override: Option<Duration>,
}

struct SlotGuard {
    state: Arc<Mutex<RunnerState>>,
    reply_tx: UnboundedSender<FsReply>,
    kind: FsKindKey,
    token: u64,
    /// Set `true` inside the same mutex critical section that removes `active_kinds`
    /// before `break`, so `Drop` only decrements `in_flight` and can never race with or
    /// discard a newly submitted job (`Pass B N9`).
    lane_released: bool,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        let orphaned_id = {
            let mut guard = lock_or_recover(&self.state);
            guard.in_flight = guard.in_flight.saturating_sub(1);
            if !self.lane_released
                && guard
                    .active_kinds
                    .get(&self.kind)
                    .is_some_and(|active| active.token == self.token)
            {
                guard.active_kinds.remove(&self.kind);
                guard.queued_latest.remove(&self.kind).map(|(id, _)| id)
            } else {
                None
            }
        };
        if let Some(id) = orphaned_id {
            let _ = self.reply_tx.send(FsReply::failed(id));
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
            #[cfg(test)]
            timeout_override: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_cap_and_timeout(
        reply_tx: UnboundedSender<FsReply>,
        max_in_flight: usize,
        timeout: Duration,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(RunnerState::default())),
            reply_tx,
            max_in_flight: max_in_flight.max(1),
            timeout_override: Some(timeout),
        }
    }

    fn timeout_for(&self, kind: FsKindKey) -> std::time::Duration {
        #[cfg(test)]
        if let Some(override_timeout) = self.timeout_override {
            return override_timeout;
        }
        kind.timeout()
    }

    pub(crate) fn submit(&self, query: FsQuery) {
        let id = query.id;
        let kind = query.kind_key();
        self.submit_job(id, kind, Box::new(move || query.run()));
    }

    fn submit_job(&self, id: u64, kind: FsKindKey, job: JobFn) {
        let lane_timeout = self.timeout_for(kind);
        let token = {
            let mut guard = lock_or_recover(&self.state);
            if let Some(active) = guard.active_kinds.get(&kind) {
                if active.started_at.elapsed() < lane_timeout {
                    // Latest-input coalescing on the same lane: no second OS thread.
                    guard.queued_latest.insert(kind, (id, job));
                    return;
                }
                // Pass B N5: at most ONE OS thread per `FsKindKey`, hung or not. Once
                // this kind's thread outlived its timeout (likely wedged on a dead mount),
                // refuse immediately with `Hung` without spawning a replacement thread or
                // consuming another global slot, so other kinds keep running.
                drop(guard);
                let _ = self.reply_tx.send(FsReply::hung(id));
                return;
            }
            if guard.in_flight >= self.max_in_flight {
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
                let mut slot = SlotGuard {
                    state: Arc::clone(&state),
                    reply_tx: reply_tx.clone(),
                    kind,
                    token,
                    lane_released: false,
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
                                // Pass B N9: release `active_kinds` inside the SAME lock
                                // before breaking out so a concurrent same-kind submit
                                // immediately sees the lane free and spawns cleanly
                                // instead of queuing behind an exiting thread.
                                guard.active_kinds.remove(&kind);
                                slot.lane_released = true;
                                None
                            }
                        } else {
                            slot.lane_released = true;
                            None
                        }
                    };
                    match next {
                        Some(job) => current = job,
                        None => break,
                    }
                }
                #[cfg(test)]
                {
                    let hook = lock_or_recover(&state).pause_before_slot_drop.take();
                    if let Some((at_break, resume_drop)) = hook {
                        at_break.wait();
                        resume_drop.wait();
                    }
                }
                drop(slot);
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

    /// Pass B N5: one dead folder holds AT MOST ONE OS thread / global slot forever.
    /// Resubmitting the same hung kind 5 times after its timeout immediately replies
    /// `FsReply::hung` without spawning extra threads or consuming global slots, while a
    /// distinct kind B still runs and succeeds cleanly!
    #[tokio::test]
    async fn hung_kind_holds_at_most_one_slot_and_other_kinds_still_run() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));

        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let s = Arc::clone(&started);
        let r = Arc::clone(&release);
        runner.submit_custom(1, FsKindKey::UploadComplete, move || {
            s.wait();
            r.wait();
            FsReply::failed(1)
        });
        let started_wait = Arc::clone(&started);
        tokio::task::spawn_blocking(move || started_wait.wait())
            .await
            .unwrap();

        // Wait past the configured lane timeout so UploadComplete is presumed hung.
        tokio::time::sleep(Duration::from_millis(40)).await;

        // Resubmit UploadComplete 5 times past timeout -> each MUST reply `Hung`
        // immediately, spawned_threads MUST stay 1, and in_flight MUST stay 1!
        for n in 0..5u64 {
            let id = 10 + n;
            runner.submit_custom(id, FsKindKey::UploadComplete, move || FsReply::failed(id));
            let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
                .await
                .expect("Hung reply must arrive immediately")
                .expect("channel open");
            assert_eq!(reply.id, id);
            assert!(reply.is_hung(), "expected Hung reply, got {reply:?}");
        }
        assert_eq!(
            runner.spawned_threads(),
            1,
            "hung kind must NEVER spawn replacement threads (N5)"
        );
        assert_eq!(
            runner.in_flight(),
            1,
            "hung kind must hold at most 1 global slot (N5)"
        );

        // Kind B (`ExportStat`) STILL runs and completes normally!
        runner.submit_custom(99, FsKindKey::ExportStat, || FsReply::failed(99));
        let other = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("distinct kind B must still run while kind A is hung (N5)")
            .expect("channel open");
        assert_eq!(other.id, 99);
        assert!(!other.is_busy() && !other.is_hung());

        // Release kind A cleanly.
        let release_wait = Arc::clone(&release);
        tokio::task::spawn_blocking(move || release_wait.wait())
            .await
            .unwrap();
        let final_a = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("released kind A thread replies")
            .expect("channel open");
        assert_eq!(final_a.id, 1);
    }

    /// Pass B N9: a same-kind query submitted in the exact window between a worker thread's
    /// loop `break` and `SlotGuard::drop` MUST NEVER be deleted by `SlotGuard::drop` and
    /// must still run and deliver its reply!
    #[tokio::test]
    async fn same_kind_submit_during_lane_exit_is_never_dropped() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap(tx, MAX_IN_FLIGHT);

        let at_break = Arc::new(Barrier::new(2));
        let resume_drop = Arc::new(Barrier::new(2));
        lock_or_recover(&runner.state).pause_before_slot_drop =
            Some((Arc::clone(&at_break), Arc::clone(&resume_drop)));

        runner.submit_custom(1, FsKindKey::UploadComplete, || FsReply::failed(1));
        let first = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("first job replies")
            .expect("channel open");
        assert_eq!(first.id, 1);

        // Park the exiting worker thread right between `break` and `SlotGuard::drop`.
        let at_break_wait = Arc::clone(&at_break);
        tokio::task::spawn_blocking(move || at_break_wait.wait())
            .await
            .unwrap();

        // Submit a same-kind job during that exact window, then let the first thread drop
        // its SlotGuard! On the old code, SlotGuard::drop deleted `queued_latest` and job 2
        // vanished forever.
        runner.submit_custom(2, FsKindKey::UploadComplete, || FsReply::failed(2));
        let resume_wait = Arc::clone(&resume_drop);
        tokio::task::spawn_blocking(move || resume_wait.wait())
            .await
            .unwrap();

        let second = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("job 2 submitted during lane exit must NOT be dropped (N9)")
            .expect("channel open");
        assert_eq!(second.id, 2);
        assert!(!second.is_busy() && !second.is_hung());
    }
}
