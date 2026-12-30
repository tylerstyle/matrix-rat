//! Bounded detached-thread helpers and mount-key tracking for user-supplied disk paths.
//!
//! User paths (`/upload`, avatar pictures, key files, pasted paths, and worker file reads)
//! may live on a stale hard-mounted NFS/SSHFS/FUSE share whose kernel calls park OS threads
//! in uninterruptible sleep. Running them on Tokio's blocking pool would starve SQLite store
//! writes, `$EDITOR`, and runtime shutdown.
//!
//! This module provides:
//! 1. Pure mount-point / folder key resolution using Linux `/proc/self/mountinfo` (read only
//!    on detached OS threads, never on async UI/worker threads, and never touching target
//!    paths), with per-share keying for aggregating FUSE mounts (`gvfs`, `kio-fuse`) and
//!    fallback to the first two path components when only `/` matches or on non-Linux
//!    systems. Note: after a lazy unmount (`umount -l`), a hung key stays active until its
//!    parked OS thread eventually exits.
//! 2. Bounded component-by-component symlink resolution ([`resolve_symlinks_bounded_with`]) run
//!    only on detached OS threads so a symlink into a dead mount keys the target mount
//!    rather than the home folder.
//!    Each hop records its key at once (a walk that hangs inside a dead target marks the
//!    target), and the link itself is remembered ([`LinkAliases`]) so a later path under
//!    the same link is checked against its target's key without touching the disk.
//! 3. [`run_user_path_read_progress`]: bounded detached-thread execution for the Matrix
//!    worker's user-path reads (`matrix/upload/batch.rs` and `matrix/people/own_profile.rs`),
//!    separating a short open/metadata hang timeout (the only phase that marks a mount hung) from a
//!    progress-based chunk-read idle bound and decode bound so slow-but-moving reads of
//!    large files on healthy network mounts succeed. A read the waiter gave up on is
//!    told to stop ([`ReadProgress`] returns `false`), so it frees its slot at its next
//!    chunk instead of reading on to the end of the file.
//! 4. [`run_user_path_read_in_turn`]: the same for the files of a message, where a read that
//!    finds every slot taken waits for one instead of being refused. So it does behind a read
//!    that was given up on and is in its way (`WorkerFsState::in_the_way`): the user may take a
//!    file out of a message while it is read, and send the next, or the same again, at once.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::ops::ControlFlow;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::watch;

use crate::locks::lock_or_recover;
use crate::time::Instant;

/// Maximum concurrent detached OS threads reserved for worker user-path reads.
pub(crate) const MAX_WORKER_USER_FS: usize = 4;

/// The most reads that wait for a slot ([`run_user_path_read_in_turn`]). The app hands the
/// worker no more sends than this at a time, and each reads one file at a time.
pub(crate) const MAX_IN_LINE: usize = 4 * MAX_WORKER_USER_FS;

/// How long a read waits behind reads given up on: for a slot while they hold all of them, or for
/// one that is in its way. Such a read ends at its next chunk, if its disk still answers; else it
/// goes on until the app ends. (One that has read its file and works on it needs no disk: it is
/// waited for as long as that work may take.)
const GIVEN_UP_WAIT: Duration = Duration::from_secs(5);

/// Maximum symlink hops followed by [`resolve_symlinks_bounded_with`].
const MAX_SYMLINK_HOPS: usize = 16;

/// Size of one chunk a worker read asks for (`upload::prepare_as_with_progress`). One
/// `read()` of a file on a network mount returns once the whole chunk has arrived (or the
/// file ends), so the idle bound below is in effect "one 64 KiB chunk within that time".
pub(crate) const READ_CHUNK_BYTES: usize = 64 * 1024;

/// Progress (4 KiB) that resets the chunk-read idle timer. Reads ask for
/// [`READ_CHUNK_BYTES`] at a time, so in practice every chunk that arrives resets it, and
/// a read that returns less than this (the file's end) is followed by its end at once.
pub(crate) const MIN_READ_PROGRESS_BYTES: usize = 4 * 1024;

/// Most links [`LinkAliases`] remembers; the oldest is forgotten first.
const MAX_LINK_ALIASES: usize = 64;

/// Parsed entry from Linux `/proc/self/mountinfo`.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct MountEntry {
    pub(crate) path: PathBuf,
    pub(crate) fs_type: String,
}

/// Phase-aware timeout bounds for [`run_user_path_read_progress`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct ReadBounds {
    /// Short timeout for `open` + `metadata`: detects a dead mount and marks it hung.
    pub(crate) open_timeout: Duration,
    /// Idle timeout during chunked reading, reset whenever `min_progress_bytes` arrive.
    pub(crate) idle_timeout: Duration,
    /// Minimum bytes required to reset `idle_timeout`.
    pub(crate) min_progress_bytes: usize,
    /// Generous overall safety ceiling for the entire read + decode.
    pub(crate) max_total: Duration,
    /// Timeout for post-read decoding (e.g. image thumbnail / avatar decode).
    pub(crate) decode_timeout: Duration,
}

impl ReadBounds {
    /// Bounds for uploading a user file from disk (`matrix/upload/batch.rs`): 5 s open/stat
    /// hang check; then one 64 KiB chunk every `idle_timeout` at least, and the whole file
    /// within 30 min (about 55 KB/s for a 100 MB file); `decode_timeout` to decode.
    pub(crate) const fn for_upload(idle_timeout: Duration, decode_timeout: Duration) -> Self {
        Self {
            open_timeout: Duration::from_secs(5),
            idle_timeout,
            min_progress_bytes: MIN_READ_PROGRESS_BYTES,
            max_total: Duration::from_secs(30 * 60),
            decode_timeout,
        }
    }

    /// Bounds for reading and decoding an avatar image from disk
    /// (`matrix/people/own_profile.rs`):
    /// 5 s open/stat hang check; then one 64 KiB chunk every 30 s at least, and the whole
    /// file within 10 min; 15 s to decode the picture.
    pub(crate) const fn for_avatar() -> Self {
        Self {
            open_timeout: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(30),
            min_progress_bytes: MIN_READ_PROGRESS_BYTES,
            max_total: Duration::from_secs(10 * 60),
            decode_timeout: Duration::from_secs(15),
        }
    }
}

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

/// Failure returned when a worker user-path read cannot complete on its detached runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UserPathError {
    /// Another read targeting the same mount/folder is already hung past its open timeout.
    Hung,
    /// Open/metadata timed out (its mount/folder is now marked hung until the thread exits).
    TimedOut,
    /// Bytes arrived after open, then reading stalled past its progress bound.
    SlowRead,
    /// The file was read, and working on it (decoding a picture, rewriting a video) ran
    /// past its bound.
    SlowDecode,
    /// The same file's earlier read, given up on, still runs (it stalled, its work ran
    /// long, or a restart dropped its waiter): a second one is not started beside it.
    StillReading,
    /// All detached worker user-path slots are busy with other slow reads; one parked on
    /// a mount that never answers holds its slot until the app ends. Of the reads that wait
    /// for one ([`run_user_path_read_in_turn`]) only those hear this that would wait for
    /// nothing, or that are too many.
    Busy,
    /// The detached thread panicked or could not be spawned.
    Failed,
}

impl UserPathError {
    /// Why the file `name` of a message was not sent, as a sentence without its full stop
    /// (as all of [`crate::upload::NotReady`]).
    pub(crate) fn of_file(self, name: &str) -> String {
        match self {
            Self::Hung | Self::TimedOut => {
                format!("{name}: its disk did not answer (a network mount?)")
            }
            Self::SlowRead => format!("{name}: reading it is too slow"),
            Self::SlowDecode => format!("{name} took too long to process"),
            Self::StillReading => {
                format!("{name} is still being read; try again later or restart")
            }
            Self::Busy => format!("{name}: too many slow file reads are waiting"),
            Self::Failed => format!("{name} could not be read"),
        }
    }

    /// What to tell the user of a file read as a picture (an avatar's), where it is seen
    /// which one is meant.
    pub(crate) const fn picture_message(self) -> &'static str {
        match self {
            Self::Hung | Self::TimedOut => {
                "The disk with that file did not answer (a network mount?)."
            }
            Self::SlowRead => "Reading that file is too slow.",
            Self::SlowDecode => "That picture took too long to decode.",
            Self::StillReading => "That file is still being read; try again later or restart.",
            Self::Busy => "Too many slow file reads are waiting; try again or restart.",
            Self::Failed => "Could not read that file.",
        }
    }
}

/// Decodes Linux `/proc/self/mountinfo` octal escapes (`\040`, `\011`, `\012`, `\134`, etc.)
/// into raw path bytes so non-UTF-8 mount points match losslessly on Unix.
fn unescape_mountinfo_bytes(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw.get(i) == Some(&b'\\')
            && let (Some(&a), Some(&b), Some(&c)) = (raw.get(i + 1), raw.get(i + 2), raw.get(i + 3))
            && (b'0'..=b'3').contains(&a)
            && (b'0'..=b'7').contains(&b)
            && (b'0'..=b'7').contains(&c)
        {
            let val = ((a - b'0') << 6) | ((b - b'0') << 3) | (c - b'0');
            out.push(val);
            i += 4;
            continue;
        }
        if let Some(&byte) = raw.get(i) {
            out.push(byte);
        }
        i += 1;
    }
    out
}

fn os_string_from_bytes(bytes: Vec<u8>) -> OsString {
    #[cfg(unix)]
    {
        OsString::from_vec(bytes)
    }
    #[cfg(not(unix))]
    {
        OsString::from(String::from_utf8_lossy(&bytes).into_owned())
    }
}

