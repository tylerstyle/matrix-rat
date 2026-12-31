//! What the runner keeps of its threads ([`RunnerState`]): who works on what, who waits behind
//! whom, and which folders do not answer.
//!
//! A thread that works, and whose time is not up, is a lane ([`ActiveLane`]). When its time is up
//! it is no lane any more: the folder it touches counts as hanging until the thread ends, if it
//! ever does. What waited behind it is answered or gets another thread. If its file was open
//! already, the folder does answer and only the read is slow. Then nothing is marked, but the file
//! is not read a second time.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::Arc;
use std::time::Duration;

use crate::app::{FsKindKey, FsReply};
use crate::time::Instant;
use crate::user_fs::{LinkAliases, MountEntry, normalize_lexical, resolve_mount_keys};

/// A query's work, given the hooks of [`FsQuery::run_with_hooks`]: the file that opened,
/// the path about to be touched, whether a link may be followed. The touch hook may
/// unwind ([`refuse_hung_target`]), so the work calls it with no lock held, outside any
/// `catch_unwind`, on its own thread, never a scoped one.
///
/// [`FsQuery::run_with_hooks`]: crate::app::FsQuery::run_with_hooks
/// [`refuse_hung_target`]: super::refuse_hung_target
pub(super) type JobFn = Box<
    dyn FnOnce(&dyn Fn(&Path), &dyn Fn(&Path), &dyn Fn(&Path) -> bool) -> FsReply + Send + 'static,
>;

pub(super) struct ActiveLane {
    pub(super) kind: FsKindKey,
    pub(super) started_at: Instant,
    pub(super) timeout: Duration,
    /// The lexical keys of the paths the current job names (compared with a newer
    /// query's to decide whether it may wait on this lane).
    pub(super) mount_keys: Vec<PathBuf>,
    /// The single mount/folder key currently being touched on disk (updated right before
    /// each open/stat/read_dir and after each symlink hop), so a timeout marks only the
    /// folder that did not answer.
    pub(super) current_key: Option<PathBuf>,
    /// The newest query of this kind for the same folders, run next on this lane's thread.
    pub(super) queued: Option<QueuedJob>,
    /// Once the current job's file opened (an avatar's, whose start is now read): that
    /// file, lexically. Its folder answers, so a read that outlives the lane is slow and
    /// marks nothing as hung, and no query waits behind it; the same file is not read a
    /// second time beside it.
    pub(super) reading: Option<PathBuf>,
}

pub(super) struct QueuedJob {
    pub(super) id: u64,
    pub(super) target_paths: Vec<PathBuf>,
    pub(super) job: JobFn,
}

#[derive(Default)]
pub(super) struct RunnerState {
    pub(super) in_flight: usize,
    pub(super) next_token: u64,
    pub(super) mounts: Vec<MountEntry>,
    pub(super) aliases: LinkAliases,
    /// Live lanes by the token of their thread.
    pub(super) lanes: HashMap<u64, ActiveLane>,
    /// Detached threads that outlived their timeout, keyed by `token -> mount_keys`.
    /// Entries stay until the parked OS thread exits and drops its slot.
    pub(super) hung_threads: HashMap<u64, Vec<PathBuf>>,
    /// Of those, the ones that outlived it reading a file that opened: their kind and
    /// that file, until the thread exits.
    reading_threads: HashMap<u64, (FsKindKey, PathBuf)>,
    #[cfg(test)]
    pub(super) spawned_threads: usize,
    /// Optional test hook pausing a worker thread in the exact window between releasing
    /// its lane/slot (`break`) and running `SlotGuard::drop`.
    #[cfg(test)]
    pub(super) pause_before_slot_drop: Option<(Arc<std::sync::Barrier>, Arc<std::sync::Barrier>)>,
    /// Mount table the threads use instead of `/proc/self/mountinfo`.
    #[cfg(test)]
    pub(super) mounts_override: Option<Vec<MountEntry>>,
    /// Holds a thread right after its first symlink hop (as a walk that hangs inside a
    /// dead target would), until the test lets it go.
    #[cfg(test)]
    pub(super) pause_after_hop: Option<(Arc<std::sync::Barrier>, Arc<std::sync::Barrier>)>,
}

impl RunnerState {
    pub(super) fn is_key_hung(&self, keys: &[PathBuf]) -> bool {
        !keys.is_empty()
            && self
                .hung_threads
                .values()
                .any(|hung_keys| keys.iter().any(|k| hung_keys.contains(k)))
    }

    /// Whether any of `paths` lies under a hung mount/folder: by its own key, or by the
    /// key of where a link it lies under leads.
    pub(super) fn paths_hung(&self, paths: &[PathBuf], lexical: &[PathBuf]) -> bool {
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
    pub(super) fn still_reads(&self, kind: FsKindKey, paths: &[PathBuf]) -> bool {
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
    pub(super) fn release_lane(&mut self, token: u64) -> Option<ActiveLane> {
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
    pub(super) fn promote_timed_out_lanes(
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
