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
//!   path, and again after each symlink hop, so a timeout marks ONLY the folder/mount that
//!   actually failed to answer — never healthy sibling folders named by the same query,
//!   nor the folder holding a link whose target hung.
//! - Links walked are remembered ([`LinkAliases`]), so a later query through the same link
//!   is checked against its target's key before any thread is started.
//! - Once a lane outlives its timeout (presumed hung on a dead folder/mount), its hung
//!   key moves into `hung_threads` until that thread eventually exits, its lane is
//!   freed, and any healthy job queued behind it is relaunched on a fresh lane within
//!   [`MAX_IN_FLIGHT`].
//! - Any query of ANY kind whose target path(s) fall under a currently hung mount/folder
//!   key immediately receives [`FsReply::hung`] with zero threads spawned and zero global
//!   slots consumed (one slot per dead folder after its first timeout).
//! - A newer query of a kind waits behind a live lane of that kind only when it names the
//!   same folders, and the lane is not stuck in another folder than the query's paths
//!   lead to, by their own text or through a link walked before (it replaces that lane's
//!   single queued job and runs on the same thread); otherwise it gets a lane of its own,
//!   so a healthy folder never waits behind one that does not answer. The app waits for
//!   one answer a kind, so a newer query drops any older one of its kind still queued.
//! - Once `in_flight` reaches [`MAX_IN_FLIGHT`] across all lanes, new queries on
//!   healthy paths receive [`FsReply::busy`] immediately.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc::UnboundedSender;

use crate::app::{FsKindKey, FsQuery, FsReply};
use crate::locks::lock_or_recover;
use crate::time::Instant;
use crate::user_fs::{
    LinkAliases, MountEntry, normalize_lexical, read_mount_points, resolve_mount_key,
    resolve_mount_keys, resolve_symlinks_keyed,
};

/// Why a job stopped where it stood: a link it walked leads where a thread already hangs.
struct HungTarget;

/// Ends the job that walks a link into a mount or folder already marked as not answering,
/// before it touches anything there. The readers that call the touch hook know nothing of
/// the runner, and would go on into the target with their own call; an unwind ends them
/// where they stand, and `resume_unwind` does it without the panic hook (no crash note).
/// The runner catches it and answers [`FsReply::hung`].
fn refuse_hung_target() -> ! {
    std::panic::resume_unwind(Box::new(HungTarget))
}

/// Maximum number of detached OS threads allowed to run user-path filesystem queries
/// concurrently across all query kinds and hung mounts.
pub(crate) const MAX_IN_FLIGHT: usize = 4;

/// A query's work, given the hooks of [`FsQuery::run_with_hooks`]: the file that opened,
/// the path about to be touched, whether a link may be followed. The touch hook may
/// unwind ([`refuse_hung_target`]), so the work calls it with no lock held, outside any
/// `catch_unwind`, on its own thread, never a scoped one.
type JobFn = Box<
    dyn FnOnce(&dyn Fn(&Path), &dyn Fn(&Path), &dyn Fn(&Path) -> bool) -> FsReply + Send + 'static,
>;

struct ActiveLane {
    kind: FsKindKey,
    started_at: Instant,
    timeout: Duration,
    /// The lexical keys of the paths the current job names (compared with a newer
    /// query's to decide whether it may wait on this lane).
    mount_keys: Vec<PathBuf>,
    /// The single mount/folder key currently being touched on disk (updated right before
    /// each open/stat/read_dir and after each symlink hop), so a timeout marks only the
    /// folder that did not answer.
    current_key: Option<PathBuf>,
    /// The newest query of this kind for the same folders, run next on this lane's thread.
    queued: Option<QueuedJob>,
    /// Once the current job's file opened (an avatar's, whose start is now read): that
    /// file, lexically. Its folder answers, so a read that outlives the lane is slow and
    /// marks nothing as hung, and no query waits behind it; the same file is not read a
    /// second time beside it.
    reading: Option<PathBuf>,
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
    aliases: LinkAliases,
    /// Live lanes by the token of their thread.
    lanes: HashMap<u64, ActiveLane>,
    /// Detached threads that outlived their timeout, keyed by `token -> mount_keys`.
    /// Entries stay until the parked OS thread exits and drops its slot.
    hung_threads: HashMap<u64, Vec<PathBuf>>,
    /// Of those, the ones that outlived it reading a file that opened: their kind and
    /// that file, until the thread exits.
    reading_threads: HashMap<u64, (FsKindKey, PathBuf)>,
    #[cfg(test)]
    spawned_threads: usize,
    /// Optional test hook pausing a worker thread in the exact window between releasing
    /// its lane/slot (`break`) and running `SlotGuard::drop`.
    #[cfg(test)]
    pause_before_slot_drop: Option<(Arc<std::sync::Barrier>, Arc<std::sync::Barrier>)>,
    /// Mount table the threads use instead of `/proc/self/mountinfo`.
    #[cfg(test)]
    mounts_override: Option<Vec<MountEntry>>,
    /// Holds a thread right after its first symlink hop (as a walk that hangs inside a
    /// dead target would), until the test lets it go.
    #[cfg(test)]
    pause_after_hop: Option<(Arc<std::sync::Barrier>, Arc<std::sync::Barrier>)>,
}

impl RunnerState {
    fn is_key_hung(&self, keys: &[PathBuf]) -> bool {
        !keys.is_empty()
            && self
                .hung_threads
                .values()
                .any(|hung_keys| keys.iter().any(|k| hung_keys.contains(k)))
    }

    /// Whether any of `paths` lies under a hung mount/folder: by its own key, or by the
    /// key of where a link it lies under leads.
    fn paths_hung(&self, paths: &[PathBuf], lexical: &[PathBuf]) -> bool {
        if self.is_key_hung(lexical) {
            return true;
        }
        let through_links: Vec<PathBuf> = paths
            .iter()
            .filter_map(|path| self.aliases.target_key(path, &self.mounts))
            .collect();
        self.is_key_hung(&through_links)
    }

    /// Whether a query of `kind` for `paths` would read a file that a lane or a thread
    /// of that kind still reads after it opened: whether any of its paths is that file.
    /// Not whether the two share a path: an unquoted path with spaces brings each of its
    /// words as a candidate too, which two pictures of one folder share
    /// (`/home/u/My Pictures/a.jpg` and `.../b.jpg` both bring `/home/u/My`), while the
    /// file that opened is the one the text names. The same file written another way
    /// (quoted, or not) is the same file.
    fn still_reads(&self, kind: FsKindKey, paths: &[PathBuf]) -> bool {
        let wanted: Vec<PathBuf> = paths.iter().map(|path| normalize_lexical(path)).collect();
        let named = |read: &PathBuf| wanted.contains(read);
        self.lanes
            .values()
            .any(|lane| lane.kind == kind && lane.reading.as_ref().is_some_and(named))
            || self
                .reading_threads
                .values()
                .any(|(of, read)| *of == kind && named(read))
    }