/// Parses mount points and filesystem types from Linux `/proc/self/mountinfo` bytes without
/// touching any mount. Deduplicates mount points in O(n) via a `HashSet`.
pub(crate) fn parse_mountinfo_bytes(raw: &[u8]) -> Vec<MountEntry> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut mounts = Vec::new();
    for line in raw.split(|&b| b == b'\n') {
        let mut fields = line.split(|&b| b == b' ');
        let Some(mount_field) = fields.nth(4) else {
            continue;
        };
        if mount_field.is_empty() {
            continue;
        }
        // Field after the `" - "` separator is the filesystem type (e.g. `fuse.gvfsd-fuse`).
        let fs_type = fields
            .skip_while(|f| *f != b"-")
            .nth(1)
            .map(|f| String::from_utf8_lossy(f).into_owned())
            .unwrap_or_default();
        let path = PathBuf::from(os_string_from_bytes(unescape_mountinfo_bytes(mount_field)));
        if path.is_absolute() && seen.insert(path.clone()) {
            mounts.push(MountEntry { path, fs_type });
        }
    }
    mounts
}

/// Reads current mount entries from `/proc/self/mountinfo` on Linux (empty elsewhere).
/// Call ONLY from a detached OS thread, never from an async UI or Tokio worker thread.
pub(crate) fn read_mount_points() -> Vec<MountEntry> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read("/proc/self/mountinfo")
            .map(|bytes| parse_mountinfo_bytes(&bytes))
            .unwrap_or_default()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

/// Normalizes a path purely lexically (resolving `.` and `..` without touching the disk).
pub(crate) fn normalize_lexical(path: &Path) -> PathBuf {
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };
    let mut out = PathBuf::new();
    for comp in full.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                let can_pop = matches!(out.components().next_back(), Some(Component::Normal(_)));
                if can_pop {
                    out.pop();
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// [`resolve_symlinks_bounded_with`], to its end.
#[cfg(test)]
pub(crate) fn resolve_symlinks_bounded(path: &Path) -> PathBuf {
    resolve_symlinks_bounded_with(path, |_, _, _| ControlFlow::Continue(()))
}

/// Resolves symlinks along `path` component-by-component (up to [`MAX_SYMLINK_HOPS`]) so a
/// symlink pointing onto a network mount keys the target mount rather than the link's
/// folder. Call ONLY from a detached OS thread, AFTER recording the lexical fallback key.
///
/// Calls `on_hop(link, target, now)` after each link is read and before the walk goes on into
/// its target: `link` is the link's own path, `target` where it points, `now` the path as far
/// as it is resolved (the target with the rest of `path` after it). A `Break` from `on_hop`
/// ends the walk there, before it goes into the target: what it returns is then `now`.
fn resolve_symlinks_bounded_with(
    path: &Path,
    mut on_hop: impl FnMut(&Path, &Path, &Path) -> ControlFlow<()>,
) -> PathBuf {
    let mut current = normalize_lexical(path);
    for _ in 0..MAX_SYMLINK_HOPS {
        let mut built = PathBuf::new();
        let mut comps = current.components();
        let mut followed = false;
        while let Some(comp) = comps.next() {
            match comp {
                Component::Prefix(prefix) => built.push(prefix.as_os_str()),
                Component::RootDir => built.push(comp.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir => {
                    let can_pop =
                        matches!(built.components().next_back(), Some(Component::Normal(_)));
                    if can_pop {
                        built.pop();
                    }
                }
                Component::Normal(part) => {
                    built.push(part);
                    if let Ok(target) = std::fs::read_link(&built) {
                        let base = if target.is_absolute() {
                            target
                        } else {
                            built.parent().unwrap_or(Path::new("/")).join(target)
                        };
                        let target = normalize_lexical(&base);
                        let mut rebuilt = base;
                        for rest in comps {
                            rebuilt.push(rest.as_os_str());
                        }
                        current = normalize_lexical(&rebuilt);
                        if on_hop(&built, &target, &current).is_break() {
                            return current;
                        }
                        followed = true;
                        break;
                    }
                }
            }
        }
        if !followed {
            return built;
        }
    }
    current
}

/// Resolves `path`'s symlinks ([`resolve_symlinks_bounded_with`]) and keys where it leads, for
/// a runner's hung tracking. After each hop, before the walk goes into the target,
/// `on_step(Some((link, target)), key)` gets the link, where it points and the key of
/// where the path now leads, so a walk that hangs inside a dead target has marked the
/// target already (not the link's folder). At the end `on_step(None, key)` gets the key
/// of the resolved path. A `Break` from `on_step` after a hop ends the walk before it
/// goes into the target, and the result is `None`. Call ONLY from a detached OS thread.
pub(crate) fn resolve_symlinks_keyed(
    path: &Path,
    mounts: &[MountEntry],
    mut on_step: impl FnMut(Option<(&Path, &Path)>, PathBuf) -> ControlFlow<()>,
) -> Option<PathBuf> {
    let mut stopped = false;
    let resolved = resolve_symlinks_bounded_with(path, |link, target, now| {
        let step = on_step(Some((link, target)), resolve_mount_key(now, mounts));
        stopped = step.is_break();
        step
    });
    if stopped {
        return None;
    }
    let _ = on_step(None, resolve_mount_key(&resolved, mounts));
    Some(resolved)
}

/// Symlinks the runners walked through, each with where it points (bounded to
/// [`MAX_LINK_ALIASES`], the oldest forgotten first). A path is keyed by its own text
/// before anything touches the disk, so without this a retry through a link to a dead
/// mount (`~/nas -> /mnt/nas`) would be keyed by the link's folder, never match the
/// target's hung key, and take a new thread each time.
#[derive(Default)]
pub(crate) struct LinkAliases {
    links: VecDeque<(PathBuf, PathBuf)>,
}

impl LinkAliases {
    /// Records that `link` points to `target`.
    pub(crate) fn record(&mut self, link: &Path, target: &Path) {
        if let Some(entry) = self.links.iter_mut().find(|(known, _)| known == link) {
            entry.1 = target.to_path_buf();
            return;
        }
        if self.links.len() >= MAX_LINK_ALIASES {
            self.links.pop_front();
        }
        self.links
            .push_back((link.to_path_buf(), target.to_path_buf()));
    }

    /// The key of where `path` leads through the recorded links, followed as the walk
    /// would meet them (the one nearest the root first, up to [`MAX_SYMLINK_HOPS`]);
    /// `None` if it lies under none. Never touches the disk.
    pub(crate) fn target_key(&self, path: &Path, mounts: &[MountEntry]) -> Option<PathBuf> {
        let mut current = normalize_lexical(path);
        let mut followed = false;
        for _ in 0..MAX_SYMLINK_HOPS {
            let Some((link, target)) = self
                .links
                .iter()
                .filter(|(link, _)| current.starts_with(link))
                .min_by_key(|(link, _)| link.components().count())
            else {
                break;
            };
            let rest = current.strip_prefix(link).unwrap_or(Path::new(""));
            current = normalize_lexical(&target.join(rest));
            followed = true;
        }
        followed.then(|| resolve_mount_key(&current, mounts))
    }
}

/// Reduces `path` to its first two normal components (e.g. `/mnt/dead/a/b` -> `/mnt/dead`).
fn first_two_components(normalized: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut normals = 0usize;
    for comp in normalized.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::Normal(part) => {
                out.push(part);
                normals += 1;
                if normals >= 2 {
                    break;
                }
            }
            Component::CurDir | Component::ParentDir => {}
        }
    }
    if out.as_os_str().is_empty() {
        normalized.to_path_buf()
    } else {
        out
    }
}

/// How many components below a desktop FUSE mount that multiplexes independent remote
/// shares name one share, so one dead share is keyed apart from healthy ones: one for
/// GNOME `gvfs` (`smb-share:server=a,share=b`), two for KDE `kio-fuse`, which lays URLs
/// out as `<scheme>/<authority>/...` (its folders are named `kio-fuse-XXXXXX`). `None`
/// for any other mount.
fn share_depth(entry: &MountEntry) -> Option<usize> {
    let name = entry
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if entry.fs_type == "fuse.gvfsd-fuse" || name == "gvfs" {
        Some(1)
    } else if entry.fs_type == "fuse.kio-fuse"
        || name == "kio-fuse"
        || name.starts_with("kio-fuse-")
    {
        Some(2)
    } else {
        None
    }
}

/// Maps `path` to its hung-tracking key: the longest non-root mount point prefix in
/// `mounts` (refined to one share under aggregating FUSE mounts such as `gvfs` and
/// `kio-fuse`, see [`share_depth`]), falling back to the first two path components when
/// only `/` matches or no mount table is available. Never touches `path` on disk.
pub(crate) fn resolve_mount_key(path: &Path, mounts: &[MountEntry]) -> PathBuf {
    let normalized = normalize_lexical(path);
    let root = Path::new("/");
    let best_mount = mounts
        .iter()
        .filter(|entry| {
            entry.path.as_path() != root && normalized.starts_with(entry.path.as_path())
        })
        .max_by_key(|entry| {
            (
                entry.path.components().count(),
                entry.path.as_os_str().len(),
            )
        });
    match best_mount {
        Some(entry) => {
            let mut key = entry.path.clone();
            if let Some(depth) = share_depth(entry)
                && let Ok(rel) = normalized.strip_prefix(&entry.path)
            {
                for comp in rel.components().take(depth) {
                    let Component::Normal(part) = comp else {
                        break;
                    };
                    key.push(part);
                }
            }
            key
        }
        None => first_two_components(&normalized),
    }
}

/// Resolves deduplicated mount/folder keys for a query's target paths without touching disk.
pub(crate) fn resolve_mount_keys(paths: &[PathBuf], mounts: &[MountEntry]) -> Vec<PathBuf> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut keys = Vec::new();
    for path in paths {
        let key = resolve_mount_key(path, mounts);
        if seen.insert(key.clone()) {
            keys.push(key);
        }
    }
    keys
}

struct WorkerActiveEntry {
    key: PathBuf,
    /// The path asked for, as typed (lexically normalised): a retry of the same file is
    /// refused while an earlier read of it that was given up on is still stuck.
    path: PathBuf,
    open_deadline: Instant,
    opened: bool,
    hung: bool,
    /// Set once the waiter gave up on this read; the reader stops at its next step.
    cancel: Arc<AtomicBool>,
    /// It has read its file and works on that, until then at the longest.
    works_until: Option<Instant>,
}

