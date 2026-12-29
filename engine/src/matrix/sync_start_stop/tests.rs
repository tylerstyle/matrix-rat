use std::time::Duration;

use tokio::sync::mpsc::unbounded_channel;

use super::{
    STOP_WAITS_AFTER_START, SYNC_FOCUS_STALE, SYNC_NUDGE_STALE, SYNC_START_TIMEOUT,
    SYNC_STOP_AGAIN, SYNC_STOP_TIMEOUT, SyncOpRunner, restarts_stalled, run_nudge_restart,
    should_restart_running_sync, stop_wait,
};
use crate::matrix::{MatrixCmd, sync_retry};
use crate::rt;

/// The watchdog starts again only a sync that runs, and never one of a session that is
/// paused (a frozen tab) or fenced: nothing may start the sync then.
#[test]
fn the_watchdog_starts_only_a_running_sync_of_a_session_that_may_write() {
    assert!(restarts_stalled(true, false, false));
    assert!(!restarts_stalled(false, false, false), "not running");
    assert!(!restarts_stalled(true, true, false), "paused");
    assert!(!restarts_stalled(true, false, true), "fenced");
    assert!(!restarts_stalled(true, true, true), "paused and fenced");
}

/// Back at the terminal's window, a sync that answered within a long poll (a quiet
/// account answers every 30 s) is left as it is: switching windows used to stop and
/// start a sync that was fine, two times in three. One quiet for longer is started
/// again.
#[test]
fn a_sync_that_answered_within_a_long_poll_is_left_alone_when_the_window_is_back() {
    assert!(!should_restart_running_sync(
        Duration::from_secs(15),
        SYNC_FOCUS_STALE
    ));
    assert!(!should_restart_running_sync(
        Duration::from_secs(35),
        SYNC_FOCUS_STALE
    ));
    assert!(should_restart_running_sync(
        Duration::from_secs(40),
        SYNC_FOCUS_STALE
    ));
    // Woken or back online, sooner.
    assert!(should_restart_running_sync(
        Duration::from_secs(15),
        SYNC_NUDGE_STALE
    ));
}

#[test]
fn should_restart_running_sync_requires_stale_interval() {
    assert!(!should_restart_running_sync(
        Duration::from_secs(0),
        SYNC_NUDGE_STALE
    ));
    assert!(!should_restart_running_sync(
        Duration::from_secs(9),
        SYNC_NUDGE_STALE
    ));
    assert!(should_restart_running_sync(
        Duration::from_secs(10),
        SYNC_NUDGE_STALE
    ));
    assert!(should_restart_running_sync(
        Duration::from_secs(30),
        SYNC_NUDGE_STALE
    ));
}