    /// Releases lane `token` and its slot (its queued job, if any, is dropped with it).
    fn release_lane(&mut self, token: u64) -> Option<ActiveLane> {
        self.hung_threads.remove(&token);
        self.reading_threads.remove(&token);
        self.in_flight = self.in_flight.saturating_sub(1);
        self.lanes.remove(&token)
    }

    /// Promotes any active lane that has outlived its phase timeout into `hung_threads`
    /// (recording only the currently touched folder/mount if known), freeing its lane.
    /// A job queued behind it that targets a hung mount gets an immediate `Hung` reply,
    /// one for the file the lane still reads a `StillReading` one; one targeting healthy
    /// paths is returned to relaunch on a fresh lane instead of failing.
    fn promote_timed_out_lanes(
        &mut self,
        now: Instant,
    ) -> (Vec<FsReply>, Vec<(FsKindKey, QueuedJob)>) {
        let timed_out: Vec<u64> = self
            .lanes
            .iter()
            .filter(|(_, lane)| now.saturating_duration_since(lane.started_at) >= lane.timeout)
            .map(|(&token, _)| token)
            .collect();
        let mut hung_replies = Vec::new();
        let mut relaunch = Vec::new();
        for token in timed_out {
            let Some(lane) = self.lanes.remove(&token) else {
                continue;
            };
            // The thread keeps its slot until it ends either way; only a folder that did
            // not answer is refused meanwhile.
            let hung_keys = if let Some(read) = lane.reading {
                self.reading_threads.insert(token, (lane.kind, read));
                Vec::new()
            } else {
                match lane.current_key {
                    Some(key) => vec![key],
                    None => lane.mount_keys,
                }
            };
            self.hung_threads.insert(token, hung_keys);
            if let Some(queued) = lane.queued {
                let lexical = resolve_mount_keys(&queued.target_paths, &self.mounts);
                if self.paths_hung(&queued.target_paths, &lexical) {
                    hung_replies.push(FsReply::hung(queued.id));
                } else if self.still_reads(lane.kind, &queued.target_paths) {
                    hung_replies.push(FsReply::still_reading(queued.id));
                } else {
                    relaunch.push((lane.kind, queued));
                }
            }
        }
        (hung_replies, relaunch)
    }
}

/// The mount table a query thread keys paths with.
fn runner_mounts(state: &Mutex<RunnerState>) -> Vec<MountEntry> {
    #[cfg(test)]
    if let Some(mounts) = lock_or_recover(state).mounts_override.clone() {
        return mounts;
    }
    #[cfg(not(test))]
    let _ = state;
    read_mount_points()
}