impl WorkerActiveEntry {
    fn is_hung(&self, now: Instant) -> bool {
        self.hung || (!self.opened && now >= self.open_deadline)
    }

    fn is_given_up(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    /// It ends before long, whatever its disk does: somebody waits for it and has bounds for it,
    /// or it needs the disk no more.
    fn will_end(&self, now: Instant) -> bool {
        !self.is_given_up() || self.works_until.is_some_and(|until| now < until)
    }

    /// When more is known of it than now, if it says nothing until then: whether its disk answers,
    /// or that its work takes longer than it may.
    fn is_clear_at(&self) -> Option<Instant> {
        if self.opened {
            self.works_until
        } else {
            Some(self.open_deadline)
        }
    }
}

/// What a read does that finds every slot taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WhenFull {
    /// It is refused ([`UserPathError::Busy`]).
    Refuse,
    /// It waits for its turn.
    Wait,
}

#[derive(Default)]
struct WorkerFsState {
    in_flight: usize,
    next_token: u64,
    /// The reads waiting for a slot, by their numbers, the first in front.
    line: VecDeque<u64>,
    next_in_line: u64,
    /// Told at every change of the slots and of the line, under the lock.
    changes: watch::Sender<()>,
    mounts: Vec<MountEntry>,
    aliases: LinkAliases,
    active: HashMap<u64, WorkerActiveEntry>,
    #[cfg(test)]
    spawned_threads: usize,
    /// Mount table the threads use instead of `/proc/self/mountinfo`.
    #[cfg(test)]
    mounts_override: Option<Vec<MountEntry>>,
    /// Holds a thread right after its first symlink hop (as a walk that hangs inside a
    /// dead target would), until the test lets it go.
    #[cfg(test)]
    pause_after_hop: Option<(Arc<std::sync::Barrier>, Arc<std::sync::Barrier>)>,
}

impl WorkerFsState {
    /// The reads that wait look again whether it is their turn.
    fn wake_line(&self) {
        self.changes.send_replace(());
    }

    /// What a read of `path` would have to wait for whether or not a slot is free: a read that was
    /// given up on, and what to say if that does not end. An error where nothing is worth waiting
    /// for: the mount hangs.
    fn in_the_way(
        &self,
        path: &Path,
        now: Instant,
    ) -> Result<Option<(UserPathError, &WorkerActiveEntry)>, UserPathError> {
        let key = resolve_mount_key(path, &self.mounts);
        // A path under a link the runner walked before is also checked against where the
        // link leads.
        let link_key = self.aliases.target_key(path, &self.mounts);
        let is_there =
            |entry: &&WorkerActiveEntry| entry.key == key || link_key.as_ref() == Some(&entry.key);
        let mut there = self.active.values().filter(is_there);
        if there.any(|entry| entry.is_hung(now)) {
            return Err(UserPathError::Hung);
        }
        // Given up on before its file was open: whether the mount answers is not known yet. By its
        // deadline it is.
        let mut there = self.active.values().filter(is_there);
        if let Some(opening) = there.find(|entry| entry.is_given_up() && !entry.opened) {
            return Ok(Some((UserPathError::Hung, opening)));
        }
        let lexical = normalize_lexical(path);
        let mut all = self.active.values();
        let same = all.find(|entry| entry.path == lexical && entry.is_given_up());
        Ok(same.map(|entry| (UserPathError::StillReading, entry)))
    }

    /// Takes a slot, which is free, for a read of `path` that is to be open by `open_deadline`.
    fn take(&mut self, path: &Path, open_deadline: Instant) -> (u64, Instant, Arc<AtomicBool>) {
        self.next_token += 1;
        let token = self.next_token;
        self.in_flight += 1;
        #[cfg(test)]
        {
            self.spawned_threads += 1;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.active.insert(
            token,
            WorkerActiveEntry {
                key: resolve_mount_key(path, &self.mounts),
                path: normalize_lexical(path),
                open_deadline,
                opened: false,
                hung: false,
                cancel: Arc::clone(&cancel),
                works_until: None,
            },
        );
        self.wake_line();
        (token, open_deadline, cancel)
    }

    /// The slot of the read `token` is free.
    fn free_slot(&mut self, token: u64) {
        self.in_flight = self.in_flight.saturating_sub(1);
        self.active.remove(&token);
        self.wake_line();
    }
}

/// A place in the line for a slot, left when this goes: the read got one, or is not waited
/// for any more.
struct InLine {
    state: Arc<Mutex<WorkerFsState>>,
    number: u64,
}

impl Drop for InLine {
    fn drop(&mut self) {
        let mut guard = lock_or_recover(&self.state);
        guard.line.retain(|number| *number != self.number);
        guard.wake_line();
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

struct WorkerFsRunner {
    state: Arc<Mutex<WorkerFsState>>,
    max_in_flight: usize,
    /// [`GIVEN_UP_WAIT`].
    given_up_wait: Duration,
}

impl WorkerFsRunner {
    fn new(max_in_flight: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(WorkerFsState::default())),
            max_in_flight: max_in_flight.max(1),
            given_up_wait: GIVEN_UP_WAIT,
        }
    }

    /// A slot for a read of `path`, which is to be open by the time given with it. With
    /// [`WhenFull::Wait`] it comes in turn, the first in the line first: a read waits as long
    /// as one that goes on holds a slot (each is bounded by its own [`ReadBounds`]), and
    /// [`GIVEN_UP_WAIT`] longer where all are held by reads given up on. As long it waits for one
    /// of these that is [in its way](WorkerFsState::in_the_way), but not in the line: that is for
    /// those that could read at once.
    async fn take_slot(
        &self,
        path: &Path,
        open_timeout: Duration,
        when_full: WhenFull,
    ) -> Result<(u64, Instant, Arc<AtomicBool>), UserPathError> {
        let mut changes = lock_or_recover(&self.state).changes.subscribe();
        let mut in_line: Option<InLine> = None;
        let mut give_up_at: Option<Instant> = None;
        loop {
            // What changes from here on wakes this up again.
            changes.borrow_and_update();
            let look_again_at;
            let is_blocked;
            {
                let now = Instant::now();
                let mut guard = lock_or_recover(&self.state);
                let in_its_way = guard.in_the_way(path, now)?;
                is_blocked = in_its_way.is_some();
                let its_turn = match &in_line {
                    Some(place) => guard.line.front() == Some(&place.number),
                    None => guard.line.is_empty(),
                };
                let some_are_free = guard.in_flight < self.max_in_flight;
                if !is_blocked && its_turn && some_are_free {
                    return Ok(guard.take(path, now + open_timeout));
                }
                // The reads one of which has to end, and what to say if none does.
                let (why, waits_for) = match in_its_way {
                    Some((why, entry)) => (why, vec![entry]),
                    None if some_are_free => (UserPathError::Busy, Vec::new()),
                    None => (UserPathError::Busy, guard.active.values().collect()),
                };
                let one_ends = waits_for.iter().any(|entry| entry.will_end(now));
                give_up_at = if one_ends || waits_for.is_empty() {
                    None
                } else {
                    Some(give_up_at.unwrap_or(now + self.given_up_wait))
                };
                if when_full == WhenFull::Refuse || give_up_at.is_some_and(|at| now >= at) {
                    return Err(why);
                }
                // (One that somebody waits for is seen to by its bounds.)
                let given_up = waits_for.iter().filter(|entry| entry.is_given_up());
                let clear_at = given_up.filter_map(|entry| entry.is_clear_at());
                let clear_at = clear_at.filter(|at| *at > now);
                look_again_at = clear_at.chain(give_up_at).min();
                if in_line.is_none() && !is_blocked {
                    if guard.line.len() >= MAX_IN_LINE {
                        return Err(UserPathError::Busy);
                    }
                    guard.next_in_line += 1;
                    let number = guard.next_in_line;
                    guard.line.push_back(number);
                    in_line = Some(InLine {
                        state: Arc::clone(&self.state),
                        number,
                    });
                }
            }
            if is_blocked {
                in_line = None;
            }
            let changed = changes.changed();
            match look_again_at {
                Some(at) => {
                    let wait = at.saturating_duration_since(Instant::now());
                    let _ = crate::rt::timeout(wait, changed).await;
                }
                // (The sender lives in the state, which this runner holds.)
                None => {
                    let _ = changed.await;
                }
            }
        }
    }

    async fn run_with_progress<T: Send + 'static>(
        &self,
        path: PathBuf,
        bounds: ReadBounds,
        work: impl FnOnce(ReadProgress) -> T + Send + 'static,
    ) -> Result<T, UserPathError> {
        self.run(path, bounds, WhenFull::Refuse, || true, work)
            .await
    }

    /// `begins` is asked once it has a slot. If it says no, nothing is read.
    async fn run<T: Send + 'static>(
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

fn shared_worker_runner() -> &'static WorkerFsRunner {
    static RUNNER: OnceLock<WorkerFsRunner> = OnceLock::new();
    RUNNER.get_or_init(|| WorkerFsRunner::new(MAX_WORKER_USER_FS))
}

/// Runs a blocking worker read of a user-supplied disk path on a bounded detached thread
/// (off Tokio's blocking pool) with separate open/metadata hang detection and
/// progress-based read/decode bounds.
pub(crate) async fn run_user_path_read_progress<T: Send + 'static>(
    path: PathBuf,
    bounds: ReadBounds,
    work: impl FnOnce(ReadProgress) -> T + Send + 'static,
) -> Result<T, UserPathError> {
    shared_worker_runner()
        .run_with_progress(path, bounds, work)
        .await
}

