//! One read: each of its bounds, what it hears once it is given up on, and what is marked as
//! hanging.

use std::sync::Barrier;

use super::*;
use crate::user_fs::MAX_WORKER_USER_FS;
#[cfg(unix)]
use crate::user_fs::tests::LinkedShare;
use crate::user_fs::tests::{
    WAITED_OUT, quick_bounds, quick_once_open, roomy_bounds, wait_until_idle,
};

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