/// Bounded detached-thread dispatcher for [`FsQuery`].
#[derive(Clone)]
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
    token: u64,
    /// Set `true` inside the same mutex critical section that removes the lane,
    /// clears `hung_threads`, and decrements `in_flight` on normal exit, so `Drop` only
    /// cleans up on abnormal unwind and leaves zero transient `Busy` gap.
    slot_released: bool,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        if self.slot_released {
            return;
        }
        let orphaned_id = lock_or_recover(&self.state)
            .release_lane(self.token)
            .and_then(|lane| lane.queued)
            .map(|queued| queued.id);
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
            Box::new(move |on_avatar_decoding, on_touch_path, may_follow| {
                query.run_with_hooks(on_avatar_decoding, on_touch_path, may_follow)
            }),
        );
    }

    /// Promotes any active lane past its timeout and answers (or relaunches) a job queued
    /// behind it even when no new query is submitted.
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
            // Where this query's paths lead through links walked before.
            let through: Vec<PathBuf> = target_paths
                .iter()
                .filter_map(|path| guard.aliases.target_key(path, &guard.mounts))
                .collect();
            // The app waits for one answer a kind: an older query of this kind still
            // queued is superseded, whatever becomes of this one.
            for lane in guard.lanes.values_mut() {
                if lane.kind == kind {
                    lane.queued = None;
                }
            }

            // Hung tracking is per mount/folder across ALL kinds: any query targeting a
            // hung mount gets `Hung` immediately with zero threads spawned and zero extra
            // global slots consumed (one slot per dead folder after its first timeout).
            if guard.paths_hung(&target_paths, &keys) {
                (None, hung_replies, relaunch, Some(FsReply::hung(id)))
            } else if guard.still_reads(kind, &target_paths) {
                // The file whose read is under way (or hangs after it opened) is not read
                // a second time beside it.
                (
                    None,
                    hung_replies,
                    relaunch,
                    Some(FsReply::still_reading(id)),
                )
            } else if let Some(lane) = guard.lanes.values_mut().find(|lane| {
                lane.kind == kind
                    && lane.reading.is_none()
                    && lane.mount_keys == keys
                    && lane.current_key.as_ref().is_none_or(|stuck_in| {
                        keys.contains(stuck_in) || through.contains(stuck_in)
                    })
            }) {
                // A live lane of this kind on the same folders, not stuck in another one
                // than these paths lead to (a link in them may have led its walk
                // elsewhere): wait on its thread. Through the same link to where the lane
                // is stuck, a thread of its own would only park there too.
                lane.queued = Some(QueuedJob {
                    id,
                    target_paths,
                    job,
                });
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
                guard.lanes.insert(
                    token,
                    ActiveLane {
                        kind,
                        started_at: now,
                        timeout: lane_timeout,
                        mount_keys: keys,
                        current_key: None,
                        queued: None,
                        reading: None,
                    },
                );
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
        // Relaunch any healthy job that had been queued behind a just-promoted hung lane,
        // except one of this query's kind: this newer query superseded it whether it ran,
        // waits, or was refused.
        for (r_kind, queued) in relaunch {
            if r_kind == kind {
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
        let runner = self.clone();
        let decode_timeout = crate::app::AVATAR_PREPARE_TIMEOUT;
        let spawn = std::thread::Builder::new()
            .name("matrix-rat-fs".to_owned())
            .spawn(move || {
                let mut slot = SlotGuard {
                    state: Arc::clone(&state),
                    reply_tx: reply_tx.clone(),
                    token,
                    slot_released: false,
                };
                let mut current = (id, target_paths, job);
                loop {
                    let (cur_id, cur_paths, cur_job) = current;
                    // Refresh Linux `/proc/self/mountinfo` off async threads right before
                    // touching `cur_paths`, so if this job hangs we record its exact mount.
                    let mounts = runner_mounts(&state);
                    if !mounts.is_empty() {
                        let resolved = resolve_mount_keys(&cur_paths, &mounts);
                        let mut guard = lock_or_recover(&state);
                        guard.mounts.clone_from(&mounts);
                        if let Some(active) = guard.lanes.get_mut(&token) {
                            active.mount_keys = resolved;
                            active.current_key = None;
                        }
                    }

                    let progress_state = Arc::clone(&state);
                    let progress_tx = reply_tx.clone();
                    let progress_runner = runner.clone();
                    let on_avatar_decoding = move |opened: &Path| {
                        let waiting = {
                            let mut guard = lock_or_recover(&progress_state);
                            match guard.lanes.get_mut(&token) {
                                Some(active) => {
                                    active.started_at = Instant::now();
                                    active.timeout = decode_timeout;
                                    active.reading = Some(normalize_lexical(opened));
                                    // A query queued here before the file opened waits no
                                    // longer: the lane reads now, for as long as the file
                                    // takes, which may outlast that query's own bound.
                                    active.queued.take().map(|queued| (active.kind, queued))
                                }
                                None => None,
                            }
                        };
                        let _ = progress_tx.send(FsReply::avatar_decoding(cur_id));
                        // Another file gets a lane of its own; this one is still being
                        // read (`FsReply::still_reading`).
                        if let Some((kind, queued)) = waiting {
                            progress_runner.submit_job(
                                queued.id,
                                kind,
                                queued.target_paths,
                                queued.job,
                            );
                        }
                    };

                    let touch_state = Arc::clone(&state);
                    let touch_mounts = mounts;
                    // Whether `path` may be gone into: `false` (or, when `refuse`, the
                    // end of the job) for one through a link to where a look hangs.
                    let touch = move |path: &Path, refuse: bool| -> bool {
                        // Record the lexical mount/folder key FIRST (in case symlink
                        // resolution itself hangs on the link's parent folder), then key
                        // each hop's target before the walk goes into it.
                        let lexical_key = resolve_mount_key(path, &touch_mounts);
                        if let Some(active) = lock_or_recover(&touch_state).lanes.get_mut(&token) {
                            active.current_key = Some(lexical_key);
                        }
                        resolve_symlinks_keyed(path, &touch_mounts, |hop, key| {
                            let mut guard = lock_or_recover(&touch_state);
                            if let Some((link, target)) = hop {
                                guard.aliases.record(link, target);
                                // A link not walked before may lead where a thread
                                // already hangs: the walk would hang there too, and
                                // hold one more slot for good.
                                if guard.is_key_hung(std::slice::from_ref(&key)) {
                                    drop(guard);
                                    if refuse {
                                        refuse_hung_target();
                                    }
                                    return ControlFlow::Break(());
                                }
                            }
                            if let Some(active) = guard.lanes.get_mut(&token) {
                                active.current_key = Some(key);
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
                        })
                        .is_some()
                    };
                    let on_touch_path = |path: &Path| {
                        touch(path, true);
                    };
                    let may_follow = |path: &Path| touch(path, false);

                    let reply = match crate::crash::catch_unwind_sync(move || {
                        cur_job(&on_avatar_decoding, &on_touch_path, &may_follow)
                    }) {
                        Ok(reply) => reply,
                        Err(stop) if stop.is::<HungTarget>() => FsReply::hung(cur_id),
                        Err(_) => {
                            tracing::warn!(kind = ?kind, "filesystem query thread panicked");
                            FsReply::failed(cur_id)
                        }
                    };
                    let _ = reply_tx.send(reply);

                    let mut queued_hung_reply = None;
                    let next = {
                        let mut guard = lock_or_recover(&state);
                        match guard.lanes.get_mut(&token).map(|lane| lane.queued.take()) {
                            Some(Some(queued)) => {
                                let lexical =
                                    resolve_mount_keys(&queued.target_paths, &guard.mounts);
                                if guard.paths_hung(&queued.target_paths, &lexical) {
                                    queued_hung_reply = Some(FsReply::hung(queued.id));
                                    guard.release_lane(token);
                                    slot.slot_released = true;
                                    None
                                } else {
                                    if let Some(active) = guard.lanes.get_mut(&token) {
                                        active.started_at = Instant::now();
                                        active.timeout = lane_timeout;
                                        active.mount_keys = lexical;
                                        active.current_key = None;
                                        active.reading = None;
                                    }
                                    Some((queued.id, queued.target_paths, queued.job))
                                }
                            }
                            // Release lane, hung entry, and `in_flight` inside the SAME
                            // critical section before breaking out so neither a same-kind
                            // submit nor another kind at cap sees a transient Busy gap.
                            // (Or promoted to `hung_threads` while running, now unblocked.)
                            Some(None) | None => {
                                guard.release_lane(token);
                                slot.slot_released = true;
                                None
                            }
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
            lock_or_recover(&self.state).release_lane(token);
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
        self.submit_job(id, kind, paths, Box::new(move |_, _, _| work()));
    }

    #[cfg(test)]
    pub(crate) fn submit_custom_paths_with_touch(
        &self,
        id: u64,
        kind: FsKindKey,
        paths: Vec<PathBuf>,
        work: impl FnOnce(&dyn Fn(&Path)) -> FsReply + Send + 'static,
    ) {
        self.submit_job(
            id,
            kind,
            paths,
            Box::new(move |_, on_touch, _| work(on_touch)),
        );
    }

    /// As [`Self::submit_custom_paths`], for a job that tells when its file opened.
    #[cfg(test)]
    pub(crate) fn submit_custom_paths_with_open(
        &self,
        id: u64,
        kind: FsKindKey,
        paths: Vec<PathBuf>,
        work: impl FnOnce(&dyn Fn(&Path)) -> FsReply + Send + 'static,
    ) {
        self.submit_job(
            id,
            kind,
            paths,
            Box::new(move |on_open, _, _| work(on_open)),
        );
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

    /// Queries run on threads of their own, never on Tokio's blocking pool: one starts and
    /// answers from a thread with no Tokio runtime at all, which `spawn_blocking` (or any
    /// runtime handle) could not do. Queries that hang can then never use up the pool the
    /// rest of the app's blocking work runs on.
    #[test]
    fn a_query_runs_on_a_thread_of_its_own_without_any_tokio_runtime() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap(tx, MAX_IN_FLIGHT);
        let started = Arc::new(Barrier::new(2));
        let in_query = Arc::clone(&started);
        let submitted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            runner.submit_custom(7, FsKindKey::ExportStat, move || {
                in_query.wait();
                FsReply::failed(7)
            });
        }));
        assert!(
            submitted.is_ok(),
            "a query must start without a Tokio runtime"
        );
        started.wait();
        let mut answered = None;
        for _ in 0..200 {
            if let Ok(reply) = rx.try_recv() {
                answered = Some(reply.id);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(answered, Some(7));
        assert_eq!(runner.spawned_threads(), 1);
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

    /// A query for another folder never waits behind a live lane of its kind that does
    /// not answer: it gets a lane of its own and answers at once, with no other query
    /// needed to move it on.
    #[tokio::test]
    async fn a_query_for_another_folder_never_waits_behind_a_lane_that_does_not_answer() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        // A lane timeout far beyond the test: nothing is promoted while it runs.
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(30));

        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let s = Arc::clone(&started);
        let r = Arc::clone(&release);
        runner.submit_custom_paths(
            1,
            FsKindKey::UploadComplete,
            vec![PathBuf::from("/mnt/dead-queue/a.txt")],
            move || {
                s.wait();
                r.wait();
                FsReply::failed(1)
            },
        );
        let s_wait = Arc::clone(&started);
        tokio::task::spawn_blocking(move || s_wait.wait())
            .await
            .unwrap();

        let healthy = std::env::temp_dir().join("queued-healthy-file.txt");
        runner.submit_custom_paths(2, FsKindKey::UploadComplete, vec![healthy], || {
            FsReply::failed(2)
        });
        let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("the healthy query answers without waiting for the dead lane")
            .unwrap();
        assert_eq!(reply.id, 2);
        assert!(!reply.is_hung() && !reply.is_busy());
        assert_eq!(runner.spawned_threads(), 2);

        let r_wait = Arc::clone(&release);
        tokio::task::spawn_blocking(move || r_wait.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }

    /// A query waiting behind a lane of the same folder that times out is answered
    /// (`Hung`) by `promote_expired` alone, without another query, and no thread is
    /// started for it.
    #[tokio::test]
    async fn a_query_waiting_on_a_lane_that_times_out_is_answered_without_another_query() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));

        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let s = Arc::clone(&started);
        let r = Arc::clone(&release);
        runner.submit_custom_paths(
            1,
            FsKindKey::UploadComplete,
            vec![PathBuf::from("/mnt/dead-wait/a.txt")],
            move || {
                s.wait();
                r.wait();
                FsReply::failed(1)
            },
        );
        let s_wait = Arc::clone(&started);
        tokio::task::spawn_blocking(move || s_wait.wait())
            .await
            .unwrap();
        // Same folder: it waits on that lane.
        runner.submit_custom_paths(
            2,
            FsKindKey::UploadComplete,
            vec![PathBuf::from("/mnt/dead-wait/b.txt")],
            || FsReply::failed(2),
        );
        assert!(rx.try_recv().is_err());

        tokio::time::sleep(Duration::from_millis(40)).await;
        runner.promote_expired();
        let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("the waiting query is answered")
            .unwrap();
        assert_eq!(reply.id, 2);
        assert!(reply.is_hung(), "expected Hung, got {reply:?}");
        assert_eq!(runner.spawned_threads(), 1);

        let r_wait = Arc::clone(&release);
        tokio::task::spawn_blocking(move || r_wait.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }

    /// An older query of a kind, queued behind a lane that times out, is not relaunched
    /// once a newer query of its kind has come, even when the newer one is refused: the
    /// app no longer waits for it.
    #[tokio::test]
    async fn a_superseded_query_is_not_relaunched_when_its_successor_is_refused() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));
        // No mount table: the two folders are keyed apart whatever this machine mounts.
        lock_or_recover(&runner.state).mounts_override = Some(Vec::new());

        let started = Arc::new(Barrier::new(2));
        let go = Arc::new(Barrier::new(2));
        let touched = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let (s, g, t, r) = (
            Arc::clone(&started),
            Arc::clone(&go),
            Arc::clone(&touched),
            Arc::clone(&release),
        );
        // Names one folder, hangs in another: the timeout marks only the one touched.
        runner.submit_custom_paths_with_touch(
            1,
            FsKindKey::UploadCommand,
            vec![PathBuf::from("/mnt/alive-sup/a.txt")],
            move |on_touch| {
                s.wait();
                g.wait();
                on_touch(Path::new("/mnt/dead-sup/x.txt"));
                t.wait();
                r.wait();
                FsReply::failed(1)
            },
        );
        let s_wait = Arc::clone(&started);
        tokio::task::spawn_blocking(move || s_wait.wait())
            .await
            .unwrap();
        // Queued while the lane has touched nothing yet; then it hangs elsewhere.
        runner.submit_custom_paths(
            2,
            FsKindKey::UploadCommand,
            vec![PathBuf::from("/mnt/alive-sup/b.txt")],
            || FsReply::failed(2),
        );
        let (g_wait, t_wait) = (Arc::clone(&go), Arc::clone(&touched));
        tokio::task::spawn_blocking(move || {
            g_wait.wait();
            t_wait.wait();
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;

        // The newer query of that kind is refused (its folder is the hung one).
        runner.submit_custom_paths(
            3,
            FsKindKey::UploadCommand,
            vec![PathBuf::from("/mnt/dead-sup/y.txt")],
            || FsReply::failed(3),
        );
        let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.id, 3);
        assert!(reply.is_hung());
        assert!(
            tokio::time::timeout(Duration::from_millis(200), rx.recv())
                .await
                .is_err(),
            "the superseded query 2 must not run"
        );
        assert_eq!(runner.spawned_threads(), 1);

        let r_wait = Arc::clone(&release);
        tokio::task::spawn_blocking(move || r_wait.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }

    /// A query through a link to a folder that then hangs marks the target; retries
    /// through the link, of any kind, are refused without a thread, and a file beside
    /// the link still runs.
    #[cfg(unix)]
    #[tokio::test]
    async fn retries_through_a_link_to_a_hung_folder_are_refused_without_a_thread() {
        use crate::user_fs::tests::LinkedShare;

        let share = LinkedShare::new("fs-runner-retry");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));
        lock_or_recover(&runner.state).mounts_override = Some(share.mounts());

        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let s = Arc::clone(&started);
        let r = Arc::clone(&release);
        let through_link = share.link.join("movie.mp4");
        let touched = through_link.clone();
        runner.submit_custom_paths_with_touch(
            1,
            FsKindKey::UploadComplete,
            vec![through_link],
            move |on_touch| {
                on_touch(&touched);
                // The walk got through; the read of the dead share hangs.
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

        let kinds = [
            FsKindKey::UploadComplete,
            FsKindKey::UploadCommand,
            FsKindKey::ExportStat,
            FsKindKey::PastePaths,
        ];
        for (n, kind) in kinds.into_iter().enumerate() {
            let id = 10 + n as u64;
            runner.submit_custom_paths(
                id,
                kind,
                vec![share.link.join(format!("other-{n}.mp4"))],
                move || FsReply::failed(id),
            );
            let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(reply.id, id);
            assert!(
                reply.is_hung(),
                "expected Hung through the link, got {reply:?}"
            );
        }
        assert_eq!(runner.spawned_threads(), 1);

        runner.submit_custom_paths(
            20,
            FsKindKey::UploadComplete,
            vec![share.home.join("docs/report.pdf")],
            || FsReply::failed(20),
        );
        let beside = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(beside.id, 20);
        assert!(!beside.is_hung() && !beside.is_busy());

        let r_wait = Arc::clone(&release);
        tokio::task::spawn_blocking(move || r_wait.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }

    /// A walk that hangs inside a link's target (a dead mount whose cached entries
    /// expired) has keyed the target already: the target is refused, the folder holding
    /// the link still runs.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_walk_that_hangs_inside_a_links_target_marks_the_target_not_the_links_folder() {
        use crate::user_fs::tests::LinkedShare;

        let share = LinkedShare::new("fs-runner-walk");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));
        let at_hop = Arc::new(Barrier::new(2));
        let resume = Arc::new(Barrier::new(2));
        {
            let mut state = lock_or_recover(&runner.state);
            state.mounts_override = Some(share.mounts());
            state.pause_after_hop = Some((Arc::clone(&at_hop), Arc::clone(&resume)));
        }
        let through_link = share.link.join("deep/movie.mp4");
        let touched = through_link.clone();
        runner.submit_custom_paths_with_touch(
            1,
            FsKindKey::UploadComplete,
            vec![through_link],
            move |on_touch| {
                on_touch(&touched);
                FsReply::failed(1)
            },
        );
        let hop_wait = Arc::clone(&at_hop);
        tokio::task::spawn_blocking(move || hop_wait.wait())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;

        runner.submit_custom_paths(
            2,
            FsKindKey::ExportStat,
            vec![share.home.join("docs/report.pdf")],
            || FsReply::failed(2),
        );
        let beside = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(beside.id, 2);
        assert!(
            !beside.is_hung() && !beside.is_busy(),
            "the folder holding the link is not marked hung"
        );
        runner.submit_custom_paths(
            3,
            FsKindKey::ImportStat,
            vec![share.nas.join("film.mkv")],
            || FsReply::failed(3),
        );
        let target = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(target.id, 3);
        assert!(target.is_hung(), "the link's target is marked hung");

        let resume_wait = Arc::clone(&resume);
        tokio::task::spawn_blocking(move || resume_wait.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }

    /// Tab completion of a name that a link in the listed folder matches follows the
    /// link: where it leads is keyed first, so a dead mount behind it marks only itself,
    /// never the folder listed (the home folder, as often as not).
    #[cfg(unix)]
    #[tokio::test]
    async fn completing_a_link_to_a_mount_that_does_not_answer_marks_only_the_mount() {
        use crate::user_fs::tests::LinkedShare;

        let share = LinkedShare::new("fs-runner-complete-link");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));
        let at_hop = Arc::new(Barrier::new(2));
        let resume = Arc::new(Barrier::new(2));
        {
            let mut state = lock_or_recover(&runner.state);
            state.mounts_override = Some(share.mounts());
            state.pause_after_hop = Some((Arc::clone(&at_hop), Arc::clone(&resume)));
        }
        // `~/n` and Tab: the home folder is listed, and its link `nas` matches.
        runner.submit(crate::app::FsQuery::upload_complete_for_test(
            1,
            &format!("{}/n", share.home.display()),
        ));
        let hop_wait = Arc::clone(&at_hop);
        let reached = tokio::time::timeout(
            Duration::from_secs(2),
            tokio::task::spawn_blocking(move || hop_wait.wait()),
        )
        .await
        .is_ok();
        if !reached {
            // The waiting thread is let go before the test fails.
            let hop_wait = Arc::clone(&at_hop);
            tokio::task::spawn_blocking(move || hop_wait.wait())
                .await
                .unwrap();
        }
        assert!(
            reached,
            "the link was followed before where it leads was keyed"
        );
        // The lane outlives its bound in the link's target.
        tokio::time::sleep(Duration::from_millis(40)).await;

        runner.submit_custom_paths(
            2,
            FsKindKey::ExportStat,
            vec![share.home.join("docs/report.pdf")],
            || FsReply::failed(2),
        );
        let beside = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(beside.id, 2);
        assert!(
            !beside.is_hung() && !beside.is_busy(),
            "the folder listed is marked hung"
        );
        runner.submit_custom_paths(
            3,
            FsKindKey::ImportStat,
            vec![share.link.join("film.mkv")],
            || FsReply::failed(3),
        );
        let through = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(through.id, 3);
        assert!(through.is_hung(), "the link's target is marked hung");

        let resume_wait = Arc::clone(&resume);
        tokio::task::spawn_blocking(move || resume_wait.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }

    /// Tab in a folder that answers, beside a link into a mount already marked as not
    /// answering: the link is listed as a plain name, unfollowed, and the rest completes.
    /// Only a look that must go into the mount is refused.
    #[cfg(unix)]
    #[tokio::test]
    async fn completing_beside_a_link_to_a_mount_that_does_not_answer_lists_the_rest() {
        use crate::user_fs::tests::LinkedShare;

        let share = LinkedShare::new("fs-runner-complete-beside");
        std::fs::write(share.home.join("notes.txt"), b"plans").unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));
        let at_hop = Arc::new(Barrier::new(2));
        let resume = Arc::new(Barrier::new(2));
        {
            let mut state = lock_or_recover(&runner.state);
            state.mounts_override = Some(share.mounts());
            state.pause_after_hop = Some((Arc::clone(&at_hop), Arc::clone(&resume)));
        }
        // A look through the link hangs in its target, and outlives its bound.
        let through_link = share.link.join("film.mkv");
        let touched = through_link.clone();
        runner.submit_custom_paths_with_touch(
            1,
            FsKindKey::ImportStat,
            vec![through_link],
            move |on_touch| {
                on_touch(&touched);
                FsReply::failed(1)
            },
        );
        let hop_wait = Arc::clone(&at_hop);
        tokio::task::spawn_blocking(move || hop_wait.wait())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
        let _ = lock_or_recover(&runner.state).promote_timed_out_lanes(Instant::now());

        // `~/n` and Tab: the home folder answers; its link `nas` and `notes.txt` match.
        runner.submit(crate::app::FsQuery::upload_complete_for_test(
            2,
            &format!("{}/n", share.home.display()),
        ));
        let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.id, 2);
        assert!(!reply.is_hung(), "the folder that answers is refused");
        assert_eq!(
            reply.completion_options(),
            Some(["nas".to_owned(), "notes.txt".to_owned()].as_slice())
        );

        let resume_wait = Arc::clone(&resume);
        tokio::task::spawn_blocking(move || resume_wait.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }

    /// Once a link's target is marked as not answering, a walk through another link that
    /// leads there stops at that link: it answers at once that the folder does not
    /// answer, and holds no slot, instead of hanging there too.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_walk_through_another_link_to_a_target_that_does_not_answer_stops_at_the_link() {
        use crate::user_fs::tests::LinkedShare;

        let share = LinkedShare::new("fs-runner-second-link");
        let second_link = share.home.join("films");
        std::os::unix::fs::symlink(&share.nas, &second_link).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));
        let at_hop = Arc::new(Barrier::new(2));
        let resume = Arc::new(Barrier::new(2));
        {
            let mut state = lock_or_recover(&runner.state);
            state.mounts_override = Some(share.mounts());
            state.pause_after_hop = Some((Arc::clone(&at_hop), Arc::clone(&resume)));
        }
        // A walk through the first link hangs in its target, and outlives its bound.
        let through_first = share.link.join("deep/movie.mp4");
        let touched = through_first.clone();
        runner.submit_custom_paths_with_touch(
            1,
            FsKindKey::UploadComplete,
            vec![through_first],
            move |on_touch| {
                on_touch(&touched);
                FsReply::failed(1)
            },
        );
        let hop_wait = Arc::clone(&at_hop);
        tokio::task::spawn_blocking(move || hop_wait.wait())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
        let _ = lock_or_recover(&runner.state).promote_timed_out_lanes(Instant::now());

        // Through the second link, which no walk has met yet.
        let through_second = second_link.join("other.mkv");
        let touched = through_second.clone();
        runner.submit_custom_paths_with_touch(
            2,
            FsKindKey::ImportStat,
            vec![through_second],
            move |on_touch| {
                on_touch(&touched);
                FsReply::failed(2)
            },
        );
        let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.id, 2);
        assert!(
            reply.is_hung(),
            "the walk went on into the target that does not answer"
        );

        let resume_wait = Arc::clone(&resume);
        tokio::task::spawn_blocking(move || resume_wait.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }

    /// A query never waits behind a lane of its kind that names the same folder but is
    /// stuck in another one: the lane's walk went through a link in that folder and
    /// hangs in the link's target. The query gets a thread of its own and answers.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_query_never_waits_behind_a_lane_stuck_in_a_links_target() {
        use crate::user_fs::tests::LinkedShare;

        let share = LinkedShare::new("fs-runner-wait-link");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(10));
        let at_hop = Arc::new(Barrier::new(2));
        let resume = Arc::new(Barrier::new(2));
        {
            let mut state = lock_or_recover(&runner.state);
            state.mounts_override = Some(share.mounts());
            state.pause_after_hop = Some((Arc::clone(&at_hop), Arc::clone(&resume)));
        }
        let through_link = share.link.join("film.mkv");
        let touched = through_link.clone();
        runner.submit_custom_paths_with_touch(
            1,
            FsKindKey::UploadComplete,
            vec![through_link],
            move |on_touch| {
                on_touch(&touched);
                FsReply::failed(1)
            },
        );
        let hop_wait = Arc::clone(&at_hop);
        tokio::task::spawn_blocking(move || hop_wait.wait())
            .await
            .unwrap();

        // The same kind, for the folder holding the link.
        runner.submit_custom_paths(
            2,
            FsKindKey::UploadComplete,
            vec![share.home.join("docs")],
            || FsReply::failed(2),
        );
        let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("the query waited behind the lane stuck in the link's target")
            .unwrap();
        assert_eq!(reply.id, 2);
        assert_eq!(runner.spawned_threads(), 2);

        let resume_wait = Arc::clone(&resume);
        tokio::task::spawn_blocking(move || resume_wait.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }

    /// A second query through the link a lane walked into its target, where the lane is
    /// stuck, waits on that lane instead of parking a thread of its own on the target:
    /// a dead mount behind a link holds one slot, however often Tab is pressed.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_query_through_the_link_a_lane_is_stuck_behind_waits_on_it() {
        use crate::user_fs::tests::LinkedShare;

        let share = LinkedShare::new("fs-runner-same-link");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(10));
        let at_hop = Arc::new(Barrier::new(2));
        let resume = Arc::new(Barrier::new(2));
        {
            let mut state = lock_or_recover(&runner.state);
            state.mounts_override = Some(share.mounts());
            state.pause_after_hop = Some((Arc::clone(&at_hop), Arc::clone(&resume)));
        }
        let through_link = share.link.join("film.mkv");
        let touched = through_link.clone();
        runner.submit_custom_paths_with_touch(
            1,
            FsKindKey::UploadComplete,
            vec![through_link],
            move |on_touch| {
                on_touch(&touched);
                FsReply::failed(1)
            },
        );
        let hop_wait = Arc::clone(&at_hop);
        tokio::task::spawn_blocking(move || hop_wait.wait())
            .await
            .unwrap();

        // The same kind, through the same link.
        runner.submit_custom_paths(
            2,
            FsKindKey::UploadComplete,
            vec![share.link.join("other")],
            || FsReply::failed(2),
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(200), rx.recv())
                .await
                .is_err(),
            "the query through the link took a thread of its own"
        );
        assert_eq!(runner.spawned_threads(), 1);

        // Once the lane goes on, the query runs on its thread.
        let resume_wait = Arc::clone(&resume);
        tokio::task::spawn_blocking(move || resume_wait.wait())
            .await
            .unwrap();
        let mut ids = Vec::new();
        for _ in 0..2 {
            let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
                .await
                .unwrap()
                .unwrap();
            ids.push(reply.id);
        }
        assert_eq!(ids, vec![1, 2]);
        assert_eq!(runner.spawned_threads(), 1);
    }

    /// The UI reads an avatar's start at the rate the worker asks of the same share when
    /// it sends the picture, so a share slow enough to fail the check would fail the send
    /// too.
    #[test]
    fn the_avatar_check_reads_at_the_workers_rate() {
        assert!(
            crate::app::AVATAR_PREPARE_TIMEOUT
                >= crate::user_fs::ReadBounds::for_avatar().idle_timeout,
            "the check gives up on a share the worker would read"
        );
    }

    /// An avatar whose file opened but whose start is read slowly outlives its lane: the
    /// share answers, so a query for the same folder still runs. A lane that never got
    /// its file open marks the folder as before.
    #[tokio::test]
    async fn a_slow_avatar_read_after_its_file_opened_marks_nothing_hung() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(60));
        // No mounts: each path is keyed by its first two folders, `/mnt/slow-share`.
        lock_or_recover(&runner.state).mounts_override = Some(Vec::new());
        let picture = PathBuf::from("/mnt/slow-share/photos/me.jpg");
        let release = Arc::new(Barrier::new(2));
        let opened = Arc::new(Barrier::new(2));
        {
            let (opened, release) = (Arc::clone(&opened), Arc::clone(&release));
            let file = picture.clone();
            runner.submit_custom_paths_with_open(
                1,
                FsKindKey::AvatarPrepare,
                vec![picture.clone()],
                move |on_open| {
                    on_open(&file);
                    opened.wait();
                    release.wait();
                    FsReply::failed(1)
                },
            );
        }
        let opened_wait = Arc::clone(&opened);
        tokio::task::spawn_blocking(move || opened_wait.wait())
            .await
            .unwrap();
        let decoding = rx.recv().await.unwrap();
        assert_eq!(decoding.id, 1);

        // The read outlives its lane.
        let later = Instant::now() + crate::app::AVATAR_PREPARE_TIMEOUT + Duration::from_secs(1);
        let (hung, relaunch) = lock_or_recover(&runner.state).promote_timed_out_lanes(later);
        assert!(hung.is_empty() && relaunch.is_empty());

        runner.submit_custom_paths(
            2,
            FsKindKey::UploadComplete,
            vec![PathBuf::from("/mnt/slow-share/photos/")],
            || FsReply::failed(2),
        );
        let beside = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(beside.id, 2);
        assert!(
            !beside.is_hung(),
            "a share that opened the file is marked as not answering"
        );

        let release_wait = Arc::clone(&release);
        tokio::task::spawn_blocking(move || release_wait.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;

        // Stuck before its file opened (another picture of the folder: the first one's
        // thread may not have let go of it yet): the folder is refused while the thread
        // hangs.
        let release = Arc::new(Barrier::new(2));
        {
            let release = Arc::clone(&release);
            runner.submit_custom_paths(
                3,
                FsKindKey::AvatarPrepare,
                vec![PathBuf::from("/mnt/slow-share/photos/other.jpg")],
                move || {
                    release.wait();
                    FsReply::failed(3)
                },
            );
        }
        let later = Instant::now() + Duration::from_secs(61);
        let _ = lock_or_recover(&runner.state).promote_timed_out_lanes(later);
        runner.submit_custom_paths(
            4,
            FsKindKey::UploadComplete,
            vec![PathBuf::from("/mnt/slow-share/photos/")],
            || FsReply::failed(4),
        );
        let refused = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(refused.id, 4);
        assert!(refused.is_hung());
        let release_wait = Arc::clone(&release);
        tokio::task::spawn_blocking(move || release_wait.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }

    /// Starts an avatar query for `picture` whose file opens and whose read then waits
    /// until the test lets it go; returns once it has opened (its progress note taken).
    async fn an_avatar_read_that_opened(
        runner: &FsRunner,
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<FsReply>,
        id: u64,
        picture: &Path,
    ) -> Arc<Barrier> {
        an_avatar_read_of_candidates_that_opened(runner, rx, id, vec![picture.to_path_buf()]).await
    }

    /// As [`an_avatar_read_that_opened`], for the candidates the avatar field's text
    /// brings (`upload::candidate_command_paths`). The text names the file whole: its
    /// first candidate opens.
    async fn an_avatar_read_of_candidates_that_opened(
        runner: &FsRunner,
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<FsReply>,
        id: u64,
        candidates: Vec<PathBuf>,
    ) -> Arc<Barrier> {
        let file = candidates[0].clone();
        an_avatar_read_of_file_that_opened(runner, rx, id, candidates, file).await
    }

    /// As [`an_avatar_read_of_candidates_that_opened`], where `file` opens.
    async fn an_avatar_read_of_file_that_opened(
        runner: &FsRunner,
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<FsReply>,
        id: u64,
        candidates: Vec<PathBuf>,
        file: PathBuf,
    ) -> Arc<Barrier> {
        let opened = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        {
            let (opened, release) = (Arc::clone(&opened), Arc::clone(&release));
            runner.submit_custom_paths_with_open(
                id,
                FsKindKey::AvatarPrepare,
                candidates,
                move |on_open| {
                    on_open(&file);
                    opened.wait();
                    release.wait();
                    FsReply::failed(id)
                },
            );
        }
        tokio::task::spawn_blocking(move || opened.wait())
            .await
            .unwrap();
        assert_eq!(rx.recv().await.unwrap().id, id, "its progress note");
        release
    }

    /// A query never waits behind a lane whose file opened: it is reading, not stuck in
    /// its folder, and may read for longer than the newer query's own bound.
    #[tokio::test]
    async fn an_avatar_query_never_waits_behind_a_lane_whose_file_opened() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(60));
        lock_or_recover(&runner.state).mounts_override = Some(Vec::new());
        let release = an_avatar_read_that_opened(
            &runner,
            &mut rx,
            1,
            Path::new("/mnt/slow-share/photos/me.jpg"),
        )
        .await;

        // Another picture of the same folder.
        runner.submit_custom_paths(
            2,
            FsKindKey::AvatarPrepare,
            vec![PathBuf::from("/mnt/slow-share/photos/other.jpg")],
            || FsReply::failed(2),
        );
        let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("the query waited behind the lane that reads")
            .unwrap();
        assert_eq!(reply.id, 2);
        assert_eq!(runner.spawned_threads(), 2);

        tokio::task::spawn_blocking(move || release.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }

    /// A picture whose read is under way is the same file whether its spaced path is
    /// written with quotes or without, though the two bring different candidates: a retry
    /// written the other way is told that it is still being read, and no second thread
    /// reads it.
    #[tokio::test]
    async fn a_picture_written_another_way_is_not_read_a_second_time() {
        let unquoted = crate::upload::candidate_command_paths("/mnt/slow-share/My Photos/a.jpg");
        let quoted = crate::upload::candidate_command_paths("\"/mnt/slow-share/My Photos/a.jpg\"");
        assert_ne!(unquoted, quoted);
        for (read, retry) in [(&unquoted, &quoted), (&quoted, &unquoted)] {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(60));
            lock_or_recover(&runner.state).mounts_override = Some(Vec::new());
            let release =
                an_avatar_read_of_candidates_that_opened(&runner, &mut rx, 1, read.clone()).await;

            runner.submit_custom_paths(2, FsKindKey::AvatarPrepare, retry.clone(), || {
                FsReply::failed(2)
            });
            let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(reply.id, 2);
            assert!(reply.is_still_reading(), "the file is read a second time");
            assert_eq!(runner.spawned_threads(), 1);

            tokio::task::spawn_blocking(move || release.wait())
                .await
                .unwrap();
            let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
        }
    }

    /// A picture named by a relative path with a space, unquoted, is opened whole: a
    /// retry of the same text while its read hangs, past the read's bound, is told that
    /// it is still being read, and no second thread reads it.
    #[tokio::test]
    async fn a_relative_spaced_picture_retried_while_its_read_hangs_is_not_read_again() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(60));
        lock_or_recover(&runner.state).mounts_override = Some(Vec::new());
        let text = "Pictures/My photo.jpg";
        // Not starting with a quote, the text is opened whole (`command_files_with_hook`).
        let file = PathBuf::from(text);
        let release = an_avatar_read_of_file_that_opened(
            &runner,
            &mut rx,
            1,
            crate::upload::candidate_command_paths(text),
            file,
        )
        .await;
        let later = Instant::now() + crate::app::AVATAR_PREPARE_TIMEOUT + Duration::from_secs(1);
        let _ = lock_or_recover(&runner.state).promote_timed_out_lanes(later);

        runner.submit_custom_paths(
            2,
            FsKindKey::AvatarPrepare,
            crate::upload::candidate_command_paths(text),
            || FsReply::failed(2),
        );
        let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.id, 2);
        assert!(reply.is_still_reading(), "the file is read a second time");
        assert_eq!(runner.spawned_threads(), 1);

        tokio::task::spawn_blocking(move || release.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }

    /// Two pictures of a folder whose name has a space share a word of their paths: the
    /// one is not refused as "still reading" while the other is read.
    #[tokio::test]
    async fn a_picture_is_not_refused_for_another_whose_path_shares_a_word() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(60));
        lock_or_recover(&runner.state).mounts_override = Some(Vec::new());
        let first = crate::upload::candidate_command_paths("/mnt/slow-share/My Photos/a.jpg");
        let second = crate::upload::candidate_command_paths("/mnt/slow-share/My Photos/b.jpg");
        assert!(
            first.iter().any(|path| second.contains(path)),
            "the two share a candidate, as the field's unquoted text brings them"
        );
        let release = an_avatar_read_of_candidates_that_opened(&runner, &mut rx, 1, first).await;

        runner.submit_custom_paths(2, FsKindKey::AvatarPrepare, second, || FsReply::failed(2));
        let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.id, 2);
        assert!(
            !reply.is_still_reading(),
            "the other picture is refused as being read"
        );
        assert_eq!(runner.spawned_threads(), 2);

        tokio::task::spawn_blocking(move || release.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }

    /// A file whose read runs on after it opened is not read a second time beside it,
    /// while the lane runs or after it outlived its bound: a file whose read hangs holds
    /// one slot, however often it is tried again.
    #[tokio::test]
    async fn a_file_whose_read_runs_on_is_not_read_a_second_time() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(60));
        lock_or_recover(&runner.state).mounts_override = Some(Vec::new());
        let picture = PathBuf::from("/mnt/slow-share/photos/me.jpg");
        let release = an_avatar_read_that_opened(&runner, &mut rx, 1, &picture).await;

        for (id, outlived) in [(2, false), (3, true)] {
            if outlived {
                let later =
                    Instant::now() + crate::app::AVATAR_PREPARE_TIMEOUT + Duration::from_secs(1);
                let _ = lock_or_recover(&runner.state).promote_timed_out_lanes(later);
            }
            runner.submit_custom_paths(
                id,
                FsKindKey::AvatarPrepare,
                vec![picture.clone()],
                move || FsReply::failed(id),
            );
            let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(reply.id, id);
            assert!(
                reply.is_still_reading(),
                "the file is read a second time (after its lane outlived its bound: {outlived})"
            );
            assert_eq!(runner.spawned_threads(), 1);
        }

        tokio::task::spawn_blocking(move || release.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }

    /// A query queued behind a lane before the lane's file opened, for that same file, is
    /// not read again on a thread of its own: once the file opens it is told that the
    /// file is still being read, and nothing is left to relaunch when the lane outlives
    /// its bound reading it.
    #[tokio::test]
    async fn a_query_queued_for_the_file_a_lane_then_reads_on_is_not_relaunched() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(60));
        lock_or_recover(&runner.state).mounts_override = Some(Vec::new());
        let picture = PathBuf::from("/mnt/slow-share/photos/me.jpg");
        let (started, go, release) = a_lane_that_opens_when_told(&runner, 1, picture.clone());
        tokio::task::spawn_blocking(move || started.wait())
            .await
            .unwrap();
        // Queued behind the lane, whose file has not opened yet.
        runner.submit_custom_paths(2, FsKindKey::AvatarPrepare, vec![picture.clone()], || {
            FsReply::failed(2)
        });
        tokio::task::spawn_blocking(move || go.wait())
            .await
            .unwrap();
        assert_eq!(rx.recv().await.unwrap().id, 1, "its progress note");
        let told = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("the queued query waits behind the read")
            .unwrap();
        assert_eq!(told.id, 2);
        assert!(told.is_still_reading());
        assert_eq!(runner.spawned_threads(), 1);

        let later = Instant::now() + crate::app::AVATAR_PREPARE_TIMEOUT + Duration::from_secs(1);
        let (refused, relaunch) = lock_or_recover(&runner.state).promote_timed_out_lanes(later);
        assert!(
            relaunch.is_empty(),
            "the queued query is read a second time"
        );
        assert!(refused.is_empty(), "the queued query is answered twice");

        tokio::task::spawn_blocking(move || release.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }

    /// A query for another file, queued behind a lane before the lane's file opened, gets
    /// a lane of its own once it opens: the lane reads for as long as its file takes,
    /// which may outlast the query's own bound.
    #[tokio::test]
    async fn a_query_queued_behind_a_lane_before_its_file_opened_gets_a_lane_when_it_opens() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(60));
        lock_or_recover(&runner.state).mounts_override = Some(Vec::new());
        let (started, go, release) =
            a_lane_that_opens_when_told(&runner, 1, PathBuf::from("/mnt/slow-share/photos/me.jpg"));
        tokio::task::spawn_blocking(move || started.wait())
            .await
            .unwrap();
        // Another picture of the same folder, queued behind the lane before it opened.
        runner.submit_custom_paths(
            2,
            FsKindKey::AvatarPrepare,
            vec![PathBuf::from("/mnt/slow-share/photos/other.jpg")],
            || FsReply::failed(2),
        );
        assert_eq!(runner.spawned_threads(), 1, "it waits behind the lane");
        tokio::task::spawn_blocking(move || go.wait())
            .await
            .unwrap();
        assert_eq!(rx.recv().await.unwrap().id, 1, "its progress note");
        let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("the query still waits behind the lane that reads")
            .unwrap();
        assert_eq!(reply.id, 2);
        assert!(!reply.is_still_reading());
        assert_eq!(runner.spawned_threads(), 2);

        tokio::task::spawn_blocking(move || release.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }

    /// Starts an avatar query for `picture` that waits at its start until the test has
    /// seen it start (the first barrier), opens its file when told (the second), and
    /// reads until let go (the third).
    fn a_lane_that_opens_when_told(
        runner: &FsRunner,
        id: u64,
        picture: PathBuf,
    ) -> (Arc<Barrier>, Arc<Barrier>, Arc<Barrier>) {
        let started = Arc::new(Barrier::new(2));
        let go = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        {
            let (started, go, release) =
                (Arc::clone(&started), Arc::clone(&go), Arc::clone(&release));
            let file = picture.clone();
            runner.submit_custom_paths_with_open(
                id,
                FsKindKey::AvatarPrepare,
                vec![picture],
                move |on_open| {
                    started.wait();
                    go.wait();
                    on_open(&file);
                    release.wait();
                    FsReply::failed(id)
                },
            );
        }
        (started, go, release)
    }
}