/// [`run_user_path_read_progress`] for a file of a message: where every slot is taken it waits
/// for its turn, the first in the line first. The files of several messages may wait here, one of
/// each room. `begins` is asked once its turn has come: if it says no, nothing is read (and what
/// this gives then means nothing).
pub(crate) async fn run_user_path_read_in_turn<T: Send + 'static>(
    path: PathBuf,
    bounds: ReadBounds,
    begins: impl FnOnce() -> bool,
    work: impl FnOnce(ReadProgress) -> T + Send + 'static,
) -> Result<T, UserPathError> {
    let runner = shared_worker_runner();
    #[cfg(test)]
    let runner = tests::OwnSlots::of(&path).unwrap_or(runner);
    runner.run(path, bounds, WhenFull::Wait, begins, work).await
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Arc, Barrier};

    use super::*;

    #[test]
    fn parse_mountinfo_decodes_octal_escapes_non_utf8_and_keys_aggregating_fuse_shares() {
        let mut raw = Vec::new();
        raw.extend_from_slice(
            b"22 1 8:1 / / rw,relatime - ext4 /dev/sda1 rw\n\
              45 22 0:42 / /mnt/nas rw,relatime - nfs4 server:/export rw\n\
              46 45 0:43 / /mnt/nas/my\\040share rw,relatime - fuse.sshfs host:/dir rw\n\
              47 22 0:44 / /tmp rw,nosuid - tmpfs tmpfs rw\n\
              48 22 0:45 / /run/user/1000/gvfs rw,nosuid - fuse.gvfsd-fuse gvfsd-fuse rw\n\
              49 22 0:46 / /run/user/1000/kio-fuse-abc rw,nosuid - fuse.kio-fuse kio-fuse rw\n\
              51 22 0:48 / /run/user/1001/kio-fuse-XyZ12 rw,nosuid - fuse kio-fuse rw\n",
        );
        #[cfg(unix)]
        raw.extend_from_slice(b"50 22 0:47 / /mnt/raw\xffdir rw - nfs4 server:/raw rw\n");

        let mounts = parse_mountinfo_bytes(&raw);
        let paths: Vec<&Path> = mounts.iter().map(|m| m.path.as_path()).collect();
        assert!(paths.contains(&Path::new("/")));
        assert!(paths.contains(&Path::new("/mnt/nas")));
        assert!(paths.contains(&Path::new("/mnt/nas/my share")));
        assert!(paths.contains(&Path::new("/tmp")));

        // Nested mount wins over parent mount.
        assert_eq!(
            resolve_mount_key(Path::new("/mnt/nas/my share/deep/photo.jpg"), &mounts),
            PathBuf::from("/mnt/nas/my share")
        );
        // Sibling path under /mnt/nas uses /mnt/nas (and never falsely matches /mnt/nas2).
        assert_eq!(
            resolve_mount_key(Path::new("/mnt/nas/docs/a.pdf"), &mounts),
            PathBuf::from("/mnt/nas")
        );
        // Path matching only `/` falls back to first two components instead of `/`.
        assert_eq!(
            resolve_mount_key(Path::new("/mnt/nas2/other/a.pdf"), &mounts),
            PathBuf::from("/mnt/nas2")
        );
        assert_eq!(
            resolve_mount_key(Path::new("/var/data/a/b/c.txt"), &mounts),
            PathBuf::from("/var/data")
        );
        // Distinct mount `/tmp` stays separate from `/mnt/nas`.
        assert_eq!(
            resolve_mount_key(Path::new("/tmp/local/file.txt"), &mounts),
            PathBuf::from("/tmp")
        );
        // Aggregating FUSE mounts (gvfs / kio-fuse) key by first child share, not whole mount.
        assert_eq!(
            resolve_mount_key(
                Path::new("/run/user/1000/gvfs/smb-share:server=a/photos/1.jpg"),
                &mounts
            ),
            PathBuf::from("/run/user/1000/gvfs/smb-share:server=a")
        );
        assert_ne!(
            resolve_mount_key(
                Path::new("/run/user/1000/gvfs/smb-share:server=a/1.jpg"),
                &mounts
            ),
            resolve_mount_key(
                Path::new("/run/user/1000/gvfs/mtp:host=phone/2.jpg"),
                &mounts
            ),
        );
        // kio-fuse lays URLs out as `<scheme>/<authority>/...`: one host's share is keyed
        // apart from another's under the same scheme.
        assert_eq!(
            resolve_mount_key(
                Path::new("/run/user/1000/kio-fuse-abc/sftp/host/file.txt"),
                &mounts
            ),
            PathBuf::from("/run/user/1000/kio-fuse-abc/sftp/host")
        );
        assert_ne!(
            resolve_mount_key(
                Path::new("/run/user/1000/kio-fuse-abc/sftp/dead-host/a.txt"),
                &mounts
            ),
            resolve_mount_key(
                Path::new("/run/user/1000/kio-fuse-abc/sftp/live-host/b.txt"),
                &mounts
            ),
        );
        // Known by its folder's name too (`kio-fuse-XXXXXX`), whatever type it reports.
        assert_eq!(
            resolve_mount_key(
                Path::new("/run/user/1001/kio-fuse-XyZ12/smb/nas/photos/1.jpg"),
                &mounts
            ),
            PathBuf::from("/run/user/1001/kio-fuse-XyZ12/smb/nas")
        );
        // Non-UTF-8 mount point matches losslessly on Unix.
        #[cfg(unix)]
        {
            let non_utf8_mount = PathBuf::from(OsString::from_vec(b"/mnt/raw\xffdir".to_vec()));
            let non_utf8_file = non_utf8_mount.join("file.bin");
            assert_eq!(resolve_mount_key(&non_utf8_file, &mounts), non_utf8_mount);
        }
    }

    /// Recorded links are followed as a walk meets them: a link high up
    /// (`/home -> /usr/home`) takes paths under it to their own place, and only those
    /// under the inner link (`/usr/home/alice/nas -> /mnt/nas`) lead to the share.
    #[test]
    fn recorded_links_are_followed_in_order_and_only_for_paths_under_them() {
        let mounts = vec![
            MountEntry {
                path: PathBuf::from("/usr/home"),
                fs_type: "ext4".to_owned(),
            },
            MountEntry {
                path: PathBuf::from("/mnt/nas"),
                fs_type: "nfs4".to_owned(),
            },
        ];
        let mut aliases = LinkAliases::default();
        aliases.record(Path::new("/home"), Path::new("/usr/home"));
        aliases.record(Path::new("/usr/home/alice/nas"), Path::new("/mnt/nas"));
        assert_eq!(
            aliases.target_key(Path::new("/home/alice/nas/film.mkv"), &mounts),
            Some(PathBuf::from("/mnt/nas"))
        );
        assert_eq!(
            aliases.target_key(Path::new("/home/bob/notes.txt"), &mounts),
            Some(PathBuf::from("/usr/home"))
        );
        assert_eq!(aliases.target_key(Path::new("/srv/data/x"), &mounts), None);
        // A link to its own folder ends within the hop bound.
        aliases.record(Path::new("/srv/loop"), Path::new("/srv"));
        assert_eq!(
            aliases.target_key(Path::new("/srv/loop/loop/loop/x"), &mounts),
            Some(PathBuf::from("/srv/x"))
        );
        // The table stays bounded.
        for n in 0..(MAX_LINK_ALIASES + 10) {
            aliases.record(&PathBuf::from(format!("/l/{n}")), Path::new("/mnt/nas"));
        }
        assert_eq!(aliases.links.len(), MAX_LINK_ALIASES);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_symlinks_bounded_keys_target_mount_instead_of_link_folder() {
        let root =
            std::env::temp_dir().join(format!("matrix-rat-symlink-mount-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home_dir = root.join("home-alice");
        let nas_dir = root.join("mnt-nas");
        std::fs::create_dir_all(&home_dir).unwrap();
        std::fs::create_dir_all(&nas_dir).unwrap();
        let link = home_dir.join("nas");
        std::os::unix::fs::symlink(&nas_dir, &link).unwrap();

        let mounts = vec![
            MountEntry {
                path: home_dir.clone(),
                fs_type: "ext4".to_owned(),
            },
            MountEntry {
                path: nas_dir.clone(),
                fs_type: "nfs4".to_owned(),
            },
        ];
        let through_link = link.join("movie.mp4");
        let resolved = resolve_symlinks_bounded(&through_link);
        assert_eq!(resolved, nas_dir.join("movie.mp4"));
        assert_eq!(resolve_mount_key(&resolved, &mounts), nas_dir);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn progress_read_succeeds_past_open_and_idle_bounds_while_stalled_read_does_not_mark_mount_hung()
     {
        let runner = Arc::new(WorkerFsRunner::new(MAX_WORKER_USER_FS));
        // Steps of a tenth of the idle bound: an oversleep of a busy machine does not make
        // a moving read look stalled.
        let bounds = ReadBounds {
            open_timeout: WAITED_OUT,
            idle_timeout: WAITED_OUT,
            ..roomy_bounds()
        };

        // 1. Slow-but-moving read that exceeds BOTH open_timeout AND a single
        //    idle_timeout by advancing >= 4 KiB per chunk succeeds cleanly!
        let ok = runner
            .run_with_progress(
                PathBuf::from("/mnt/slow-share/video.mp4"),
                bounds,
                |progress| {
                    progress.opened();
                    for _ in 0..12 {
                        std::thread::sleep(WAITED_OUT / 10);
                        progress.bytes(4096);
                    }
                    progress.decoding();
                    std::thread::sleep(Duration::from_millis(20));
                    42usize
                },
            )
            .await
            .expect("slow-but-moving chunked read must succeed past open/idle bounds");
        assert_eq!(ok, 42);

        // 2. Read that opens fine, delivers one chunk, then stalls mid-file returns
        //    `SlowRead` ("Reading that file is too slow.") and does NOT mark the mount hung!
        let release_stall = Arc::new(Barrier::new(2));
        let r_stall = Arc::clone(&release_stall);
        let stall_err = runner
            .run_with_progress(
                PathBuf::from("/mnt/slow-share/stalled.mp4"),
                quick_once_open(),
                move |progress| {
                    progress.opened();
                    progress.bytes(4096);
                    r_stall.wait();
                    0usize
                },
            )
            .await
            .unwrap_err();
        assert_eq!(stall_err, UserPathError::SlowRead);
        assert_eq!(
            stall_err.picture_message(),
            "Reading that file is too slow."
        );

        // Another file on `/mnt/slow-share` STILL runs because SlowRead did NOT poison it!
        let sibling_ok = runner
            .run_with_progress(
                PathBuf::from("/mnt/slow-share/other.jpg"),
                roomy_bounds(),
                |progress| {
                    progress.opened();
                    77usize
                },
            )
            .await
            .expect("mid-file SlowRead must not mark mount hung for sibling files");
        assert_eq!(sibling_ok, 77);

        let r_wait = Arc::clone(&release_stall);
        tokio::task::spawn_blocking(move || r_wait.wait())
            .await
            .unwrap();
        wait_until_idle(&runner).await;
    }

    async fn wait_until_idle(runner: &WorkerFsRunner) {
        for _ in 0..200 {
            if lock_or_recover(&runner.state).in_flight == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(lock_or_recover(&runner.state).in_flight, 0);
    }

    /// For a read whose open never ends, and for one that is refused. On a busy machine a
    /// thread can take longer than this to start: a read that is to do anything else has
    /// [`roomy_bounds`], with only the bound that is to run out made short.
    fn quick_bounds() -> ReadBounds {
        ReadBounds {
            open_timeout: Duration::from_millis(30),
            idle_timeout: Duration::from_millis(80),
            min_progress_bytes: 4096,
            max_total: Duration::from_secs(5),
            decode_timeout: Duration::from_millis(80),
        }
    }

    /// For a read that is to succeed: none of these runs out.
    fn roomy_bounds() -> ReadBounds {
        let ample = Duration::from_secs(20);
        ReadBounds {
            open_timeout: ample,
            idle_timeout: ample,
            min_progress_bytes: 4096,
            max_total: ample,
            decode_timeout: ample,
        }
    }

    /// For a read that opens and is then given up on as too slow.
    fn quick_once_open() -> ReadBounds {
        ReadBounds {
            idle_timeout: quick_bounds().idle_timeout,
            ..roomy_bounds()
        }
    }

    /// A bound that a test waits out, and that a read on a busy machine keeps all the same.
    const WAITED_OUT: Duration = Duration::from_secs(1);

    /// A read the waiter gave up on ("too slow") is told to stop: it ends at its next
    /// chunk and frees its slot, instead of reading on to the end of the file. While it
    /// is still stuck, a retry of the same file is refused rather than given a second
    /// slot.
    #[tokio::test]
    async fn a_read_given_up_on_stops_at_its_next_chunk_and_frees_its_slot() {
        let runner = Arc::new(WorkerFsRunner::new(MAX_WORKER_USER_FS));
        let bounds = quick_once_open();
        let stalled = Arc::new(Barrier::new(2));
        let in_read = Arc::clone(&stalled);
        let chunks_after = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = Arc::clone(&chunks_after);
        let err = runner
            .run_with_progress(
                PathBuf::from("/mnt/slow-cancel/big.mp4"),
                bounds,
                move |progress| {
                    progress.opened();
                    progress.bytes(4096);
                    // One read that takes longer than the idle bound.
                    in_read.wait();
                    // A reader as `upload::prepare_as_with_progress` is: it stops once a
                    // chunk's report says the read is no longer wanted; else up to 400
                    // more chunks of 5 ms (2 s).
                    for _ in 0..400 {
                        std::thread::sleep(Duration::from_millis(5));
                        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        if !progress.bytes(4096) {
                            break;
                        }
                    }
                    0usize
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err, UserPathError::SlowRead);

        // The same file again, while that read is still stuck: refused, no new thread.
        let again = runner
            .run_with_progress(
                PathBuf::from("/mnt/slow-cancel/big.mp4"),
                bounds,
                |progress| {
                    progress.opened();
                    1usize
                },
            )
            .await
            .unwrap_err();
        assert_eq!(again, UserPathError::StillReading);
        assert_eq!(
            again.picture_message(),
            "That file is still being read; try again later or restart."
        );
        assert_eq!(lock_or_recover(&runner.state).spawned_threads, 1);

        // Its read returns: the reader stops at once and its slot is free well within
        // the 2 s it would take to read on.
        let let_go = Arc::clone(&stalled);
        tokio::task::spawn_blocking(move || let_go.wait())
            .await
            .unwrap();
        for _ in 0..50 {
            if lock_or_recover(&runner.state).in_flight == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(lock_or_recover(&runner.state).in_flight, 0);
        assert_eq!(chunks_after.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// A read whose waiter is dropped after the file opened (a session restart) is told
    /// to stop as well.
    #[tokio::test]
    async fn a_read_whose_waiter_is_dropped_after_open_is_told_to_stop() {
        let runner = Arc::new(WorkerFsRunner::new(MAX_WORKER_USER_FS));
        let reading = Arc::new(Barrier::new(2));
        let in_read = Arc::clone(&reading);
        let (told_tx, told_rx) = std::sync::mpsc::channel();
        let for_task = Arc::clone(&runner);
        let task = tokio::spawn(async move {
            for_task
                .run_with_progress(
                    PathBuf::from("/mnt/restart-cancel/clip.mp4"),
                    roomy_bounds(),
                    move |progress| {
                        progress.opened();
                        in_read.wait();
                        // Wait (bounded) for the stop, as a reader between chunks would.
                        for _ in 0..200 {
                            if progress.cancelled() {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        let _ = told_tx.send(progress.cancelled());
                        0usize
                    },
                )
                .await
        });
        let at_read = Arc::clone(&reading);
        tokio::task::spawn_blocking(move || at_read.wait())
            .await
            .unwrap();
        task.abort();
        let _ = task.await;
        let told =
            tokio::task::spawn_blocking(move || told_rx.recv_timeout(Duration::from_secs(3)))
                .await
                .unwrap()
                .expect("the reader ends");
        assert!(told, "the reader is told to stop once its waiter is gone");
        wait_until_idle(&runner).await;
    }

    /// `opened()` that lands just before the open deadline, its event still on its way
    /// when the timer fires, never marks the mount hung: the read goes on under its
    /// progress bound.
    #[tokio::test]
    async fn an_open_that_succeeds_as_the_open_bound_runs_out_never_marks_the_mount_hung() {
        let runner = Arc::new(WorkerFsRunner::new(MAX_WORKER_USER_FS));
        let bounds = ReadBounds {
            open_timeout: WAITED_OUT,
            ..quick_once_open()
        };
        let release = Arc::new(Barrier::new(2));
        let r = Arc::clone(&release);
        let err = runner
            .run_with_progress(
                PathBuf::from("/mnt/race-share/a.bin"),
                bounds,
                move |progress| {
                    // The window between `opened()` setting the flag and its event being
                    // sent, held open: the flag is set, no event comes.
                    if let Some(entry) = lock_or_recover(&progress.state)
                        .active
                        .get_mut(&progress.token)
                    {
                        entry.opened = true;
                    }
                    r.wait();
                    0usize
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err, UserPathError::SlowRead);
        // Another file on that mount still runs.
        let ok = runner
            .run_with_progress(
                PathBuf::from("/mnt/race-share/b.bin"),
                roomy_bounds(),
                |progress| {
                    progress.opened();
                    5usize
                },
            )
            .await
            .expect("the mount answered: it is not hung");
        assert_eq!(ok, 5);
        let r_wait = Arc::clone(&release);
        tokio::task::spawn_blocking(move || r_wait.wait())
            .await
            .unwrap();
        wait_until_idle(&runner).await;
    }

    /// A decode that runs over its bound is told as such, not as a slow read.
    #[tokio::test]
    async fn a_decode_past_its_bound_is_told_as_too_long_to_decode() {
        let runner = Arc::new(WorkerFsRunner::new(MAX_WORKER_USER_FS));
        let bounds = ReadBounds {
            decode_timeout: quick_bounds().decode_timeout,
            ..roomy_bounds()
        };
        let release = Arc::new(Barrier::new(2));
        let r = Arc::clone(&release);
        let err = runner
            .run_with_progress(
                PathBuf::from("/mnt/decode-share/huge.png"),
                bounds,
                move |progress| {
                    progress.opened();
                    progress.bytes(4096);
                    progress.decoding();
                    r.wait();
                    0usize
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err, UserPathError::SlowDecode);
        // Only a picture is decoded; an upload's work may be a video's rewrite.
        assert_eq!(
            err.picture_message(),
            "That picture took too long to decode."
        );
        assert_eq!(err.of_file("huge.png"), "huge.png took too long to process");
        let r_wait = Arc::clone(&release);
        tokio::task::spawn_blocking(move || r_wait.wait())
            .await
            .unwrap();
        wait_until_idle(&runner).await;
    }

    /// With every slot held by a slow read, another read is refused, and the user is told
    /// that a restart frees them: a read parked on a mount that never answers holds its
    /// slot until the app ends.
    #[tokio::test]
    async fn a_read_refused_for_want_of_a_slot_says_a_restart_frees_one() {
        let runner = Arc::new(WorkerFsRunner::new(1));
        let parked = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let holder = {
            let (runner, parked, release) = (
                Arc::clone(&runner),
                Arc::clone(&parked),
                Arc::clone(&release),
            );
            tokio::spawn(async move {
                runner
                    .run_with_progress(
                        PathBuf::from("/mnt/slow-one/a.bin"),
                        ReadBounds {
                            open_timeout: Duration::from_secs(10),
                            ..quick_bounds()
                        },
                        move |_progress| {
                            parked.wait();
                            release.wait();
                            0usize
                        },
                    )
                    .await
            })
        };
        let parked_wait = Arc::clone(&parked);
        tokio::task::spawn_blocking(move || parked_wait.wait())
            .await
            .unwrap();
        let err = runner
            .run_with_progress(PathBuf::from("/mnt/other/b.bin"), quick_bounds(), |_| {
                1usize
            })
            .await
            .unwrap_err();
        assert_eq!(err, UserPathError::Busy);
        assert_eq!(
            err.picture_message(),
            "Too many slow file reads are waiting; try again or restart."
        );
        let r_wait = Arc::clone(&release);
        tokio::task::spawn_blocking(move || r_wait.wait())
            .await
            .unwrap();
        let _ = holder.await;
        wait_until_idle(&runner).await;
    }

    /// Waits until `waiting` reads are in the line for a slot.
    async fn wait_for_line(runner: &WorkerFsRunner, waiting: usize) {
        for _ in 0..500 {
            if lock_or_recover(&runner.state).line.len() == waiting {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("{waiting} reads are to wait for a slot");
    }

    /// Holds a slot of `runner` until the sender given back is dropped.
    async fn hold_a_slot(
        runner: &Arc<WorkerFsRunner>,
        path: &str,
    ) -> (
        std::sync::mpsc::Sender<()>,
        tokio::task::JoinHandle<Result<(), UserPathError>>,
    ) {
        let (let_go, held) = std::sync::mpsc::channel::<()>();
        let (for_task, path) = (Arc::clone(runner), PathBuf::from(path));
        let reading = tokio::spawn(async move {
            let work = move |progress: ReadProgress| {
                progress.opened();
                let _ = held.recv_timeout(Duration::from_secs(20));
            };
            for_task.run_with_progress(path, roomy_bounds(), work).await
        });
        for _ in 0..500 {
            if lock_or_recover(&runner.state).in_flight > 0 {
                return (let_go, reading);
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the read is to take a slot");
    }

    /// The files of a message wait for a slot where all are taken, and get one in the order
    /// they came. One that is not waited for any more is out of the line, and a picture for a
    /// profile, which does not wait, never goes before them.
    #[tokio::test]
    async fn reads_that_wait_get_a_slot_in_the_order_they_came() {
        let runner = Arc::new(WorkerFsRunner::new(1));
        let (let_go, holder) = hold_a_slot(&runner, "/mnt/one/a.bin").await;
        let bounds = ReadBounds {
            open_timeout: WAITED_OUT,
            ..roomy_bounds()
        };
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut waiting = Vec::new();
        for n in 1..=3usize {
            let (for_task, order) = (Arc::clone(&runner), Arc::clone(&order));
            waiting.push(tokio::spawn(async move {
                let path = PathBuf::from(format!("/mnt/turns/{n}.bin"));
                let work = move |progress: ReadProgress| {
                    progress.opened();
                    order.lock().unwrap().push(n);
                };
                for_task
                    .run(path, bounds, WhenFull::Wait, || true, work)
                    .await
            }));
            wait_for_line(&runner, n).await;
        }
        let picture = runner
            .run_with_progress(PathBuf::from("/mnt/two/me.png"), quick_bounds(), |_| ())
            .await;
        assert_eq!(picture, Err(UserPathError::Busy));
        waiting[1].abort();
        wait_for_line(&runner, 2).await;
        // Longer than a file may take to open: that time counts from its turn on.
        tokio::time::sleep(bounds.open_timeout + Duration::from_millis(100)).await;
        drop(let_go);
        assert_eq!(holder.await.unwrap(), Ok(()));
        let mut ended = Vec::new();
        for read in waiting {
            ended.push(read.await.ok());
        }
        assert_eq!(ended, [Some(Ok(())), None, Some(Ok(()))]);
        assert_eq!(*order.lock().unwrap(), [1, 3]);
        wait_until_idle(&runner).await;
        assert!(lock_or_recover(&runner.state).line.is_empty());
    }

    /// The user has taken out a file by the time its turn comes: it is not read, and the slot is
    /// for the next.
    #[tokio::test]
    async fn a_read_that_does_not_begin_leaves_its_slot_to_the_next() {
        let runner = WorkerFsRunner::new(1);
        let read = Arc::new(AtomicBool::new(false));
        for begins in [false, true] {
            let path = PathBuf::from("/mnt/turns/taken-out.bin");
            let was = Arc::clone(&read);
            let work = move |_: ReadProgress| was.store(true, Ordering::SeqCst);
            let ended = runner.run(path, roomy_bounds(), WhenFull::Wait, || begins, work);
            // (One that waits in the line does so without a limit.)
            let ended = tokio::time::timeout(Duration::from_secs(5), ended).await;
            let ended = ended.expect("the slot is free");
            assert_eq!(ended.is_ok(), begins);
            assert_eq!(read.load(Ordering::SeqCst), begins);
        }
        wait_until_idle(&runner).await;
    }

    /// Slots of its own for what a test reads in turn from one folder: the others are shared by
    /// all tests.
    pub(crate) struct OwnSlots {
        runner: &'static WorkerFsRunner,
        folder: PathBuf,
    }

    static OWN: Mutex<Vec<(PathBuf, &'static WorkerFsRunner)>> = Mutex::new(Vec::new());

    impl OwnSlots {
        pub(crate) fn new(folder: &Path, slots: usize) -> Self {
            Self::at(folder, WorkerFsRunner::new(slots))
        }

        /// [`Self::new`], where nothing waits behind a read that was given up on.
        pub(crate) fn impatient(folder: &Path, slots: usize) -> Self {
            let mut runner = WorkerFsRunner::new(slots);
            runner.given_up_wait = Duration::ZERO;
            Self::at(folder, runner)
        }

        fn at(folder: &Path, runner: WorkerFsRunner) -> Self {
            let runner: &'static WorkerFsRunner = Box::leak(Box::new(runner));
            let folder = folder.to_owned();
            lock_or_recover(&OWN).push((folder.clone(), runner));
            Self { runner, folder }
        }

        pub(super) fn of(path: &Path) -> Option<&'static WorkerFsRunner> {
            let own = lock_or_recover(&OWN);
            let mut own = own.iter().rev();
            own.find_map(|(folder, runner)| path.starts_with(folder).then_some(*runner))
        }

        /// The file `name` is read until the sender is dropped, once its turn comes. Aborted, the
        /// read is given up on, and goes on for as long.
        pub(crate) fn reads(
            &self,
            name: &str,
        ) -> (std::sync::mpsc::Sender<()>, tokio::task::JoinHandle<()>) {
            let (let_go, held) = std::sync::mpsc::channel::<()>();
            let (runner, path) = (self.runner, self.folder.join(name));
            let work = move |progress: ReadProgress| {
                progress.opened();
                // (Longer than any test waits for something: it is not to go on because of this.)
                let _ = held.recv_timeout(Duration::from_secs(120));
            };
            let reading = tokio::spawn(async move {
                let read = runner.run(path, roomy_bounds(), WhenFull::Wait, || true, work);
                let _ = read.await;
            });
            (let_go, reading)
        }

        /// Waits until so many are being read, and so many wait for that.
        pub(crate) async fn wait_for(&self, read: usize, waiting: usize) {
            for _ in 0..4_000 {
                let now = {
                    let state = lock_or_recover(&self.runner.state);
                    let opened = state.active.values().filter(|entry| entry.opened);
                    (opened.count(), state.line.len())
                };
                if now == (read, waiting) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("{read} are to be read, and {waiting} to wait");
        }
    }

    impl Drop for OwnSlots {
        fn drop(&mut self) {
            lock_or_recover(&OWN).retain(|(folder, _)| *folder != self.folder);
        }
    }

    /// A slot is free, and the one that waits for it has not been woken up yet: a picture for
    /// a profile is refused all the same, and does not take the slot before it.
    #[tokio::test]
    async fn a_read_that_does_not_wait_takes_no_slot_from_the_line() {
        let runner = WorkerFsRunner::new(1);
        let picture = || {
            let path = PathBuf::from("/mnt/two/me.png");
            runner.run_with_progress(path, roomy_bounds(), |_| ())
        };
        lock_or_recover(&runner.state).line.push_back(0);
        assert_eq!(picture().await, Err(UserPathError::Busy));
        lock_or_recover(&runner.state).line.clear();
        assert_eq!(picture().await, Ok(()));
        wait_until_idle(&runner).await;
    }

    /// All slots are held by reads given up on: one that waits gets the first that ends. If
    /// none does it hears so before long, as they may hang until the app ends.
    #[tokio::test]
    async fn a_read_does_not_wait_for_good_for_reads_given_up_on() {
        let mut runner = WorkerFsRunner::new(1);
        runner.given_up_wait = Duration::from_millis(500);
        let runner = Arc::new(runner);
        for ends in [false, true] {
            let (let_go, held) = std::sync::mpsc::channel::<()>();
            let stuck = PathBuf::from(format!("/mnt/stuck-{ends}/a.bin"));
            let given_up = runner
                .run_with_progress(stuck, quick_once_open(), move |progress| {
                    progress.opened();
                    let _ = held.recv_timeout(Duration::from_secs(20));
                })
                .await;
            assert_eq!(given_up, Err(UserPathError::SlowRead));
            let for_task = Arc::clone(&runner);
            let waiting = tokio::spawn(async move {
                let path = PathBuf::from("/mnt/fine/b.bin");
                let work = |progress: ReadProgress| progress.opened();
                for_task
                    .run(path, roomy_bounds(), WhenFull::Wait, || true, work)
                    .await
            });
            wait_for_line(&runner, 1).await;
            if ends {
                drop(let_go);
                assert_eq!(waiting.await.unwrap(), Ok(true));
            } else {
                assert_eq!(waiting.await.unwrap(), Err(UserPathError::Busy));
                drop(let_go);
            }
            wait_until_idle(&runner).await;
        }
    }

    /// A read of `path` that says that it has the file open once it is told so, and that it works on
    /// what it has read right after that if it is to. It ends when the sender is dropped.
    fn is_read(
        runner: &Arc<WorkerFsRunner>,
        path: &str,
        works: bool,
    ) -> (
        std::sync::mpsc::Sender<()>,
        tokio::task::JoinHandle<Result<(), UserPathError>>,
    ) {
        let (tell, told) = std::sync::mpsc::channel::<()>();
        let (for_task, path) = (Arc::clone(runner), PathBuf::from(path));
        let reading = tokio::spawn(async move {
            let work = move |progress: ReadProgress| {
                let _ = told.recv_timeout(WAITED_OUT * 20);
                progress.opened();
                if works {
                    progress.decoding();
                }
                let _ = told.recv_timeout(WAITED_OUT * 20);
            };
            for_task
                .run(path, roomy_bounds(), WhenFull::Wait, || true, work)
                .await
        });
        (tell, reading)
    }

    async fn is_so(runner: &WorkerFsRunner, what: &str, is_so: impl Fn(&WorkerFsState) -> bool) {
        for _ in 0..4_000 {
            if is_so(&lock_or_recover(&runner.state)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("{what}");
    }

    async fn is_given_up(runner: &WorkerFsRunner, reading: tokio::task::JoinHandle<impl Send>) {
        reading.abort();
        assert!(reading.await.is_err());
        let given_up = |state: &WorkerFsState| state.active.values().any(|it| it.is_given_up());
        assert!(given_up(&lock_or_recover(&runner.state)));
    }

    /// The user takes out a file in the moment in which it is being opened. Nobody knows whether
    /// its disk answers. The next file there claims no slot before that is seen, and is not
    /// refused; another waits for neither.
    #[tokio::test]
    async fn the_next_file_waits_until_it_is_seen_whether_the_disk_answers() {
        for answers in [true, false] {
            let mut runner = WorkerFsRunner::new(3);
            // (If the disk answers, that is what the next file goes on after, and not some time.)
            let wait = if answers { 60_000 } else { 500 };
            runner.given_up_wait = Duration::from_millis(wait);
            // (Whatever is mounted where this runs.)
            lock_or_recover(&runner.state).mounts_override = Some(Vec::new());
            let runner = Arc::new(runner);
            let (first, reading) = is_read(&runner, "/mnt/one/a.bin", false);
            is_so(&runner, "it takes a slot", |state| state.in_flight == 1).await;
            is_given_up(&runner, reading).await;
            let (second, reading) = is_read(&runner, "/mnt/one/b.bin", false);
            let elsewhere = runner.run(
                PathBuf::from("/mnt/two/c.bin"),
                roomy_bounds(),
                WhenFull::Wait,
                || true,
                |progress| progress.opened(),
            );
            assert_eq!(elsewhere.await, Ok(true));
            {
                let state = lock_or_recover(&runner.state);
                assert_eq!((state.spawned_threads, state.line.len()), (2, 0));
            }
            // A picture for a profile does not wait.
            let picture = PathBuf::from("/mnt/one/me.png");
            let picture = runner.run_with_progress(picture, quick_bounds(), |_| ());
            assert_eq!(picture.await, Err(UserPathError::Hung));
            if answers {
                // (Its file is open now. It still reads.)
                first.send(()).unwrap();
                is_so(&runner, "the next takes a slot", |state| {
                    state.in_flight == 2
                })
                .await;
                drop(second);
                assert_eq!(reading.await.unwrap(), Ok(()));
                drop(first);
            } else {
                assert_eq!(reading.await.unwrap(), Err(UserPathError::Hung));
                drop((first, second));
            }
            wait_until_idle(&runner).await;
        }
    }

    /// The same if its disk does not answer: the next file hears of that when it is clear, and does
    /// not wait on as it would for a read that may still end.
    #[tokio::test]
    async fn the_next_file_hears_that_the_disk_hangs_as_soon_as_that_is_clear() {
        let mut runner = WorkerFsRunner::new(3);
        runner.given_up_wait = Duration::from_secs(60);
        // (Whatever is mounted where this runs.)
        lock_or_recover(&runner.state).mounts_override = Some(Vec::new());
        let runner = Arc::new(runner);
        let (let_go, held) = std::sync::mpsc::channel::<()>();
        let bounds = ReadBounds {
            open_timeout: Duration::from_millis(500),
            ..roomy_bounds()
        };
        let work = move |_: ReadProgress| {
            let _ = held.recv_timeout(Duration::from_secs(60));
        };
        let for_task = Arc::clone(&runner);
        let reading = tokio::spawn(async move {
            let path = PathBuf::from("/mnt/one/a.bin");
            let read = for_task.run(path, bounds, WhenFull::Wait, || true, work);
            read.await
        });
        is_so(&runner, "it takes a slot", |state| state.in_flight == 1).await;
        is_given_up(&runner, reading).await;
        let path = PathBuf::from("/mnt/one/b.bin");
        let next = runner.run(path, roomy_bounds(), WhenFull::Wait, || true, |_| ());
        let next = tokio::time::timeout(Duration::from_secs(20), next).await;
        assert_eq!(next, Ok(Err(UserPathError::Hung)));
        drop(let_go);
        wait_until_idle(&runner).await;
    }

    /// The user takes out a file while it is read, and sends it again at once.
    #[tokio::test]
    async fn the_same_file_waits_until_the_read_that_was_given_up_ends() {
        for ends in [true, false] {
            let mut runner = WorkerFsRunner::new(3);
            runner.given_up_wait = Duration::from_millis(500);
            let runner = Arc::new(runner);
            let (first, reading) = is_read(&runner, "/mnt/one/a.bin", false);
            first.send(()).unwrap();
            is_so(&runner, "it is open", |state| {
                state.active.values().any(|entry| entry.opened)
            })
            .await;
            is_given_up(&runner, reading).await;
            let (again, reading) = is_read(&runner, "/mnt/one/a.bin", false);
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(!reading.is_finished());
            assert_eq!(lock_or_recover(&runner.state).spawned_threads, 1);
            drop(again);
            if ends {
                drop(first);
                assert_eq!(reading.await.unwrap(), Ok(()));
            } else {
                assert_eq!(reading.await.unwrap(), Err(UserPathError::StillReading));
                drop(first);
            }
            wait_until_idle(&runner).await;
        }
    }

    /// Big pictures are taken out one after the other while they are made ready. That ends by
    /// itself, and is no disk that does not answer: the next waits for a slot longer than it would
    /// for such a disk.
    #[tokio::test]
    async fn a_read_waits_for_the_work_on_files_that_were_given_up() {
        for same in [false, true] {
            let mut runner = WorkerFsRunner::new(1);
            runner.given_up_wait = Duration::from_millis(50);
            let runner = Arc::new(runner);
            let (first, reading) = is_read(&runner, "/mnt/one/a.png", true);
            first.send(()).unwrap();
            is_so(&runner, "it is worked on", |state| {
                state.active.values().any(|it| it.works_until.is_some())
            })
            .await;
            is_given_up(&runner, reading).await;
            let path = if same {
                "/mnt/one/a.png"
            } else {
                "/mnt/one/b.png"
            };
            let (next, reading) = is_read(&runner, path, false);
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(!reading.is_finished(), "{same}");
            assert_eq!(lock_or_recover(&runner.state).in_flight, 1);
            drop((first, next));
            assert_eq!(reading.await.unwrap(), Ok(()));
            wait_until_idle(&runner).await;
        }
    }

    /// Nobody waits as long as the work on a file may take where that work is over sooner: at the
    /// end of the time for the whole read. Nor where it was begun after the user took the file out,
    /// which it should not be.
    #[tokio::test]
    async fn a_read_waits_for_work_only_for_as_long_as_that_is_wanted() {
        for is_wanted in [true, false] {
            let mut runner = WorkerFsRunner::new(1);
            runner.given_up_wait = Duration::from_millis(50);
            let runner = Arc::new(runner);
            let (let_go, held) = std::sync::mpsc::channel::<()>();
            let bounds = ReadBounds {
                max_total: Duration::from_millis(if is_wanted { 500 } else { 60_000 }),
                decode_timeout: Duration::from_secs(3_600),
                ..roomy_bounds()
            };
            let work = move |progress: ReadProgress| {
                progress.opened();
                while !is_wanted && !progress.cancelled() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                progress.decoding();
                let _ = held.recv_timeout(Duration::from_secs(60));
            };
            let for_task = Arc::clone(&runner);
            let reading = tokio::spawn(async move {
                let path = PathBuf::from("/mnt/one/a.png");
                let read = for_task.run(path, bounds, WhenFull::Wait, || true, work);
                read.await
            });
            if is_wanted {
                assert_eq!(reading.await.unwrap(), Err(UserPathError::SlowDecode));
            } else {
                is_so(&runner, "it is open", |state| {
                    state.active.values().any(|entry| entry.opened)
                })
                .await;
                is_given_up(&runner, reading).await;
            }
            let path = PathBuf::from("/mnt/one/b.png");
            let next = runner.run(path, roomy_bounds(), WhenFull::Wait, || true, |_| ());
            let next = tokio::time::timeout(Duration::from_secs(20), next).await;
            assert_eq!(next, Ok(Err(UserPathError::Busy)), "{is_wanted}");
            drop(let_go);
            wait_until_idle(&runner).await;
        }
    }

    /// Work that takes longer than it may counts as any read that was given up on, also if a read
    /// began to wait for it before that.
    #[tokio::test]
    async fn a_read_does_not_wait_for_work_that_never_ends() {
        for waits_before in [false, true] {
            let mut runner = WorkerFsRunner::new(1);
            runner.given_up_wait = Duration::from_millis(50);
            let runner = Arc::new(runner);
            let (let_go, held) = std::sync::mpsc::channel::<()>();
            let bounds = ReadBounds {
                decode_timeout: Duration::from_millis(300),
                ..roomy_bounds()
            };
            let work = move |progress: ReadProgress| {
                progress.opened();
                progress.decoding();
                let _ = held.recv_timeout(Duration::from_secs(20));
            };
            let for_task = Arc::clone(&runner);
            let given_up = tokio::spawn(async move {
                let path = PathBuf::from("/mnt/one/a.png");
                for_task
                    .run(path, bounds, WhenFull::Wait, || true, work)
                    .await
            });
            if waits_before {
                is_so(&runner, "it is worked on", |state| {
                    state.active.values().any(|it| it.works_until.is_some())
                })
                .await;
                is_given_up(&runner, given_up).await;
            } else {
                assert_eq!(given_up.await.unwrap(), Err(UserPathError::SlowDecode));
            }
            let path = PathBuf::from("/mnt/one/b.png");
            let next = runner.run(path, roomy_bounds(), WhenFull::Wait, || true, |_| ());
            let next = tokio::time::timeout(Duration::from_secs(10), next).await;
            assert_eq!(next, Ok(Err(UserPathError::Busy)), "{waits_before}");
            drop(let_go);
            wait_until_idle(&runner).await;
        }
    }

    /// Only so many reads wait at a time: one more is refused.
    #[tokio::test]
    async fn the_line_for_a_slot_is_bounded() {
        let runner = Arc::new(WorkerFsRunner::new(1));
        let (let_go, holder) = hold_a_slot(&runner, "/mnt/one/a.bin").await;
        let mut waiting = tokio::task::JoinSet::new();
        for n in 1..=MAX_IN_LINE {
            let for_task = Arc::clone(&runner);
            waiting.spawn(async move {
                let path = PathBuf::from(format!("/mnt/line/{n}.bin"));
                for_task
                    .run(path, roomy_bounds(), WhenFull::Wait, || true, |_| ())
                    .await
            });
            wait_for_line(&runner, n).await;
        }
        let path = PathBuf::from("/mnt/line/more.bin");
        let more = runner.run(path, quick_bounds(), WhenFull::Wait, || true, |_| ());
        assert_eq!(more.await, Err(UserPathError::Busy));
        drop(let_go);
        assert_eq!(holder.await.unwrap(), Ok(()));
        while let Some(read) = waiting.join_next().await {
            assert_eq!(read.unwrap(), Ok(()));
        }
        wait_until_idle(&runner).await;
    }

    /// A home folder with a link into a network mount (`~/nas -> /mnt/nas`), both
    /// listed as mounts, in a temp folder of the test's own.
    #[cfg(unix)]
    pub(crate) struct LinkedShare {
        pub(crate) root: PathBuf,
        pub(crate) home: PathBuf,
        pub(crate) nas: PathBuf,
        pub(crate) link: PathBuf,
    }

    #[cfg(unix)]
    impl LinkedShare {
        pub(crate) fn new(label: &str) -> Self {
            // Resolved, so the only link the walks meet is the test's own.
            let tmp = std::fs::canonicalize(std::env::temp_dir()).unwrap();
            let root = tmp.join(format!("matrix-rat-linked-{label}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let home = root.join("home-alice");
            let nas = root.join("mnt-nas");
            std::fs::create_dir_all(home.join("docs")).unwrap();
            std::fs::create_dir_all(&nas).unwrap();
            let link = home.join("nas");
            std::os::unix::fs::symlink(&nas, &link).unwrap();
            Self {
                root,
                home,
                nas,
                link,
            }
        }

        pub(crate) fn mounts(&self) -> Vec<MountEntry> {
            vec![
                MountEntry {
                    path: self.home.clone(),
                    fs_type: "ext4".to_owned(),
                },
                MountEntry {
                    path: self.nas.clone(),
                    fs_type: "nfs4".to_owned(),
                },
            ]
        }
    }

    #[cfg(unix)]
    impl Drop for LinkedShare {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// A read through a link to a mount that then hangs marks the target; retries
    /// through the link are refused without a thread (the slot bound holds), and a file
    /// beside the link still reads.
    #[cfg(unix)]
    #[tokio::test]
    async fn retries_through_a_link_to_a_hung_mount_are_refused_without_a_thread() {
        let share = LinkedShare::new("worker-retry");
        let runner = Arc::new(WorkerFsRunner::new(MAX_WORKER_USER_FS));
        lock_or_recover(&runner.state).mounts_override = Some(share.mounts());
        let bounds = quick_bounds();
        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let s = Arc::clone(&started);
        let r = Arc::clone(&release);
        let err = runner
            .run_with_progress(share.link.join("movie.mp4"), bounds, move |_progress| {
                // The walk got through; the open on the dead share hangs.
                s.wait();
                r.wait();
                0usize
            })
            .await
            .unwrap_err();
        assert_eq!(err, UserPathError::TimedOut);
        let s_wait = Arc::clone(&started);
        tokio::task::spawn_blocking(move || s_wait.wait())
            .await
            .unwrap();

        for n in 0..4 {
            let retry = runner
                .run_with_progress(share.link.join(format!("other-{n}.mp4")), bounds, |_| {
                    1usize
                })
                .await
                .unwrap_err();
            assert_eq!(retry, UserPathError::Hung);
        }
        assert_eq!(lock_or_recover(&runner.state).spawned_threads, 1);

        let ok = runner
            .run_with_progress(
                share.home.join("docs/report.pdf"),
                roomy_bounds(),
                |progress| {
                    progress.opened();
                    2usize
                },
            )
            .await
            .expect("a file beside the link still reads");
        assert_eq!(ok, 2);

        let r_wait = Arc::clone(&release);
        tokio::task::spawn_blocking(move || r_wait.wait())
            .await
            .unwrap();
        wait_until_idle(&runner).await;
    }

    /// A walk that hangs inside the link's target (a dead mount whose cached entries
    /// expired) has keyed the target already: the target is marked hung, the home folder
    /// holding the link is not.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_walk_that_hangs_inside_a_links_target_marks_the_target_not_the_links_folder() {
        let share = LinkedShare::new("worker-walk");
        let runner = Arc::new(WorkerFsRunner::new(MAX_WORKER_USER_FS));
        let at_hop = Arc::new(Barrier::new(2));
        let resume = Arc::new(Barrier::new(2));
        {
            let mut state = lock_or_recover(&runner.state);
            state.mounts_override = Some(share.mounts());
            state.pause_after_hop = Some((Arc::clone(&at_hop), Arc::clone(&resume)));
        }
        let bounds = quick_bounds();
        let err = runner
            .run_with_progress(share.link.join("deep/movie.mp4"), bounds, |_| 0usize)
            .await
            .unwrap_err();
        assert_eq!(err, UserPathError::TimedOut);
        let hop_wait = Arc::clone(&at_hop);
        tokio::task::spawn_blocking(move || hop_wait.wait())
            .await
            .unwrap();

        let ok = runner
            .run_with_progress(
                share.home.join("docs/report.pdf"),
                roomy_bounds(),
                |progress| {
                    progress.opened();
                    3usize
                },
            )
            .await
            .expect("the home folder holding the link is not marked hung");
        assert_eq!(ok, 3);
        let refused = runner
            .run_with_progress(share.nas.join("film.mkv"), bounds, |_| 4usize)
            .await
            .unwrap_err();
        assert_eq!(refused, UserPathError::Hung);

        let resume_wait = Arc::clone(&resume);
        tokio::task::spawn_blocking(move || resume_wait.wait())
            .await
            .unwrap();
        wait_until_idle(&runner).await;
    }

    #[tokio::test]
    async fn worker_user_path_runner_bounds_hung_mount_and_aborted_waiter_caps_slots() {
        let runner = Arc::new(WorkerFsRunner::new(MAX_WORKER_USER_FS));
        let bounds = quick_bounds();

        // 1. Open hang times out within short open_timeout and marks the mount hung.
        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let s = Arc::clone(&started);
        let r = Arc::clone(&release);
        let err = runner
            .run_with_progress(
                PathBuf::from("/mnt/dead-worker/a.bin"),
                bounds,
                move |_progress| {
                    s.wait();
                    r.wait();
                    1usize
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err, UserPathError::TimedOut);

        let started_wait = Arc::clone(&started);
        tokio::task::spawn_blocking(move || started_wait.wait())
            .await
            .unwrap();

        for n in 0..4 {
            let retry_err = runner
                .run_with_progress(
                    PathBuf::from(format!("/mnt/dead-worker/file-{n}.bin")),
                    bounds,
                    |_| 2usize,
                )
                .await
                .unwrap_err();
            assert_eq!(retry_err, UserPathError::Hung);
        }
        assert_eq!(lock_or_recover(&runner.state).spawned_threads, 1);
        assert_eq!(lock_or_recover(&runner.state).in_flight, 1);

        // 2. Aborting a waiter before `opened()` (simulating session restart/respawn)
        //    marks that mount hung immediately so retries never leak all 4 slots.
        let started2 = Arc::new(Barrier::new(2));
        let release2 = Arc::new(Barrier::new(2));
        let s2 = Arc::clone(&started2);
        let r2 = Arc::clone(&release2);
        let runner_for_abort = Arc::clone(&runner);
        let long_bounds = ReadBounds {
            open_timeout: Duration::from_secs(10),
            ..bounds
        };
        let task = tokio::spawn(async move {
            runner_for_abort
                .run_with_progress(
                    PathBuf::from("/mnt/dead-aborted/x.bin"),
                    long_bounds,
                    move |_progress| {
                        s2.wait();
                        r2.wait();
                        3usize
                    },
                )
                .await
        });
        let s2_wait = Arc::clone(&started2);
        tokio::task::spawn_blocking(move || s2_wait.wait())
            .await
            .unwrap();
        task.abort();
        let _ = task.await;

        let after_abort = runner
            .run_with_progress(
                PathBuf::from("/mnt/dead-aborted/y.bin"),
                long_bounds,
                |_| 4usize,
            )
            .await
            .unwrap_err();
        assert_eq!(
            after_abort,
            UserPathError::Hung,
            "aborted unopened waiter must mark mount hung so retries never claim extra slots"
        );
        assert_eq!(lock_or_recover(&runner.state).spawned_threads, 2);
        assert_eq!(lock_or_recover(&runner.state).in_flight, 2);

        // 3. A healthy path on a different folder still runs and succeeds cleanly.
        let ok = runner
            .run_with_progress(
                std::env::temp_dir().join("healthy-worker-read.bin"),
                roomy_bounds(),
                |progress| {
                    progress.opened();
                    99usize
                },
            )
            .await
            .expect("healthy path must still succeed while other mounts are hung");
        assert_eq!(ok, 99);

        let r_wait = Arc::clone(&release);
        let r2_wait = Arc::clone(&release2);
        tokio::task::spawn_blocking(move || {
            r_wait.wait();
            r2_wait.wait();
        })
        .await
        .unwrap();
        for _ in 0..50 {
            if lock_or_recover(&runner.state).in_flight == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(lock_or_recover(&runner.state).in_flight, 0);
    }
}
