//! Stopping the sync against a server that holds its requests: right after its start, cut short, or
//! with its word lost, it has stopped in the end (`sync_start_stop.rs`).

use std::time::Duration;

use matrix_sdk_ui::sync_service::{State, SyncService};

use super::mock_server::MockMatrixServer;
use super::thread_log;
use crate::matrix::sync_start_stop::{
    SYNC_STOP_AGAIN, SyncOpRunner, SyncStarted, restart_stalled, start_sync, stop_sync,
};

/// The line `stop_sync` logs when it told the room list's loop again.
const TOLD_AGAIN: &str = "the sync's stop had not ended the room list's loop; told it again";

/// A sync service, logged in at the mock server, which holds its sync requests: a
/// request stays open until its loop ends, and a loop that runs on waits there (it
/// neither fails nor spins).
async fn held_sync_service() -> (MockMatrixServer, SyncService) {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let client = matrix_sdk::Client::builder()
        .homeserver_url(&server.base_url)
        .build()
        .await
        .unwrap();
    client
        .matrix_auth()
        .login_username("alice", "pw")
        .send()
        .await
        .unwrap();
    let sync = SyncService::builder(client).build().await.unwrap();
    server.hold_sync.store(true, Ordering::SeqCst);
    (server, sync)
}

/// Starts the sync and has `stop_sync` stop it at once, `rounds` times: each stop ends
/// both loops, and the server sees their requests closed. `as_if_long_started` tells
/// `stop_sync` the start was a while ago, so that it does not wait.
async fn stop_right_after_start(
    server: &MockMatrixServer,
    sync: &SyncService,
    rounds: usize,
    as_if_long_started: bool,
) {
    use std::sync::atomic::Ordering;

    let started = SyncStarted::now();
    for round in 0..rounds {
        start_sync(sync, &started).await;
        if as_if_long_started {
            let now = crate::time::Instant::now();
            started.set(now.checked_sub(SYNC_STOP_AGAIN).unwrap());
        }
        tokio::time::timeout(Duration::from_secs(10), stop_sync(sync, &started))
            .await
            .unwrap_or_else(|_| panic!("round {round}: the sync must stop"));
        assert!(matches!(sync.state().get(), State::Idle), "round {round}");
        tokio::time::timeout(Duration::from_secs(10), async {
            while server.held_syncs.load(Ordering::SeqCst) > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: its sync requests must be closed"));
    }
}

/// A stop right after a start waits a moment (see `stop_sync`), in which both loops have
/// their first turn, and ends both.
#[tokio::test]
async fn a_sync_stopped_right_after_its_start_stops_on_one_thread() {
    let (server, sync) = held_sync_service().await;
    stop_right_after_start(&server, &sync, 3, false).await;
}

/// The same on many threads, where a task can wait for its first turn in a slot that
/// only its own thread takes from: the moment's wait gives the encryption loop its turn
/// before the SDK stops it (no one can tell it again).
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_stopped_right_after_its_start_stops_on_many_threads() {
    let (server, sync) = held_sync_service().await;
    stop_right_after_start(&server, &sync, 3, false).await;
}

/// Stopped at once after a start, the SDK's own stop is lost on the room list's loop,
/// which syncs on while the stop waits for it: told again, it ends, and the log says so
/// once per stop. One thread runs the SDK's tasks in turn, so the stop is lost each time.
#[tokio::test]
async fn a_stop_lost_on_the_room_lists_loop_is_told_again() {
    let log = thread_log();
    let (server, sync) = held_sync_service().await;
    stop_right_after_start(&server, &sync, 3, true).await;
    assert_eq!(log.text().matches(TOLD_AGAIN).count(), 3, "{}", log.text());
}

/// The watchdog's restart of a stalled sync stops it as every stop of the sync does
/// (`stop_sync`), and notes its start where the next stop reads it (`start_sync`). With
/// the SDK's plain stop, a restart right after a start lost the word on the room list's
/// loop and waited out its bound while that loop synced on; and a pause right after
/// the restart's start took that start for long ago and did not wait for its loops.
#[tokio::test]
async fn the_watchdog_s_restart_stops_the_sync_as_every_stop_does_and_notes_its_start() {
    use std::sync::atomic::Ordering;

    let log = thread_log();
    let (server, sync) = held_sync_service().await;
    let sync = std::sync::Arc::new(sync);
    let started = SyncStarted::now();
    // Right after a start: the room list's loop has had no turn yet.
    start_sync(&sync, &started).await;
    tokio::time::timeout(
        Duration::from_secs(10),
        restart_stalled(sync.clone(), started.clone()),
    )
    .await
    .expect("the restart ends");
    assert!(
        !log.text().contains("timed out after a stall"),
        "{}",
        log.text()
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        while server.held_syncs.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the restarted sync syncs");

    // As if the last start were a while ago: the restart's own start is noted.
    let a_while_ago = crate::time::Instant::now()
        .checked_sub(Duration::from_secs(10))
        .unwrap();
    started.set(a_while_ago);
    tokio::time::timeout(
        Duration::from_secs(10),
        restart_stalled(sync.clone(), started.clone()),
    )
    .await
    .expect("the second restart ends");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the restart's start was not noted"
    );
    tokio::time::timeout(Duration::from_secs(10), stop_sync(&sync, &started))
        .await
        .expect("the sync stops");
}

/// A start made by a task of `SyncOpRunner` (a retry's, a resume's, a nudge's) is noted
/// where the stop reads it, once the runner has ended: the stop right after it waits its
/// moment and ends both loops.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_off_the_loop_is_noted_for_the_stop_right_after_it() {
    use std::sync::atomic::Ordering;

    let (server, sync) = held_sync_service().await;
    let sync = std::sync::Arc::new(sync);
    let started = SyncStarted::now();
    let long_ago = Duration::from_secs(60);
    for round in 0..3 {
        started.set(crate::time::Instant::now().checked_sub(long_ago).unwrap());
        let mut ops = SyncOpRunner::default();
        let (task_sync, task_started) = (sync.clone(), started.clone());
        ops.enqueue(async move { start_sync(&task_sync, &task_started).await });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !matches!(sync.state().get(), State::Running) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: the sync must start"));
        ops.end().await;
        assert!(
            started.elapsed() < long_ago / 2,
            "round {round}: the start must be noted"
        );
        tokio::time::timeout(Duration::from_secs(10), stop_sync(&sync, &started))
            .await
            .unwrap_or_else(|_| panic!("round {round}: the sync must stop"));
        assert!(matches!(sync.state().get(), State::Idle), "round {round}");
        tokio::time::timeout(Duration::from_secs(10), async {
            while server.held_syncs.load(Ordering::SeqCst) > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: its sync requests must be closed"));
    }
}

/// A stop cut short (by a timeout, or with the task it ran in) leaves the SDK's
/// supervisor ending the loops on its own, while the state still says running; the
/// next stop finds nothing to stop in the SDK and returns at once. `stop_sync` waits
/// for the state, and tells the room list's loop again meanwhile: here that loop missed
/// the first word, stopped at once after the start, and syncs on until told again.
#[tokio::test]
async fn a_stop_cut_short_is_finished_by_the_next_one() {
    use std::sync::atomic::Ordering;

    let (server, sync) = held_sync_service().await;
    let started = SyncStarted::now();
    for round in 0..3 {
        start_sync(&sync, &started).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(200), sync.stop())
                .await
                .is_err(),
            "round {round}: the SDK's stop at once after the start must hang"
        );
        assert!(
            matches!(sync.state().get(), State::Running),
            "round {round}"
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            while server.held_syncs.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: its loops must sync on"));
        tokio::time::timeout(Duration::from_secs(10), stop_sync(&sync, &started))
            .await
            .unwrap_or_else(|_| panic!("round {round}: the sync must stop"));
        assert!(matches!(sync.state().get(), State::Idle), "round {round}");
        tokio::time::timeout(Duration::from_secs(10), async {
            while server.held_syncs.load(Ordering::SeqCst) > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: its sync requests must be closed"));
    }
}
