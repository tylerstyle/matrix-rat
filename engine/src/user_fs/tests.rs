//! The tests of `user_fs.rs`, and what tests elsewhere take from here for their own reads.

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
    let told = tokio::task::spawn_blocking(move || told_rx.recv_timeout(Duration::from_secs(3)))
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
