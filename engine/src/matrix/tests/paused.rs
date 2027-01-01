//! A page that the browser freezes, or whose session another tab takes: the worker stops the sync,
//! writes nothing, keeps what the app asks for until the page is back, and gives up when it is told to.

use std::time::Duration;

use tokio::sync::mpsc::unbounded_channel;

use super::mock_server::MockMatrixServer;
use super::thread_log;
use crate::format::Outgoing;
use crate::matrix::keep_tokens::TOKENS_RETRY;
use crate::matrix::sync_start_stop::{SYNC_PAUSE_STOP_TIMEOUT, stop_for_pause};
use crate::matrix::{
    BigUploadCmd, MatrixCmd, MatrixEvent, SecretStoreMode, SyncStatus, WorkerOptions, drafts,
    session, spawn_with,
};
use crate::paths::Paths;
use crate::picture_metadata::Metadata;

/// A room's send queue that a passing failure stopped is started again by the retry
/// only while the session may write: while the tab is frozen (the sync paused) the
/// restart waits, and the message goes out once the tab is back. Started at once, it
/// sent while the page was frozen (a room's queue runs on its own flag).
#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_send_queue_is_not_started_again_while_the_sync_is_paused() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start_with_room(false).await;
    server.fail_sends.store(true, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("matrix-rat-send-paused-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "sendpaused".into(),
    };
    paths.create_dirs().unwrap();
    // Long enough that the sync is paused well before it is over.
    const PAUSES: [Duration; 1] = [Duration::from_secs(1)];
    let options = WorkerOptions {
        send_retry_pauses: &PAUSES,
        // A paused sync brings no room list: a restart would wait that long for it.
        list_patience: Duration::ZERO,
        ..WorkerOptions::agent(SecretStoreMode::File)
    };
    let (handle, mut events) = spawn_with(paths.clone(), options);
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut synced = false;
        let mut saw_room = false;
        while !(synced && saw_room) {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => synced = true,
                MatrixEvent::Rooms(rooms) if rooms.iter().any(|r| r.id == "!room:localhost") => {
                    saw_room = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("initial sync with room");
    // A message is sent from an open room, as in the app.
    handle.send(MatrixCmd::OpenRoom {
        room_id: "!room:localhost".to_owned(),
        generation: 1,
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let MatrixEvent::Timeline { generation: 1, .. } =
                events.recv().await.expect("worker stopped")
            {
                return;
            }
        }
    })
    .await
    .expect("the room's timeline");
    // The worker's events are not looked at from here on; they must not fill up.
    let drain = tokio::spawn(async move { while events.recv().await.is_some() {} });

    handle.send(MatrixCmd::Send {
        room_id: "!room:localhost".to_owned(),
        message: Outgoing::Text {
            plain: "through the trouble".to_owned(),
            html: None,
            mentions: None,
        },
        reply_to: None,
        send: 1,
    });
    // The send queue's own tries fail, and it stops the room's queue; the syncs go on
    // answering, so the retry's first pause starts.
    tokio::time::timeout(Duration::from_secs(30), async {
        while server.messages.load(Ordering::SeqCst) < 3 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the send queue's own tries");
    tokio::time::sleep(Duration::from_millis(100)).await;
    handle.send(MatrixCmd::PauseSync);
    server.fail_sends.store(false, Ordering::SeqCst);
    let tried = server.messages.load(Ordering::SeqCst);
    // Past the retry's first pause (1 s), by as much again.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        server.messages.load(Ordering::SeqCst),
        tried,
        "a paused session sends nothing"
    );

    handle.send(MatrixCmd::ResumeSync);
    tokio::time::timeout(Duration::from_secs(15), async {
        while server.messages.load(Ordering::SeqCst) == tried {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the message goes out once the tab is back");

    handle.send(MatrixCmd::Shutdown);
    let _ = tokio::time::timeout(Duration::from_secs(10), drain).await;
    let _ = std::fs::remove_dir_all(&root);
}

/// A pause's or a fence's stop that never ends (a loop that missed its word) is
/// waited for `SYNC_PAUSE_STOP_TIMEOUT` at most, with one warning that names only its
/// kind; then the worker handles the next command, `Shutdown` too. The loop below is the
/// worker's, cut down to the two commands; on paused time, so the bound passes at once.
#[tokio::test(start_paused = true)]
async fn a_pause_whose_stop_never_ends_still_lets_the_worker_shut_down() {
    let log = thread_log();
    let (cmd_tx, mut cmd_rx) = unbounded_channel::<MatrixCmd>();
    let begun = tokio::time::Instant::now();
    let worker_loop = tokio::spawn(async move {
        let mut handled = Vec::new();
        while let Some(cmd) = cmd_rx.recv().await {
            match cmd {
                MatrixCmd::PauseSync => {
                    stop_for_pause(std::future::pending(), "pause").await;
                    handled.push("pause");
                }
                MatrixCmd::Shutdown => {
                    handled.push("shutdown");
                    break;
                }
                _ => {}
            }
        }
        handled
    });
    cmd_tx.send(MatrixCmd::PauseSync).unwrap();
    cmd_tx.send(MatrixCmd::Shutdown).unwrap();
    let handled = tokio::time::timeout(SYNC_PAUSE_STOP_TIMEOUT * 4, worker_loop)
        .await
        .expect("the worker must handle Shutdown after a stop that never ends")
        .unwrap();
    assert_eq!(handled, ["pause", "shutdown"]);
    let waited = begun.elapsed();
    assert!(
        waited >= SYNC_PAUSE_STOP_TIMEOUT && waited < SYNC_PAUSE_STOP_TIMEOUT * 2,
        "{waited:?}"
    );
    let text = log.text();
    let warned: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("the sync did not stop in time"))
        .collect();
    assert_eq!(warned.len(), 1, "{text}");
    assert!(
        warned[0].contains("WARN") && warned[0].contains("kind=\"pause\""),
        "{text}"
    );
}

/// `PauseSync` stops sync requests (the server sees the ones waiting there
/// closed, and no new one), gates retry timers, and suppresses sync errors until
/// `ResumeSync` restarts sync cleanly.
#[tokio::test(flavor = "multi_thread")]
async fn worker_pause_sync_stops_sync_and_suppresses_errors_until_resume() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-pause-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "pausetest".into(),
    };
    paths.create_dirs().unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("initial sync");

    // The worker says nothing once it has paused, and a fixed wait cannot tell a pause
    // still to come from one that did not stop the sync (as when it came right after
    // the start, see `stop_sync`). So the server tells: its sync requests are held
    // open until both of the client's (the room list's and the encryption's) wait
    // there, and only a sync that has stopped closes them.
    let held = || server.held_syncs.load(Ordering::SeqCst);
    server.hold_sync.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(15), async {
        while held() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both syncs wait at the server");
    handle.send(MatrixCmd::PauseSync);
    tokio::time::timeout(Duration::from_secs(15), async {
        while held() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("PauseSync must end both sync requests");

    // Paused: from here every sync request is answered at once, with what the client
    // cannot read. None may come, nor any error or offline churn.
    while events.try_recv().is_ok() {}
    server.bad_sync.store(true, Ordering::SeqCst);
    server.hold_sync.store(false, Ordering::SeqCst);
    let syncs_while_paused_start = server.syncs.load(Ordering::SeqCst);
    let mut paused_events = Vec::new();
    let _ = tokio::time::timeout(Duration::from_millis(1200), async {
        loop {
            let ev = events.recv().await.expect("worker stopped");
            if matches!(
                ev,
                MatrixEvent::Sync(SyncStatus::Offline) | MatrixEvent::SyncTrouble(_)
            ) {
                paused_events.push(ev);
            }
        }
    })
    .await;
    let syncs_during_pause = server.syncs.load(Ordering::SeqCst) - syncs_while_paused_start;
    assert_eq!(syncs_during_pause, 0, "no /sync may run while paused");
    assert!(
        paused_events.is_empty(),
        "no error or offline churn while paused: {paused_events:?}"
    );

    // Server recovers; ResumeSync restarts sync and receives new /sync responses.
    server.bad_sync.store(false, Ordering::SeqCst);
    let syncs_before_resume = server.syncs.load(Ordering::SeqCst);
    handle.send(MatrixCmd::ResumeSync);
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if server.syncs.load(Ordering::SeqCst) > syncs_before_resume {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("ResumeSync must restart /sync");

    handle.send(MatrixCmd::Shutdown);
    handle.stopped().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// Once write-fenced and paused, neither `expire_hard`, `expire_soft`, queued
/// `SaveDraft`, nor `Abandon` may overwrite or delete the shared session file.
#[tokio::test(flavor = "multi_thread")]
async fn worker_pause_and_abandon_never_writes_session_or_marks_logout() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start_with_room(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-abandon-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "abandontest".into(),
    };
    paths.create_dirs().unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut synced = false;
        let mut saw_room = false;
        while !(synced && saw_room) {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => synced = true,
                MatrixEvent::Rooms(rooms) if rooms.iter().any(|r| r.id == "!room:localhost") => {
                    saw_room = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("initial sync with room");

    // Save a baseline draft before freezing and fence behind a synchronous command reply
    // so we know the baseline draft is persisted in the encrypted state store.
    handle.send(MatrixCmd::SaveDraft {
        room_id: "!room:localhost".to_owned(),
        text: "kept before freeze".to_owned(),
        below_stored: false,
        save: 1,
    });
    handle.send(MatrixCmd::Paginate {
        room_id: "!none:localhost".to_owned(),
        generation: 1,
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if matches!(
                events.recv().await.expect("worker stopped"),
                MatrixEvent::Paginated { generation: 1, .. }
            ) {
                return;
            }
        }
    })
    .await
    .expect("baseline SaveDraft flushed");

    // Arm write fence synchronously and pause sync (simulating `freeze`).
    handle.arm_write_fence();
    handle.send(MatrixCmd::PauseSync);
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Simulate Tab B taking over and writing fresh rotated tokens to the session file.
    let mut tab_b_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
    tab_b_json["access_token"] = serde_json::Value::String("tok_tab_b_fresh".to_owned());
    tab_b_json["refresh_token"] = serde_json::Value::String("ref_tab_b_fresh".to_owned());
    let expected_bytes = serde_json::to_vec_pretty(&tab_b_json).unwrap();
    std::fs::write(paths.session_file(), &expected_bytes).unwrap();

    // Simulate Tab A's old token expiring + a late SaveDraft + ResumeSync while still
    // fenced, then Abandon (taken over while frozen).
    server.expire_hard.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::SaveDraft {
        room_id: "!room:localhost".to_owned(),
        text: "late fenced draft".to_owned(),
        below_stored: false,
        save: 1,
    });
    handle.send(MatrixCmd::ResumeSync);
    tokio::time::sleep(Duration::from_millis(200)).await;
    handle.abandon();
    tokio::time::timeout(Duration::from_secs(10), handle.stopped())
        .await
        .expect("worker stops promptly on Abandon");

    // The session file written by Tab B must remain byte-identical (neither overwritten
    // by Tab A's old tokens nor deleted by expire_hard).
    let actual_bytes = std::fs::read(paths.session_file()).expect("session file must stay");
    assert_eq!(
        actual_bytes, expected_bytes,
        "fenced + abandoned worker must never touch session file"
    );

    // Reopen the store locally and verify the buffered SaveDraft never ran after Abandon
    // (the pre-freeze baseline draft is still intact).
    let restored = session::restore(&paths, &WorkerOptions::agent(SecretStoreMode::File)).await;
    let client = match restored {
        session::RestoreOutcome::Restored(active)
        | session::RestoreOutcome::Running {
            session: active, ..
        } => active.client,
        _ => panic!("expected restored session to inspect draft store"),
    };
    let room = client
        .get_room(matrix_sdk::ruma::room_id!("!room:localhost"))
        .expect("room present in state store");
    let stored_draft = drafts::load(&room, None).await.expect("load stored draft");
    assert_eq!(
        stored_draft, "kept before freeze",
        "buffered SaveDraft must never execute after Abandon"
    );
    drop(client);
    let _ = std::fs::remove_dir_all(&root);
}

/// Commands arriving while fenced/paused for a plain freeze without takeover are
/// deferred until `ResumeSync` instead of being silently dropped.
#[tokio::test(flavor = "multi_thread")]
async fn worker_buffers_commands_during_plain_freeze_and_delivers_on_resume() {
    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-bufcmd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "bufcmdtest".into(),
    };
    paths.create_dirs().unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("initial sync");

    // Drain any queued startup events.
    while events.try_recv().is_ok() {}

    // Freeze: arm write fence and pause sync.
    handle.arm_write_fence();
    handle.send(MatrixCmd::PauseSync);
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Send a command with an observable worker reply (`MeasureStores`) while frozen:
    // it must stay buffered (not run while fenced) and execute once resumed.
    handle.send(MatrixCmd::MeasureStores { generation: 42 });
    let ran_while_frozen = tokio::time::timeout(Duration::from_millis(300), async {
        loop {
            match events.recv().await {
                Some(MatrixEvent::DoctorStoreSizes { generation: 42, .. }) => return true,
                Some(_) => {}
                None => return false,
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        !ran_while_frozen,
        "command must not run while worker is fenced/paused"
    );

    // Plain resume without takeover: disarm fence and resume sync -> buffered command runs.
    handle.disarm_write_fence();
    handle.send(MatrixCmd::ResumeSync);
    let delivered = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if matches!(
                events.recv().await.expect("worker stopped"),
                MatrixEvent::DoctorStoreSizes { generation: 42, .. }
            ) {
                return true;
            }
        }
    })
    .await
    .expect("buffered command must be delivered after ResumeSync");
    assert!(delivered);

    handle.send(MatrixCmd::Shutdown);
    handle.stopped().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// A page is frozen while a message is on its way, whose answer says that the access
/// token ran out: the new tokens come while the fence is up, and nothing of them is
/// written. They are written as soon as the fence is down, not at a later try, and also
/// where the worker does not come to its next command (its stop of the sync hangs): the
/// page may load again before it does.
#[tokio::test(flavor = "multi_thread")]
async fn tokens_refreshed_while_the_page_is_frozen_are_saved_once_the_fence_is_down() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start_with_room(false).await;
    // Logins get a refresh token, and one refresh is answered with new tokens.
    server.refuse_refresh.store(true, Ordering::SeqCst);
    server.refresh_once.store(true, Ordering::SeqCst);
    let root =
        std::env::temp_dir().join(format!("matrix-rat-frozen-refresh-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "frozenrefresh".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        let (mut synced, mut saw_room) = (false, false);
        while !(synced && saw_room) {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => synced = true,
                MatrixEvent::Rooms(rooms) => {
                    saw_room |= rooms.iter().any(|room| room.id == "!room:localhost");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("initial sync with room");
    let saved = || std::fs::read_to_string(paths.session_file()).unwrap();
    assert!(saved().contains("\"ref_1\""), "the login's refresh token");

    // A message is on its way when the page is frozen.
    server.expire_send.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::Send {
        send: 1,
        room_id: "!room:localhost".to_owned(),
        message: crate::format::parse("hello"),
        reply_to: None,
    });
    let until = async |what: &str, most: Duration, done: &dyn Fn() -> bool| {
        tokio::time::timeout(most, async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{what}"));
    };
    let sent = || server.messages.load(Ordering::SeqCst);
    let while_waiting = Duration::from_secs(15);
    until("the message is on its way", while_waiting, &|| sent() == 1).await;
    handle.arm_write_fence();
    handle.send(MatrixCmd::PauseSync);
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Its answer brings new tokens, with which it goes again.
    server.let_send_go.notify_one();
    until("sent again, with new tokens", while_waiting, &|| {
        sent() == 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        saved().contains("\"ref_1\""),
        "nothing is written while the fence is up"
    );

    // Well before a failed save would be tried again (`TOKENS_RETRY`), and with no
    // command for the worker, which is how it looks to one that is held up.
    handle.disarm_write_fence();
    until("the new tokens are saved", TOKENS_RETRY / 3, &|| {
        saved().contains("\"ref_1_again\"")
    })
    .await;

    handle.send(MatrixCmd::ResumeSync);
    handle.send(MatrixCmd::Shutdown);
    while let Some(event) = events.recv().await {
        assert!(
            !matches!(event, MatrixEvent::SessionSaved(false)),
            "a save put off by the fence is no failed one"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A burst past the 32-command freeze buffer refuses the 33rd command with an explicit
/// failure notice instead of silently dropping the oldest buffered command, and delivers
/// the first 32 commands in FIFO order once resumed.
#[tokio::test(flavor = "multi_thread")]
async fn worker_refuses_overflow_command_while_frozen_and_preserves_first_32_in_order() {
    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-bufcap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "bufcaptest".into(),
    };
    paths.create_dirs().unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("initial sync");

    while events.try_recv().is_ok() {}

    handle.arm_write_fence();
    handle.send(MatrixCmd::PauseSync);
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Send 33 commands while frozen: first 32 buffer; 33rd must be refused immediately.
    for generation in 1..=33u64 {
        handle.send(MatrixCmd::Paginate {
            room_id: "!none:localhost".to_owned(),
            generation,
        });
    }
    let refusal = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::ActionFailed(msg) => return msg,
                MatrixEvent::Paginated { generation, .. } => {
                    panic!("command {generation} ran while worker was paused");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("33rd command must receive a refusal event while paused");
    assert!(
        refusal.contains("paused"),
        "unexpected refusal wording: {refusal}"
    );
    // What the app says of big uploads past the cap is dropped without a word: it
    // says it again on resume. Before, each was refused with "The Matrix side is
    // paused", for nothing the user did (the next loop panics on that).
    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Waiting {
        room_id: "!none:localhost".to_owned(),
        files: Vec::new(),
    }));
    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Forget {
        uploads: vec![1],
    }));
    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: 1 }));
    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Told));
    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Keep {
        uploads: Vec::new(),
    }));
    // A message and files past the cap go back to their conversation, as not sent.
    // Before, they were refused like any command, and never answered: their text
    // and files were neither sent nor given back.
    handle.send(MatrixCmd::Send {
        send: 7,
        room_id: "!none:localhost".to_owned(),
        message: crate::format::parse("hello"),
        reply_to: None,
    });
    handle.send(MatrixCmd::SendFiles {
        metadata: Metadata::Keep,
        send: 8,
        room_id: "!none:localhost".to_owned(),
        files: vec![std::path::PathBuf::from("/nowhere/notes.txt").into()],
        caption: None,
        reply_to: None,
        noted: Vec::new(),
    });
    let not_sent = tokio::time::timeout(Duration::from_secs(5), async {
        let mut answered = Vec::new();
        while answered.len() < 2 {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::TextNotSent { send, reason }
                | MatrixEvent::FilesNotSent { send, reason } => {
                    assert_eq!(reason, "Could not send: this tab is paused");
                    answered.push(send);
                }
                MatrixEvent::ActionFailed(msg) => panic!("refused, not answered: {msg}"),
                _ => {}
            }
        }
        answered
    })
    .await
    .expect("a message and files past the cap are answered");
    assert_eq!(not_sent, [7, 8]);
    // So is a draft, of a room or a thread: the app waits for that before it gives the store
    // a later one of the same conversation.
    let draft = |save| MatrixCmd::SaveDraft {
        room_id: "!none:localhost".to_owned(),
        text: "hello".to_owned(),
        below_stored: false,
        save,
    };
    handle.send(draft(9));
    handle.send(MatrixCmd::InThread {
        root: "$root:localhost".to_owned(),
        command: Box::new(draft(10)),
    });
    let not_saved = tokio::time::timeout(Duration::from_secs(5), async {
        let mut answered = Vec::new();
        while answered.len() < 2 {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::DraftNotSaved { thread, save, .. } => answered.push((thread, save)),
                MatrixEvent::ActionFailed(msg) => panic!("refused, not answered: {msg}"),
                _ => {}
            }
        }
        answered
    })
    .await
    .expect("a draft past the cap is answered");
    assert_eq!(
        not_saved,
        [(None, 9), (Some("$root:localhost".to_owned()), 10)]
    );

    // Resume: the first 32 commands must execute in exact FIFO order (1..=32), never 33.
    handle.disarm_write_fence();
    handle.send(MatrixCmd::ResumeSync);
    let delivered = tokio::time::timeout(Duration::from_secs(10), async {
        let mut order = Vec::with_capacity(32);
        while order.len() < 32 {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Paginated { generation, .. } => order.push(generation),
                MatrixEvent::ActionFailed(err) => {
                    panic!("unexpected extra ActionFailed after resume: {err}");
                }
                _ => {}
            }
        }
        order
    })
    .await
    .expect("all 32 buffered commands must arrive after resume");
    let expected: Vec<u64> = (1..=32).collect();
    assert_eq!(delivered, expected);

    // Confirm command 33 does not sneak through afterwards.
    let extra_33 = tokio::time::timeout(Duration::from_millis(250), async {
        loop {
            if matches!(
                events.recv().await,
                Some(MatrixEvent::Paginated { generation: 33, .. })
            ) {
                return true;
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(!extra_33, "refused 33rd command must never execute");

    handle.send(MatrixCmd::Shutdown);
    handle.stopped().await;
    let _ = std::fs::remove_dir_all(&root);
}
