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
pub(crate) mod tests;
