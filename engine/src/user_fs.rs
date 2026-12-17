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
//! 2. Bounded component-by-component symlink resolution ([`resolve_symlinks_bounded`]) run
//!    only on detached OS threads so a symlink into a dead mount keys the target mount
//!    rather than the home folder.
//! 3. [`run_user_path_read_progress`]: bounded detached-thread execution for the Matrix
//!    worker's user-path reads (`matrix/upload.rs` and `matrix/people.rs`), separating a
//!    short open/metadata hang timeout (the only phase that marks a mount hung) from a
//!    progress-based chunk-read idle bound and decode bound so slow-but-moving reads of
//!    large files on healthy network mounts succeed.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use crate::locks::lock_or_recover;
use crate::time::Instant;

/// Maximum concurrent detached OS threads reserved for worker user-path reads.
pub(crate) const MAX_WORKER_USER_FS: usize = 4;

/// Maximum symlink hops followed by [`resolve_symlinks_bounded`].
const MAX_SYMLINK_HOPS: usize = 16;

/// Progress threshold (4 KiB) that resets the chunk-read idle timer while reading a file.
pub(crate) const MIN_READ_PROGRESS_BYTES: usize = 4 * 1024;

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
    /// Bounds for uploading a user file from disk (`matrix/upload.rs`): 5 s open/stat
    /// hang check, 30 s idle timeout per 4 KiB read, 30 min total ceiling, 30 s decode.
    pub(crate) const fn for_upload() -> Self {
        Self {
            open_timeout: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(30),
            min_progress_bytes: MIN_READ_PROGRESS_BYTES,
            max_total: Duration::from_secs(30 * 60),
            decode_timeout: Duration::from_secs(30),
        }
    }

    /// Bounds for reading and decoding an avatar image from disk (`matrix/people.rs`):
    /// 5 s open/stat hang check, 30 s idle timeout per 4 KiB read, 10 min total ceiling,
    /// 15 s image decode bound.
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
#[derive(Clone)]
pub(crate) struct ReadProgress {
    tx: UnboundedSender<ProgressEvent>,
    state: Arc<Mutex<WorkerFsState>>,
    token: u64,
}

impl ReadProgress {
    /// Marks that `open` + `metadata` succeeded on the mount (mount is answering; future
    /// read/decode stalls will report [`UserPathError::SlowRead`] without marking the
    /// mount hung).
    pub(crate) fn opened(&self) {
        {
            let mut guard = lock_or_recover(&self.state);
            if let Some(entry) = guard.active.get_mut(&self.token) {
                entry.opened = true;
            }
        }
        let _ = self.tx.send(ProgressEvent::Opened);
    }

    /// Records `count` bytes read from the open file.
    pub(crate) fn bytes(&self, count: usize) {
        if count > 0 {
            let _ = self.tx.send(ProgressEvent::Bytes(count));
        }
    }

    /// Marks that reading finished and post-read decoding (thumbnail/avatar) has begun.
    pub(crate) fn decoding(&self) {
        let _ = self.tx.send(ProgressEvent::Decoding);
    }
}

/// Failure returned when a worker user-path read cannot complete on its detached runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UserPathError {
    /// Another read targeting the same mount/folder is already hung past its open timeout.
    Hung,
    /// Open/metadata timed out (its mount/folder is now marked hung until the thread exits).
    TimedOut,
    /// Bytes arrived after open, then reading or decoding stalled past its progress bound.
    SlowRead,
    /// All detached worker user-path slots are currently busy with other slow reads.
    Busy,
    /// The detached thread panicked or could not be spawned.
    Failed,
}

