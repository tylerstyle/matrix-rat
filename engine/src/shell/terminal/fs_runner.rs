//! Dedicated detached-thread runner for background filesystem queries.
//!
//! Filesystem calls against user paths (`/upload`, avatar fields, key export/import,
//! pasted paths, download folder stat) MUST NOT run on Tokio's blocking pool: a stale
//! hard-mounted NFS/SSHFS share parks OS threads in uninterruptible sleep, which would
//! starve SQLite store calls, `$EDITOR`, image decoding, and runtime shutdown.
//!
//! Instead, queries run on detached `std::thread`s capped globally at [`MAX_IN_FLIGHT`]:
//! - Hung state is keyed by **mount point / folder** (resolved from Linux
//!   `/proc/self/mountinfo` read on detached OS threads — never on async threads and
//!   never touching target paths — refined to individual shares under `gvfs`/`kio-fuse`,
//!   with symlinks resolved component-by-component on the detached thread, falling back to
//!   the first two path components), NOT by [`FsKindKey`].
//! - For multi-path queries, the thread updates `current_key` right before touching each
//!   path, so a timeout marks ONLY the folder/mount that actually failed to answer — never
//!   healthy sibling folders named by the same query.
//! - Once a lane outlives its timeout (presumed hung on a dead folder/mount), its hung
//!   key moves into `hung_threads` until that thread eventually exits, its kind lane is
//!   freed, and any healthy job queued behind it is relaunched on a fresh lane within
//!   [`MAX_IN_FLIGHT`].
//! - Any query of ANY kind whose target path(s) fall under a currently hung mount/folder
//!   key immediately receives [`FsReply::hung`] with zero threads spawned and zero global
//!   slots consumed (one slot per dead folder after its first timeout).
//! - For live (non-hung) lanes, newer queries of the same kind replace a single
//!   `queued_latest` slot and run on that same thread without spawning another OS thread.
//! - Once `in_flight` reaches [`MAX_IN_FLIGHT`] across distinct lanes, new queries on
//!   healthy paths receive [`FsReply::busy`] immediately.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc::UnboundedSender;

use crate::app::{FsKindKey, FsQuery, FsReply};
use crate::locks::lock_or_recover;
use crate::time::Instant;
use crate::user_fs::{
    MountEntry, read_mount_points, resolve_mount_key, resolve_mount_keys, resolve_symlinks_bounded,
};

/// Maximum number of detached OS threads allowed to run user-path filesystem queries
/// concurrently across all query kinds and hung mounts.
pub(crate) const MAX_IN_FLIGHT: usize = 4;

type JobFn = Box<dyn FnOnce(&dyn Fn(), &dyn Fn(&Path)) -> FsReply + Send + 'static>;

struct ActiveLane {
    token: u64,
    started_at: Instant,
    timeout: Duration,
    mount_keys: Vec<PathBuf>,
    /// The single mount/folder key currently being touched on disk (updated right before
    /// each open/stat/read_dir), so multi-path queries mark only the hung folder on timeout.
    current_key: Option<PathBuf>,
}

struct QueuedJob {
    id: u64,
    target_paths: Vec<PathBuf>,
    job: JobFn,
}

#[derive(Default)]
struct RunnerState {
    in_flight: usize,
    next_token: u64,
    mounts: Vec<MountEntry>,
    active_kinds: HashMap<FsKindKey, ActiveLane>,
    /// Detached threads that outlived their timeout, keyed by `token -> mount_keys`.
    /// Entries stay until the parked OS thread exits and drops its slot.
    hung_threads: HashMap<u64, Vec<PathBuf>>,
    queued_latest: HashMap<FsKindKey, QueuedJob>,
    #[cfg(test)]
    spawned_threads: usize,
    /// Optional test hook pausing a worker thread in the exact window between releasing
    /// its lane/slot (`break`) and running `SlotGuard::drop`.
    #[cfg(test)]
    pause_before_slot_drop: Option<(Arc<std::sync::Barrier>, Arc<std::sync::Barrier>)>,
}

impl RunnerState {
    fn is_key_hung(&self, keys: &[PathBuf]) -> bool {
        !keys.is_empty()
            && self
                .hung_threads
                .values()
                .any(|hung_keys| keys.iter().any(|k| hung_keys.contains(k)))
    }

