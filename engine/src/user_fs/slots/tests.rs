//! Who gets a slot and when: in turn, at once, or not at all, and what a read that was given up on
//! holds up.

use std::sync::Barrier;

use super::*;
use crate::user_fs::tests::{
    WAITED_OUT, quick_bounds, quick_once_open, roomy_bounds, wait_until_idle,
};
use crate::user_fs::{ReadBounds, ReadProgress};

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
