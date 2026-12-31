//! What the tests of this folder share, and what tests elsewhere take from it: slots of their own
//! for the reads of one folder ([`OwnSlots`]), and a home folder with a link to a share
//! ([`LinkedShare`]).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use super::runner::{ReadProgress, WorkerFsRunner};
use super::slots::WhenFull;
use super::{MountEntry, ReadBounds};
use crate::locks::lock_or_recover;

pub(super) async fn wait_until_idle(runner: &WorkerFsRunner) {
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
pub(super) fn quick_bounds() -> ReadBounds {
    ReadBounds {
        open_timeout: Duration::from_millis(30),
        idle_timeout: Duration::from_millis(80),
        min_progress_bytes: 4096,
        max_total: Duration::from_secs(5),
        decode_timeout: Duration::from_millis(80),
    }
}

/// For a read that is to succeed: none of these runs out.
pub(super) fn roomy_bounds() -> ReadBounds {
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
pub(super) fn quick_once_open() -> ReadBounds {
    ReadBounds {
        idle_timeout: quick_bounds().idle_timeout,
        ..roomy_bounds()
    }
}

/// A bound that a test waits out, and that a read on a busy machine keeps all the same.
pub(super) const WAITED_OUT: Duration = Duration::from_secs(1);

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