    /// Promotes any active lane that has outlived its phase timeout into `hung_threads`
    /// (recording only the currently touched folder/mount if known), freeing
    /// `active_kinds[kind]`. Queued jobs targeting a hung mount get immediate `Hung`
    /// replies; queued jobs targeting healthy paths are returned to relaunch on a fresh
    /// lane instead of failing.
    fn promote_timed_out_lanes(
        &mut self,
        now: Instant,
    ) -> (Vec<FsReply>, Vec<(FsKindKey, QueuedJob)>) {
        let mut timed_out = Vec::new();
        for (&kind, lane) in &self.active_kinds {
            if now.saturating_duration_since(lane.started_at) >= lane.timeout {
                timed_out.push(kind);
            }
        }
        let mut hung_replies = Vec::new();
        let mut relaunch = Vec::new();
        for kind in timed_out {
            let Some(lane) = self.active_kinds.remove(&kind) else {
                continue;
            };
            let hung_keys = match lane.current_key {
                Some(key) => vec![key],
                None => lane.mount_keys,
            };
            self.hung_threads.insert(lane.token, hung_keys);
            if let Some(queued) = self.queued_latest.remove(&kind) {
                let queued_keys = resolve_mount_keys(&queued.target_paths, &self.mounts);
                if self.is_key_hung(&queued_keys) {
                    hung_replies.push(FsReply::hung(queued.id));
                } else {
                    relaunch.push((kind, queued));
                }
            }
        }
        (hung_replies, relaunch)
    }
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
    /// Set `true` inside the same mutex critical section that removes `active_kinds`,
    /// clears `hung_threads`, and decrements `in_flight` on normal exit, so `Drop` only
    /// cleans up on abnormal unwind and leaves zero transient `Busy` gap.
    slot_released: bool,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        if self.slot_released {
            return;
        }
        let orphaned_id = {
            let mut guard = lock_or_recover(&self.state);
            guard.in_flight = guard.in_flight.saturating_sub(1);
            guard.hung_threads.remove(&self.token);
            if guard
                .active_kinds
                .get(&self.kind)
                .is_some_and(|active| active.token == self.token)
            {
                guard.active_kinds.remove(&self.kind);
                guard.queued_latest.remove(&self.kind).map(|q| q.id)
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

    fn timeout_for(&self, kind: FsKindKey) -> Duration {
        #[cfg(test)]
        if let Some(override_timeout) = self.timeout_override {
            return override_timeout;
        }
        kind.timeout()
    }

    pub(crate) fn submit(&self, query: FsQuery) {
        let id = query.id;
        let kind = query.kind_key();
        let target_paths = query.target_paths();
        self.submit_job(
            id,
            kind,
            target_paths,
            Box::new(move |on_avatar_decoding, on_touch_path| {
                query.run_with_hooks(on_avatar_decoding, on_touch_path)
            }),
        );
    }

    /// Promotes any active lane past its timeout and relaunches healthy jobs queued behind
    /// it even when no new query is submitted.
    pub(crate) fn promote_expired(&self) {
        let now = Instant::now();
        let (hung_replies, relaunch) = lock_or_recover(&self.state).promote_timed_out_lanes(now);
        for reply in hung_replies {
            let _ = self.reply_tx.send(reply);
        }
        for (kind, queued) in relaunch {
            self.submit_job(queued.id, kind, queued.target_paths, queued.job);
        }
    }

    fn submit_job(&self, id: u64, kind: FsKindKey, target_paths: Vec<PathBuf>, job: JobFn) {
        let lane_timeout = self.timeout_for(kind);
        let now = Instant::now();
        let (spawn_payload, hung_replies, relaunch, immediate_reply) = {
            let mut guard = lock_or_recover(&self.state);
            let (hung_replies, relaunch) = guard.promote_timed_out_lanes(now);
            let keys = resolve_mount_keys(&target_paths, &guard.mounts);

            // Hung tracking is per mount/folder across ALL kinds: any query targeting a
            // hung mount gets `Hung` immediately with zero threads spawned and zero extra
            // global slots consumed (one slot per dead folder after its first timeout).
            if guard.is_key_hung(&keys) {
                (None, hung_replies, relaunch, Some(FsReply::hung(id)))
            } else if guard.active_kinds.contains_key(&kind) {
                // Live (non-timed-out) lane for this kind: coalesce onto the existing thread.
                guard.queued_latest.insert(
                    kind,
                    QueuedJob {
                        id,
                        target_paths,
                        job,
                    },
                );
                (None, hung_replies, relaunch, None)
            } else if guard.in_flight >= self.max_in_flight {
                (None, hung_replies, relaunch, Some(FsReply::busy(id)))
            } else {
                guard.next_token += 1;
                let token = guard.next_token;
                guard.in_flight += 1;
                #[cfg(test)]
                {
                    guard.spawned_threads += 1;
                }
                guard.active_kinds.insert(
                    kind,
                    ActiveLane {
                        token,
                        started_at: now,
                        timeout: lane_timeout,
                        mount_keys: keys,
                        current_key: None,
                    },
                );
                guard.queued_latest.remove(&kind);
                (
                    Some((token, target_paths, job)),
                    hung_replies,
                    relaunch,
                    None,
                )
            }
        };

        for reply in hung_replies {
            let _ = self.reply_tx.send(reply);
        }
        // Relaunch any healthy job that had been queued behind a just-promoted hung lane
        // (skipping `kind` if the newly submitted query just superseded it on a fresh lane).
        let fresh_kind_spawned = spawn_payload.is_some();
        for (r_kind, queued) in relaunch {
            if fresh_kind_spawned && r_kind == kind {
                // Superseded by the newer query of the same kind: the UI already dropped
                // the older slot ID, so no extra thread is needed.
                continue;
            }
            self.submit_job(queued.id, r_kind, queued.target_paths, queued.job);
        }
        if let Some(reply) = immediate_reply {
            let _ = self.reply_tx.send(reply);
            return;
        }
        let Some((token, target_paths, job)) = spawn_payload else {
            return;
        };

        let state = Arc::clone(&self.state);
        let reply_tx = self.reply_tx.clone();
        let decode_timeout = crate::app::AVATAR_PREPARE_TIMEOUT;
        let spawn = std::thread::Builder::new()
            .name("matrix-rat-fs".to_owned())
            .spawn(move || {
                let mut slot = SlotGuard {
                    state: Arc::clone(&state),
                    reply_tx: reply_tx.clone(),
                    kind,
                    token,
                    slot_released: false,
                };
                let mut current = (id, target_paths, job);
                loop {
                    let (cur_id, cur_paths, cur_job) = current;
                    // Refresh Linux `/proc/self/mountinfo` off async threads right before
                    // touching `cur_paths`, so if this job hangs we record its exact mount.
                    let mounts = read_mount_points();
                    if !mounts.is_empty() {
                        let resolved = resolve_mount_keys(&cur_paths, &mounts);
                        let mut guard = lock_or_recover(&state);
                        guard.mounts = mounts.clone();
                        if let Some(active) = guard.active_kinds.get_mut(&kind)
                            && active.token == token
                        {
                            active.mount_keys = resolved;
                            active.current_key = None;
                        }
                    }

                    let progress_state = Arc::clone(&state);
                    let progress_tx = reply_tx.clone();
                    let on_avatar_decoding = move || {
                        {
                            let mut guard = lock_or_recover(&progress_state);
                            if let Some(active) = guard.active_kinds.get_mut(&kind)
                                && active.token == token
                            {
                                active.started_at = Instant::now();
                                active.timeout = decode_timeout;
                            }
                        }
                        let _ = progress_tx.send(FsReply::avatar_decoding(cur_id));
                    };

                    let touch_state = Arc::clone(&state);
                    let touch_mounts = mounts;
                    let on_touch_path = move |path: &Path| {
                        // Record the lexical mount/folder key FIRST (in case symlink
                        // resolution itself hangs on the link's parent folder), then
                        // refine to the symlink target's mount key.
                        let lexical_key = resolve_mount_key(path, &touch_mounts);
                        {
                            let mut guard = lock_or_recover(&touch_state);
                            if let Some(active) = guard.active_kinds.get_mut(&kind)
                                && active.token == token
                            {
                                active.current_key = Some(lexical_key);
                            }
                        }
                        let resolved_path = resolve_symlinks_bounded(path);
                        let target_key = resolve_mount_key(&resolved_path, &touch_mounts);
                        let mut guard = lock_or_recover(&touch_state);
                        if let Some(active) = guard.active_kinds.get_mut(&kind)
                            && active.token == token
                        {
                            active.current_key = Some(target_key);
                        }
                    };

                    let reply = match crate::crash::catch_unwind_sync(move || {
                        cur_job(&on_avatar_decoding, &on_touch_path)
                    }) {
                        Ok(reply) => reply,
                        Err(_) => {
                            tracing::warn!(kind = ?kind, "filesystem query thread panicked");
                            FsReply::failed(cur_id)
                        }
                    };
                    let _ = reply_tx.send(reply);

                    let mut queued_hung_reply = None;
                    let next = {
                        let mut guard = lock_or_recover(&state);
                        if guard
                            .active_kinds
                            .get(&kind)
                            .is_some_and(|active| active.token == token)
                        {
                            if let Some(queued) = guard.queued_latest.remove(&kind) {
                                let resolved =
                                    resolve_mount_keys(&queued.target_paths, &guard.mounts);
                                if guard.is_key_hung(&resolved) {
                                    queued_hung_reply = Some(FsReply::hung(queued.id));
                                    guard.active_kinds.remove(&kind);
                                    guard.hung_threads.remove(&token);
                                    guard.in_flight = guard.in_flight.saturating_sub(1);
                                    slot.slot_released = true;
                                    None
                                } else {
                                    if let Some(active) = guard.active_kinds.get_mut(&kind) {
                                        active.started_at = Instant::now();
                                        active.timeout = lane_timeout;
                                        active.mount_keys = resolved;
                                        active.current_key = None;
                                    }
                                    Some((queued.id, queued.target_paths, queued.job))
                                }
                            } else {
                                // Release lane, hung entry, and `in_flight` inside the SAME
                                // critical section before breaking out so neither a same-kind
                                // submit nor another kind at cap sees a transient Busy gap.
                                guard.active_kinds.remove(&kind);
                                guard.hung_threads.remove(&token);
                                guard.in_flight = guard.in_flight.saturating_sub(1);
                                slot.slot_released = true;
                                None
                            }
                        } else {
                            // Promoted to `hung_threads` while running; now finally unblocked!
                            guard.hung_threads.remove(&token);
                            guard.in_flight = guard.in_flight.saturating_sub(1);
                            slot.slot_released = true;
                            None
                        }
                    };
                    if let Some(reply) = queued_hung_reply {
                        let _ = reply_tx.send(reply);
                    }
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
            guard.hung_threads.remove(&token);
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
    pub(crate) fn submit_custom_paths(
        &self,
        id: u64,
        kind: FsKindKey,
        paths: Vec<PathBuf>,
        work: impl FnOnce() -> FsReply + Send + 'static,
    ) {
        self.submit_job(id, kind, paths, Box::new(move |_, _| work()));
    }

    #[cfg(test)]
    pub(crate) fn submit_custom_paths_with_touch(
        &self,
        id: u64,
        kind: FsKindKey,
        paths: Vec<PathBuf>,
        work: impl FnOnce(&dyn Fn(&Path)) -> FsReply + Send + 'static,
    ) {
        self.submit_job(id, kind, paths, Box::new(move |_, on_touch| work(on_touch)));
    }

    #[cfg(test)]
    pub(crate) fn submit_custom(
        &self,
        id: u64,
        kind: FsKindKey,
        work: impl FnOnce() -> FsReply + Send + 'static,
    ) {
        let default_path = PathBuf::from(format!("/mnt/lane-{kind:?}/item"));
        self.submit_custom_paths(id, kind, vec![default_path], work);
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

    /// 50 rapid Tab completions on a hung lane coalesce onto 1 OS thread; blocking all
    /// `MAX_IN_FLIGHT` detached FS lanes returns `FsReply::busy` for additional healthy
    /// lanes without spawning a 5th OS thread, AND Tokio's `spawn_blocking` pool stays
    /// completely unblocked.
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

        // Wait until all 4 detached FS threads are parked on `release`.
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

        // A 5th distinct healthy kind while all 4 global slots are parked gets `Busy`.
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

        // Canary: Tokio's blocking pool stays completely healthy while all 4 FS threads hang.
        let canary = tokio::time::timeout(
            Duration::from_secs(1),
            tokio::task::spawn_blocking(|| 42usize),
        )
        .await
        .expect("Tokio spawn_blocking canary must not be starved by hung FS queries")
        .unwrap();
        assert_eq!(canary, 42);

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

    /// Hung tracking is keyed by mount/folder rather than query kind:
    /// - Hanging kind A on `/mnt/dead/a.txt` and resubmitting kind A on `/mnt/dead/b.txt`
    ///   5 times replies `Hung` immediately with NO extra threads (`in_flight == 1`).
    /// - Submitting the SAME kind A on a healthy temp dir still runs and succeeds!
    /// - Submitting a DIFFERENT kind B on `/mnt/dead/c.txt` immediately replies `Hung`
    ///   with NO extra threads, so one dead folder holds at most 1 global slot across all kinds.
    #[tokio::test]
    async fn hung_folder_blocks_all_kinds_on_dead_mount_while_same_kind_runs_on_healthy_path() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));

        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let s = Arc::clone(&started);
        let r = Arc::clone(&release);
        runner.submit_custom_paths(
            1,
            FsKindKey::UploadComplete,
            vec![PathBuf::from("/mnt/dead/a.txt")],
            move || {
                s.wait();
                r.wait();
                FsReply::failed(1)
            },
        );
        let started_wait = Arc::clone(&started);
        tokio::task::spawn_blocking(move || started_wait.wait())
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(40)).await;

        // 1. Resubmit kind A on `/mnt/dead` 5 times -> all reply `Hung`, 0 new threads!
        for n in 0..5u64 {
            let id = 10 + n;
            runner.submit_custom_paths(
                id,
                FsKindKey::UploadComplete,
                vec![PathBuf::from(format!("/mnt/dead/sub-{n}/file.txt"))],
                move || FsReply::failed(id),
            );
            let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
                .await
                .expect("Hung reply must arrive immediately")
                .expect("channel open");
            assert_eq!(reply.id, id);
            assert!(reply.is_hung(), "expected Hung reply, got {reply:?}");
        }
        assert_eq!(runner.spawned_threads(), 1);
        assert_eq!(runner.in_flight(), 1);

        // 2. Submit SAME kind A on a healthy temp dir -> runs and succeeds!
        let healthy_path = std::env::temp_dir().join("healthy-fs-runner-file.txt");
        runner.submit_custom_paths(200, FsKindKey::UploadComplete, vec![healthy_path], || {
            FsReply::failed(200)
        });
        let healthy_reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("healthy path of same kind must still run while another mount is hung")
            .expect("channel open");
        assert_eq!(healthy_reply.id, 200);
        assert!(!healthy_reply.is_hung() && !healthy_reply.is_busy());
        for _ in 0..50 {
            if runner.in_flight() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(runner.in_flight(), 1);

        // 3. Submit DIFFERENT kind B on `/mnt/dead/c.txt` -> `Hung` immediately, 0 new threads!
        let threads_before_b = runner.spawned_threads();
        runner.submit_custom_paths(
            300,
            FsKindKey::ExportStat,
            vec![PathBuf::from("/mnt/dead/c.txt")],
            || FsReply::failed(300),
        );
        let dead_b = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("different kind on same hung mount must immediately reply Hung")
            .expect("channel open");
        assert_eq!(dead_b.id, 300);
        assert!(dead_b.is_hung(), "expected Hung for kind B on dead mount");
        assert_eq!(
            runner.spawned_threads(),
            threads_before_b,
            "kind B on dead mount must not spawn a thread"
        );
        assert_eq!(
            runner.in_flight(),
            1,
            "dead mount must hold at most 1 global slot across all kinds"
        );

        // Release the hung thread and confirm `/mnt/dead` recovers cleanly.
        let release_wait = Arc::clone(&release);
        tokio::task::spawn_blocking(move || release_wait.wait())
            .await
            .unwrap();
        let final_a = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("released hung thread replies")
            .expect("channel open");
        assert_eq!(final_a.id, 1);
        for _ in 0..50 {
            if runner.in_flight() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(runner.in_flight(), 0);
    }

    /// A same-kind query submitted in the exact window between a worker thread's loop
    /// `break` and `SlotGuard::drop` is never dropped, and `in_flight` is already freed
    /// before `break` so another kind at cap never sees a spurious `Busy`.
    #[tokio::test]
    async fn same_kind_submit_during_lane_exit_is_never_dropped_and_frees_slot_atomically() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap(tx, 1);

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

        // Even with max_in_flight == 1 while thread 1 is paused before Drop, `in_flight`
        // is already 0 so another kind succeeds immediately without spurious `Busy`!
        assert_eq!(runner.in_flight(), 0);
        runner.submit_custom(2, FsKindKey::ExportStat, || FsReply::failed(2));
        let resume_wait = Arc::clone(&resume_drop);
        tokio::task::spawn_blocking(move || resume_wait.wait())
            .await
            .unwrap();

        let second = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("job 2 submitted during lane exit must succeed without Busy or drop")
            .expect("channel open");
        assert_eq!(second.id, 2);
        assert!(!second.is_busy() && !second.is_hung());
    }

    /// A multi-path query that checks a healthy folder and then hangs on a dead mount
    /// marks ONLY the dead mount hung; a follow-up query targeting the healthy folder
    /// alone still runs and succeeds.
    #[tokio::test]
    async fn multi_path_hang_marks_only_the_hung_folder_not_healthy_siblings() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));

        let healthy = std::env::temp_dir().join("healthy-sibling-file.txt");
        let dead = PathBuf::from("/mnt/dead-multi/file.txt");
        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let s = Arc::clone(&started);
        let r = Arc::clone(&release);
        let h_clone = healthy.clone();
        let d_clone = dead.clone();

        runner.submit_custom_paths_with_touch(
            1,
            FsKindKey::SendAttachmentsCheck,
            vec![healthy.clone(), dead.clone()],
            move |on_touch| {
                on_touch(&h_clone);
                on_touch(&d_clone);
                s.wait();
                r.wait();
                FsReply::failed(1)
            },
        );
        let s_wait = Arc::clone(&started);
        tokio::task::spawn_blocking(move || s_wait.wait())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;

        // Dead path is refused immediately with Hung.
        runner.submit_custom_paths(2, FsKindKey::SendAttachmentsCheck, vec![dead], || {
            FsReply::failed(2)
        });
        let dead_reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(dead_reply.id, 2);
        assert!(dead_reply.is_hung());

        // Healthy sibling folder STILL runs and succeeds (not poisoned by the multi-path hang!).
        runner.submit_custom_paths(3, FsKindKey::SendAttachmentsCheck, vec![healthy], || {
            FsReply::failed(3)
        });
        let ok_reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ok_reply.id, 3);
        assert!(!ok_reply.is_hung() && !ok_reply.is_busy());

        let r_wait = Arc::clone(&release);
        tokio::task::spawn_blocking(move || r_wait.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }

    /// A healthy query queued behind a same-kind lane that then hangs is relaunched on a
    /// fresh lane once the hanging lane times out instead of being failed.
    #[tokio::test]
    async fn healthy_query_queued_behind_hanging_lane_runs_on_fresh_lane_after_timeout() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));

        let dead = PathBuf::from("/mnt/dead-queue/a.txt");
        let healthy = std::env::temp_dir().join("queued-healthy-file.txt");
        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let s = Arc::clone(&started);
        let r = Arc::clone(&release);
        let ran_healthy = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ran_flag = Arc::clone(&ran_healthy);

        runner.submit_custom_paths(1, FsKindKey::UploadComplete, vec![dead], move || {
            s.wait();
            r.wait();
            FsReply::failed(1)
        });
        let s_wait = Arc::clone(&started);
        tokio::task::spawn_blocking(move || s_wait.wait())
            .await
            .unwrap();

        // Queue a healthy same-kind query BEFORE the dead lane's timeout expires.
        runner.submit_custom_paths(2, FsKindKey::UploadComplete, vec![healthy], move || {
            ran_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            FsReply::failed(2)
        });

        // Once the dead lane passes its timeout, submitting another query promotes the
        // dead lane and relaunches queued job 2 on a fresh thread instead of failing it!
        tokio::time::sleep(Duration::from_millis(40)).await;
        runner.submit_custom_paths(
            3,
            FsKindKey::ExportStat,
            vec![std::env::temp_dir().join("other-trigger.txt")],
            || FsReply::failed(3),
        );

        let mut replies = Vec::new();
        for _ in 0..2 {
            let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
                .await
                .expect("queued healthy query and trigger query must both run")
                .unwrap();
            assert!(!reply.is_hung() && !reply.is_busy());
            replies.push(reply.id);
        }
        assert!(
            replies.contains(&2),
            "queued healthy query (id 2) must run after hanging lane promotes, got {replies:?}"
        );
        assert!(
            ran_healthy.load(std::sync::atomic::Ordering::SeqCst),
            "queued healthy closure must actually execute on the relaunched lane"
        );

        let r_wait = Arc::clone(&release);
        tokio::task::spawn_blocking(move || r_wait.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }
}