/// A4-8: A stalled `sync.stop()` triggered by `MatrixCmd::NudgeSync` runs in a
/// cancellable single-slot task so `MatrixCmd::Shutdown` finishes promptly and aborts
/// the stalled stop; without `Shutdown`, `run_nudge_restart` times out `stop` and still
/// runs `start`.
#[tokio::test]
async fn nudge_sync_stalled_stop_does_not_block_shutdown() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let (cmd_tx, mut cmd_rx) = unbounded_channel::<MatrixCmd>();
    let stop_entered = Arc::new(tokio::sync::Notify::new());
    let stop_dropped = Arc::new(AtomicBool::new(false));

    let entered_c = Arc::clone(&stop_entered);
    let dropped_c = Arc::clone(&stop_dropped);
    let worker_loop = tokio::spawn(async move {
        let mut sync_ops = SyncOpRunner::default();
        while let Some(cmd) = cmd_rx.recv().await {
            match cmd {
                MatrixCmd::NudgeSync => {
                    let entered = Arc::clone(&entered_c);
                    let dropped = Arc::clone(&dropped_c);
                    sync_ops.enqueue(async move {
                        let stalled_stop = async move {
                            let _guard = crate::reply_guard::ReplyOnDrop::new(move || {
                                dropped.store(true, Ordering::SeqCst);
                            });
                            entered.notify_one();
                            std::future::pending::<()>().await;
                        };
                        run_nudge_restart(
                            stalled_stop,
                            async {},
                            async {},
                            SYNC_STOP_TIMEOUT,
                            SYNC_START_TIMEOUT,
                        )
                        .await;
                    });
                }
                MatrixCmd::Shutdown => {
                    // As the worker at a session's end.
                    sync_ops.end().await;
                    break;
                }
                _ => {}
            }
        }
    });

    cmd_tx.send(MatrixCmd::NudgeSync).unwrap();
    tokio::time::timeout(Duration::from_secs(1), stop_entered.notified())
        .await
        .expect("stalled sync.stop should have started");

    // Shutdown must complete immediately even though sync.stop() is hung forever.
    let started = crate::time::Instant::now();
    cmd_tx.send(MatrixCmd::Shutdown).unwrap();
    tokio::time::timeout(Duration::from_secs(2), worker_loop)
        .await
        .expect("Shutdown must not block on stalled NudgeSync / sync.stop()")
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "Shutdown took too long: {:?}",
        started.elapsed()
    );
    // Yield briefly for the aborted task to run its drop guard.
    tokio::time::timeout(Duration::from_secs(1), async {
        while !stop_dropped.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cancelling SyncOpRunner must abort the stalled sync.stop task");

    // Without Shutdown, run_nudge_restart bounds the stalled stop, waits for idle,
    // and proceeds to start.
    let waited_idle = Arc::new(AtomicBool::new(false));
    let started_sync = Arc::new(AtomicBool::new(false));
    let w = Arc::clone(&waited_idle);
    let s = Arc::clone(&started_sync);
    tokio::time::timeout(
        Duration::from_secs(1),
        run_nudge_restart(
            std::future::pending::<()>(),
            async move { w.store(true, Ordering::SeqCst) },
            async move { s.store(true, Ordering::SeqCst) },
            Duration::from_millis(20),
            Duration::from_millis(50),
        ),
    )
    .await
    .expect("run_nudge_restart must time out stalled stop");
    assert!(waited_idle.load(Ordering::SeqCst));
    assert!(started_sync.load(Ordering::SeqCst));

    // SyncOpRunner chains operations in FIFO order rather than aborting
    // an in-flight stop -> start when a second nudge arrives.
    let order = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let mut runner = SyncOpRunner::default();
    let o1 = Arc::clone(&order);
    let o2 = Arc::clone(&order);
    let done = Arc::new(tokio::sync::Notify::new());
    let done_c = Arc::clone(&done);
    runner.enqueue(async move {
        rt::sleep(Duration::from_millis(20)).await;
        o1.lock().unwrap().push(1);
    });
    runner.enqueue(async move {
        o2.lock().unwrap().push(2);
        done_c.notify_one();
    });
    tokio::time::timeout(Duration::from_secs(1), done.notified())
        .await
        .expect("second queued sync op must run after first completes");
    assert_eq!(*order.lock().unwrap(), vec![1, 2]);

    // unexpected Idle / Terminated schedules a start via Retry, and
    // observing Running clears it when not in an error streak.
    let mut retry = sync_retry::Retry::default();
    let t0 = crate::time::Instant::now();
    retry.schedule_start(t0, Duration::from_secs(1));
    assert_eq!(retry.next_due(), Some(t0 + Duration::from_secs(1)));
    assert!(retry.due(t0 + Duration::from_secs(1)).start);
    retry.schedule_start(t0, Duration::from_secs(1));
    retry.observed_running();
    assert_eq!(retry.next_due(), None);
}

/// `SyncOpRunner::end` returns once its task has ended. A task at work on another
/// thread finishes that turn first (an abort stops it only where it next waits), and a
/// start it makes in it must come before a stop reads when the sync last started.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ended_sync_op_runner_returns_once_its_task_has_ended() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let at_work = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let mut runner = SyncOpRunner::default();
    let (task_at_work, task_done) = (at_work.clone(), done.clone());
    runner.enqueue(async move {
        task_at_work.store(true, Ordering::SeqCst);
        // A turn that takes a while, with no wait in it that an abort could stop at.
        std::thread::sleep(Duration::from_millis(300));
        task_done.store(true, Ordering::SeqCst);
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        while !at_work.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the task must run");
    runner.end().await;
    assert!(
        done.load(Ordering::SeqCst),
        "the runner ended while its task was still at work"
    );
}

/// The stop waits what is left of a moment after the start, for a sync that runs, and
/// on the terminal only: in the browser (`waits` off, as `STOP_WAITS_AFTER_START` is
/// there) it stops at once, with no timer a page about to freeze would hold up. The
/// browser's build itself is not run by the tests; this is its rule, with its switch.
#[test]
fn a_stop_waits_a_moment_after_the_start_on_the_terminal_only() {
    let ms = Duration::from_millis;
    assert_eq!(stop_wait(true, true, ms(0)), Some(SYNC_STOP_AGAIN));
    assert_eq!(
        stop_wait(true, true, ms(20)),
        Some(SYNC_STOP_AGAIN - ms(20))
    );
    assert_eq!(stop_wait(true, true, SYNC_STOP_AGAIN), None);
    assert_eq!(stop_wait(true, true, ms(60_000)), None);
    assert_eq!(
        stop_wait(true, false, ms(0)),
        None,
        "a sync that does not run"
    );
    assert_eq!(stop_wait(false, true, ms(0)), None, "the browser");
    assert_eq!(stop_wait(false, true, ms(20)), None, "the browser");
    // The tests run on the terminal's build, where the stop waits.
    const { assert!(STOP_WAITS_AFTER_START) };
}
