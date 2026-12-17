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
//!    paths), falling back to the first two path components when only `/` matches or on
//!    non-Linux systems.
//! 2. [`run_user_path_read`]: bounded detached-thread execution for the Matrix worker's
//!    user-path reads (`matrix/upload.rs` and `matrix/people.rs`), with per-mount hung
//!    tracking and timeout bounds so a dead share holds at most one thread and never
//!    touches Tokio's `spawn_blocking` pool.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::locks::lock_or_recover;

/// Maximum concurrent detached OS threads reserved for worker user-path reads.
pub(crate) const MAX_WORKER_USER_FS: usize = 4;

/// Failure returned when a worker user-path read cannot complete on its detached runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UserPathError {
    /// Another read targeting the same mount/folder is already hung past its timeout.
    Hung,
    /// This read timed out (its mount/folder is now marked hung until the thread exits).
    TimedOut,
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
            Self::Busy => "Too many slow file reads are waiting; try again shortly.",
            Self::Failed => "Could not read that file.",
        }
    }
}

/// Decodes Linux `/proc/self/mountinfo` octal escapes (`\040`, `\011`, `\012`, `\134`, etc.).
fn unescape_mountinfo(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes.get(i) == Some(&b'\\')
            && let (Some(&a), Some(&b), Some(&c)) =
                (bytes.get(i + 1), bytes.get(i + 2), bytes.get(i + 3))
            && (b'0'..=b'3').contains(&a)
            && (b'0'..=b'7').contains(&b)
            && (b'0'..=b'7').contains(&c)
        {
            let val = ((a - b'0') << 6) | ((b - b'0') << 3) | (c - b'0');
            out.push(val);
            i += 4;
            continue;
        }
        if let Some(&byte) = bytes.get(i) {
            out.push(byte);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses mount points from Linux `/proc/self/mountinfo` text without touching any mount.
pub(crate) fn parse_mountinfo(text: &str) -> Vec<PathBuf> {
    let mut mounts = Vec::new();
    for line in text.lines() {
        let Some(field) = line.split(' ').nth(4) else {
            continue;
        };
        if field.is_empty() {
            continue;
        }
        let path = PathBuf::from(unescape_mountinfo(field));
        if path.is_absolute() && !mounts.contains(&path) {
            mounts.push(path);
        }
    }
    mounts
}

/// Reads current mount points from `/proc/self/mountinfo` on Linux (empty elsewhere).
/// Call ONLY from a detached OS thread, never from an async UI or Tokio worker thread.
pub(crate) fn read_mount_points() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/self/mountinfo")
            .map(|text| parse_mountinfo(&text))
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

/// Maps `path` to its hung-tracking key: the longest non-root mount point prefix in
/// `mounts`, falling back to the first two path components when only `/` matches or no
/// mount table is available. Never touches `path` on disk.
pub(crate) fn resolve_mount_key(path: &Path, mounts: &[PathBuf]) -> PathBuf {
    let normalized = normalize_lexical(path);
    let root = Path::new("/");
    let best_mount = mounts
        .iter()
        .filter(|mount| mount.as_path() != root && normalized.starts_with(mount.as_path()))
        .max_by_key(|mount| (mount.components().count(), mount.as_os_str().len()));
    match best_mount {
        Some(mount) => mount.clone(),
        None => first_two_components(&normalized),
    }
}

/// Resolves deduplicated mount/folder keys for a query's target paths without touching disk.
pub(crate) fn resolve_mount_keys(paths: &[PathBuf], mounts: &[PathBuf]) -> Vec<PathBuf> {
    let mut keys = Vec::new();
    for path in paths {
        let key = resolve_mount_key(path, mounts);
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

#[derive(Default)]
struct WorkerFsState {
    in_flight: usize,
    next_token: u64,
    mounts: Vec<PathBuf>,
    /// Detached threads currently running: `token -> (key, hung)`.
    active: HashMap<u64, (PathBuf, bool)>,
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

    async fn run<T: Send + 'static>(
        &self,
        path: PathBuf,
        timeout: Duration,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, UserPathError> {
        let token = {
            let mut guard = lock_or_recover(&self.state);
            let key = resolve_mount_key(&path, &guard.mounts);
            if guard
                .active
                .values()
                .any(|(active_key, hung)| *hung && *active_key == key)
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
            guard.active.insert(token, (key, false));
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

        let (tx, rx) = tokio::sync::oneshot::channel();
        let state = Arc::clone(&self.state);
        let thread_path = path.clone();
        let spawn = std::thread::Builder::new()
            .name("matrix-rat-user-fs".to_owned())
            .spawn(move || {
                let _slot = WorkerSlot {
                    state: Arc::clone(&state),
                    token,
                };
                // Refresh Linux mountinfo on this detached thread (never on async threads)
                // right before touching the user path so a hang records the real mount.
                let mounts = read_mount_points();
                if !mounts.is_empty() {
                    let key = resolve_mount_key(&thread_path, &mounts);
                    let mut guard = lock_or_recover(&state);
                    guard.mounts = mounts;
                    if let Some((slot_key, _)) = guard.active.get_mut(&token) {
                        *slot_key = key;
                    }
                }
                let result = crate::crash::catch_unwind_sync(work);
                let _ = tx.send(result);
            });

        if spawn.is_err() {
            let mut guard = lock_or_recover(&self.state);
            guard.in_flight = guard.in_flight.saturating_sub(1);
            guard.active.remove(&token);
            return Err(UserPathError::Failed);
        }

        match crate::rt::timeout(timeout, rx).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(_panic))) => {
                tracing::warn!("worker user-path filesystem thread panicked");
                Err(UserPathError::Failed)
            }
            Ok(Err(_closed)) => Err(UserPathError::Failed),
            Err(_elapsed) => {
                let mut guard = lock_or_recover(&self.state);
                if let Some((_, hung)) = guard.active.get_mut(&token) {
                    *hung = true;
                }
                Err(UserPathError::TimedOut)
            }
        }
    }
}

fn shared_worker_runner() -> &'static WorkerFsRunner {
    static RUNNER: OnceLock<WorkerFsRunner> = OnceLock::new();
    RUNNER.get_or_init(|| WorkerFsRunner::new(MAX_WORKER_USER_FS))
}

/// Runs a blocking worker read of a user-supplied disk path on a bounded detached thread
/// (off Tokio's blocking pool) with mount-keyed hung tracking and a timeout bound.
pub(crate) async fn run_user_path_read<T: Send + 'static>(
    path: PathBuf,
    timeout: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, UserPathError> {
    shared_worker_runner().run(path, timeout, work).await
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};

    use super::*;

    #[test]
    fn parse_mountinfo_decodes_octal_escapes_and_resolves_longest_non_root_mount() {
        let sample = "\
22 1 8:1 / / rw,relatime - ext4 /dev/sda1 rw
45 22 0:42 / /mnt/nas rw,relatime - nfs4 server:/export rw
46 45 0:43 / /mnt/nas/my\\040share rw,relatime - fuse.sshfs host:/dir rw
47 22 0:44 / /tmp rw,nosuid - tmpfs tmpfs rw
";
        let mounts = parse_mountinfo(sample);
        assert!(mounts.contains(&PathBuf::from("/")));
        assert!(mounts.contains(&PathBuf::from("/mnt/nas")));
        assert!(mounts.contains(&PathBuf::from("/mnt/nas/my share")));
        assert!(mounts.contains(&PathBuf::from("/tmp")));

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
    }

    #[tokio::test]
    async fn worker_user_path_runner_bounds_hung_mount_off_tokio_pool() {
        let runner = Arc::new(WorkerFsRunner::new(MAX_WORKER_USER_FS));
        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let s = Arc::clone(&started);
        let r = Arc::clone(&release);

        // Hang one read on `/mnt/dead-worker/a.bin`.
        let err = runner
            .run(
                PathBuf::from("/mnt/dead-worker/a.bin"),
                Duration::from_millis(30),
                move || {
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

        // Retries on the same dead folder immediately return `Hung` with NO extra threads.
        for n in 0..4 {
            let retry_err = runner
                .run(
                    PathBuf::from(format!("/mnt/dead-worker/file-{n}.bin")),
                    Duration::from_millis(50),
                    || 2usize,
                )
                .await
                .unwrap_err();
            assert_eq!(retry_err, UserPathError::Hung);
        }
        assert_eq!(lock_or_recover(&runner.state).spawned_threads, 1);
        assert_eq!(lock_or_recover(&runner.state).in_flight, 1);

        // A healthy path on a different folder still runs and succeeds cleanly.
        let ok = runner
            .run(
                std::env::temp_dir().join("healthy-worker-read.bin"),
                Duration::from_secs(1),
                || 99usize,
            )
            .await
            .expect("healthy path must still succeed while another mount is hung");
        assert_eq!(ok, 99);

        // Tokio's blocking pool stays completely unblocked.
        let canary = tokio::time::timeout(
            Duration::from_secs(1),
            tokio::task::spawn_blocking(|| 7usize),
        )
        .await
        .expect("Tokio spawn_blocking must stay unblocked")
        .unwrap();
        assert_eq!(canary, 7);

        let release_wait = Arc::clone(&release);
        tokio::task::spawn_blocking(move || release_wait.wait())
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