impl UserPathError {
    pub(crate) const fn user_message(self) -> &'static str {
        match self {
            Self::Hung | Self::TimedOut => {
                "The disk with that file did not answer (a network mount?)."
            }
            Self::SlowRead => "Reading that file is too slow.",
            Self::Busy => "Too many slow file reads are waiting; try again shortly.",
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
fn normalize_lexical(path: &Path) -> PathBuf {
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

/// Resolves symlinks along `path` component-by-component (up to [`MAX_SYMLINK_HOPS`]) so a
/// symlink pointing onto a network mount keys the target mount rather than the link's
/// folder. Call ONLY from a detached OS thread, AFTER recording the lexical fallback key.
pub(crate) fn resolve_symlinks_bounded(path: &Path) -> PathBuf {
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
                        let mut rebuilt = base;
                        for rest in comps {
                            rebuilt.push(rest.as_os_str());
                        }
                        current = normalize_lexical(&rebuilt);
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
    open_deadline: Instant,
    opened: bool,
    hung: bool,
}

impl WorkerActiveEntry {
    fn is_hung(&self, now: Instant) -> bool {
        self.hung || (!self.opened && now >= self.open_deadline)
    }
}

#[derive(Default)]
struct WorkerFsState {
    in_flight: usize,
    next_token: u64,
    mounts: Vec<MountEntry>,
    active: HashMap<u64, WorkerActiveEntry>,
    #[cfg(test)]
    spawned_threads: usize,
}

struct WorkerFsRunner {
    state: Arc<Mutex<WorkerFsState>>,
    max_in_flight: usize,
}

impl WorkerFsRunner {
    fn new(max_in_flight: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(WorkerFsState::default())),
            max_in_flight: max_in_flight.max(1),
        }
    }

    async fn run_with_progress<T: Send + 'static>(
        &self,
        path: PathBuf,
        bounds: ReadBounds,
        work: impl FnOnce(ReadProgress) -> T + Send + 'static,
    ) -> Result<T, UserPathError> {
        let now = Instant::now();
        let open_deadline = now + bounds.open_timeout;
        let total_deadline = now + bounds.max_total;
        let token = {
            let mut guard = lock_or_recover(&self.state);
            let key = resolve_mount_key(&path, &guard.mounts);
            if guard
                .active
                .values()
                .any(|entry| entry.is_hung(now) && entry.key == key)
            {
                return Err(UserPathError::Hung);
            }
            if guard.in_flight >= self.max_in_flight {
                return Err(UserPathError::Busy);
            }
            guard.next_token += 1;
            let token = guard.next_token;
            guard.in_flight += 1;
            #[cfg(test)]
            {
                guard.spawned_threads += 1;
            }
            guard.active.insert(
                token,
                WorkerActiveEntry {
                    key,
                    open_deadline,
                    opened: false,
                    hung: false,
                },
            );
            token
        };

        struct WorkerSlot {
            state: Arc<Mutex<WorkerFsState>>,
            token: u64,
        }
        impl Drop for WorkerSlot {
            fn drop(&mut self) {
                let mut guard = lock_or_recover(&self.state);
                guard.in_flight = guard.in_flight.saturating_sub(1);
                guard.active.remove(&self.token);
            }
        }

        // If the async waiter is aborted (session restart/respawn) while the OS thread is
        // still stuck before `opened`, flag the entry hung immediately so retries on the
        // same dead mount do not claim additional slots (and clear automatically if the
        // thread exits on a healthy disk).
        struct WaiterGuard {
            state: Arc<Mutex<WorkerFsState>>,
            token: u64,
            done: bool,
        }
        impl Drop for WaiterGuard {
            fn drop(&mut self) {
                if self.done {
                    return;
                }
                let mut guard = lock_or_recover(&self.state);
                if let Some(entry) = guard.active.get_mut(&self.token)
                    && !entry.opened
                {
                    entry.hung = true;
                }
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
        };
        let spawn = std::thread::Builder::new()
            .name("matrix-rat-user-fs".to_owned())
            .spawn(move || {
                let _slot = WorkerSlot {
                    state: Arc::clone(&state),
                    token,
                };
                // Refresh Linux mountinfo on this detached thread (never on async threads)
                // and resolve symlinks after recording the lexical key so a hang marks the
                // target mount (or the link's folder if symlink resolution itself hangs).
                let mounts = read_mount_points();
                if !mounts.is_empty() {
                    let lexical_key = resolve_mount_key(&thread_path, &mounts);
                    {
                        let mut guard = lock_or_recover(&state);
                        guard.mounts = mounts.clone();
                        if let Some(entry) = guard.active.get_mut(&token) {
                            entry.key = lexical_key;
                        }
                    }
                    let resolved = resolve_symlinks_bounded(&thread_path);
                    let target_key = resolve_mount_key(&resolved, &mounts);
                    let mut guard = lock_or_recover(&state);
                    if let Some(entry) = guard.active.get_mut(&token) {
                        entry.key = target_key;
                    }
                } else {
                    let resolved = resolve_symlinks_bounded(&thread_path);
                    let target_key = resolve_mount_key(&resolved, &[]);
                    let mut guard = lock_or_recover(&state);
                    if let Some(entry) = guard.active.get_mut(&token) {
                        entry.key = target_key;
                    }
                }
                let result = crate::crash::catch_unwind_sync(move || work(progress));
                let _ = done_tx.send(result);
            });

        if spawn.is_err() {
            let mut guard = lock_or_recover(&self.state);
            guard.in_flight = guard.in_flight.saturating_sub(1);
            guard.active.remove(&token);
            return Err(UserPathError::Failed);
        }

        let mut waiter = WaiterGuard {
            state: Arc::clone(&self.state),
            token,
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
                    waiter.done = true;
                    return match phase {
                        Phase::Opening { .. } => {
                            let mut guard = lock_or_recover(&self.state);
                            if let Some(entry) = guard.active.get_mut(&token) {
                                entry.hung = true;
                            }
                            Err(UserPathError::TimedOut)
                        }
                        Phase::Reading { .. } | Phase::Decoding { .. } => {
                            // Mount answered open+metadata; do NOT mark the mount hung.
                            Err(UserPathError::SlowRead)
                        }
                    };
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

#[cfg(test)]
mod tests {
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
        let bounds = ReadBounds {
            open_timeout: Duration::from_millis(40),
            idle_timeout: Duration::from_millis(60),
            min_progress_bytes: 4096,
            max_total: Duration::from_secs(5),
            decode_timeout: Duration::from_millis(120),
        };

        // 1. Slow-but-moving read that exceeds BOTH open_timeout (40 ms) AND a single
        //    idle_timeout (60 ms) by advancing >= 4 KiB per chunk succeeds cleanly!
        let ok = runner
            .run_with_progress(
                PathBuf::from("/mnt/slow-share/video.mp4"),
                bounds,
                |progress| {
                    progress.opened();
                    for _ in 0..4 {
                        std::thread::sleep(Duration::from_millis(30));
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
                bounds,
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
        assert_eq!(stall_err.user_message(), "Reading that file is too slow.");

        // Another file on `/mnt/slow-share` STILL runs because SlowRead did NOT poison it!
        let sibling_ok = runner
            .run_with_progress(
                PathBuf::from("/mnt/slow-share/other.jpg"),
                bounds,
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
        for _ in 0..50 {
            if lock_or_recover(&runner.state).in_flight == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(lock_or_recover(&runner.state).in_flight, 0);
    }

    #[tokio::test]
    async fn worker_user_path_runner_bounds_hung_mount_and_aborted_waiter_caps_slots() {
        let runner = Arc::new(WorkerFsRunner::new(MAX_WORKER_USER_FS));
        let bounds = ReadBounds {
            open_timeout: Duration::from_millis(30),
            idle_timeout: Duration::from_millis(80),
            min_progress_bytes: 4096,
            max_total: Duration::from_secs(5),
            decode_timeout: Duration::from_millis(80),
        };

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
                bounds,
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
