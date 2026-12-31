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
mod tests;
