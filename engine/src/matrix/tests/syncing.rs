//! The whole worker against a server that is slow, silent or broken: when the sync starts again, what
//! the app is told meanwhile, and that nothing written is lost.

use std::time::Duration;

use super::mock_server::MockMatrixServer;
use crate::matrix::{
    KeywordsCmd, KeywordsEvent, ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, MatrixEventRx,
    NotifyLevel, SecretStoreMode, SyncStatus, WorkerOptions, spawn_with, sync_retry,
};
use crate::paths::Paths;

/// The sync keeps failing in the app (on an iPhone the event cache held what
/// its store never got; here the server sends what the app cannot read). The SDK's
/// offline mode started the sync again at once each time, about once a second, and the
/// bar blinked. Now: a few
/// starts with pauses that grow, offline said once after the grace and nothing else
/// meanwhile, what failed told (and a reload offered from the third failure), and once
/// the server answers well again, synced after the sync has held.
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_that_keeps_failing_slows_down_and_says_offline_once() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-flap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "flaptest".into(),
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
    .expect("timed out waiting for initial sync");
    // What the start still had on its way (a second `Synced`: the first state is told
    // once by itself and once by its subscriber).
    let _ = tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            events.recv().await.expect("worker stopped");
        }
    })
    .await;

    // Failing for 9 s: failures at about 0, 0, 1, 3 and 7 s.
    server.bad_sync.store(true, Ordering::SeqCst);
    let before = server.syncs.load(Ordering::SeqCst);
    let began = crate::time::Instant::now();
    let mut statuses = Vec::new();
    let mut troubles = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(9), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Sync(status) => statuses.push((began.elapsed(), status)),
                MatrixEvent::SyncTrouble(trouble) => troubles.push(trouble),
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
    })
    .await;
    let requests = server.syncs.load(Ordering::SeqCst) - before;
    // Two syncs per start (the room list's and the encryption's), five starts or so;
    // the SDK's own mode: one start per answer, hundreds in 9 s against this server.
    assert!(
        (3..=24).contains(&requests),
        "{requests} sync requests in 9 s"
    );
    assert_eq!(
        statuses
            .iter()
            .map(|(_, status)| status)
            .collect::<Vec<_>>(),
        [&SyncStatus::Offline],
        "{statuses:?}"
    );
    let offline_after = statuses[0].0;
    assert!(
        offline_after >= sync_retry::GRACE && offline_after < Duration::from_secs(5),
        "offline after {offline_after:?}"
    );
    assert!((4..=7).contains(&troubles.len()), "{troubles:?}");
    for (n, trouble) in troubles.iter().enumerate() {
        assert_eq!(trouble.why, "unreadable answer");
        assert_eq!(trouble.in_a_row, u32::try_from(n + 1).unwrap());
        assert_eq!(
            trouble.reload,
            trouble.in_a_row >= sync_retry::RELOAD_AFTER,
            "{trouble:?}"
        );
        assert!(trouble.answered, "{trouble:?}");
    }

    // The server is well again, and the app comes back to the page: the start comes
    // at once, and the bar says synced once the sync has held.
    server.bad_sync.store(false, Ordering::SeqCst);
    handle.send(MatrixCmd::NudgeSync);
    let back = crate::time::Instant::now();
    let mut reload_withdrawn = false;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                MatrixEvent::Sync(other) => panic!("{other:?} before synced"),
                MatrixEvent::SyncTrouble(trouble) => {
                    assert!(!trouble.reload, "{trouble:?}");
                    reload_withdrawn = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for the sync to hold again");
    assert!(back.elapsed() >= sync_retry::SETTLE, "{:?}", back.elapsed());
    // The withdrawal comes right after `Synced`.
    if !reload_withdrawn {
        let trouble = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let MatrixEvent::SyncTrouble(trouble) =
                    events.recv().await.expect("worker stopped")
                {
                    return trouble;
                }
            }
        })
        .await
        .expect("the reload offer is withdrawn");
        assert!(!trouble.reload);
        // (What the server answered then says nothing of the next failure.)
        assert!(!trouble.answered);
    }

    handle.send(MatrixCmd::Shutdown);
    let _ = std::fs::remove_dir_all(&root);
}

/// A sync whose requests get no answer (a hung server, a black-holed network) is
/// noticed: the app is told it timed out, the sync starts again at once (each time
/// the watchdog's wait is over), and the bar says offline after the grace. Before, it said
/// "Synced" all along: for good in the browser, natively for about three minutes. Once
/// the server answers again, synced.
#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_sync_is_noticed_and_started_again() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-stall-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "stalltest".into(),
    };
    paths.create_dirs().unwrap();
    let options = WorkerOptions {
        sync_stall: Duration::from_secs(2),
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
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for initial sync");
    let _ = tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            events.recv().await.expect("worker stopped");
        }
    })
    .await;

    server.stall_sync.store(true, Ordering::SeqCst);
    let trouble = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::SyncTrouble(trouble) => return trouble,
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
    })
    .await
    .expect("a sync that gets no answer is noticed");
    assert_eq!(trouble.why, "timed out");
    assert_eq!(trouble.in_a_row, 1);
    assert!(!trouble.reload, "a stall is not the app's own: {trouble:?}");
    // Started again: new requests come (and hang too).
    let asked = server.syncs.load(Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(5), async {
        while server.syncs.load(Ordering::SeqCst) <= asked {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the stalled sync is started again");
    // Still nothing: offline, said once, and more failures told.
    let mut troubles = vec![trouble];
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Sync(SyncStatus::Offline) => return,
                MatrixEvent::Sync(other) => panic!("{other:?} while it stalls"),
                MatrixEvent::SyncTrouble(trouble) => troubles.push(trouble),
                _ => {}
            }
        }
    })
    .await
    .expect("offline after the grace");

    // The server answers again: synced once the sync has held.
    server.stall_sync.store(false, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(25), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                MatrixEvent::SyncTrouble(trouble) => troubles.push(trouble),
                _ => {}
            }
        }
    })
    .await
    .expect("synced again once the server answers");
    for (n, trouble) in troubles.iter().enumerate() {
        assert_eq!(trouble.why, "timed out", "{trouble:?}");
        assert_eq!(trouble.in_a_row, u32::try_from(n + 1).unwrap());
        assert!(!trouble.reload, "{trouble:?}");
    }

    handle.send(MatrixCmd::Shutdown);
    let _ = std::fs::remove_dir_all(&root);
}

/// A big profile takes a while from the start of the sync until the worker listens to it,
/// and a server nearby answers before that: that answer counts, as the next one may be a
/// long poll away.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_comes_while_the_worker_starts_is_heard() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-early-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "earlytest".into(),
    };
    paths.create_dirs().unwrap();
    let options = WorkerOptions {
        sync_patience: Duration::from_secs(2),
        start_takes: Duration::from_secs(2),
        ..WorkerOptions::agent(SecretStoreMode::File)
    };
    let (handle, mut events) = spawn_with(paths.clone(), options);
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    let said = tokio::time::timeout(Duration::from_secs(20), async {
        // The sync has had its first answers by the fourth request; from then on there are
        // none.
        while server.syncs.load(Ordering::SeqCst) < 4 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        server.stall_sync.store(true, Ordering::SeqCst);
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Connecting) => {}
                MatrixEvent::Sync(status) => return status,
                _ => {}
            }
        }
    });
    assert_eq!(said.await.expect("no word of the sync"), SyncStatus::Synced);

    handle.send(MatrixCmd::Shutdown);
    let _ = std::fs::remove_dir_all(&root);
}

/// "Synced" stands for answers of the server, not for a sync that was started: a server
/// that takes the requests and never answers is connecting, then without an answer, and
/// synced only once it does answer. A browser that loses its network is offline at once,
/// not when a request on its way fails, and back as soon as the server answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_never_answers_the_sync_is_not_called_synced() {
    use std::sync::atomic::Ordering;

    /// The next `count` words of the bar.
    async fn says(events: &mut MatrixEventRx, count: usize) -> Vec<SyncStatus> {
        let mut said = Vec::new();
        tokio::time::timeout(Duration::from_secs(20), async {
            while said.len() < count {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(status) if said.last() != Some(&status) => {
                        said.push(status);
                    }
                    _ => {}
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the bar said {said:?}, and nothing more"));
        said
    }

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-silence-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "silencetest".into(),
    };
    paths.create_dirs().unwrap();
    let options = WorkerOptions {
        sync_patience: Duration::from_secs(2),
        sync_stall: Duration::from_secs(5),
        ..WorkerOptions::agent(SecretStoreMode::File)
    };
    let (handle, mut events) = spawn_with(paths.clone(), options);
    server.stall_sync.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    assert_eq!(
        says(&mut events, 2).await,
        [SyncStatus::Connecting, SyncStatus::NoAnswer]
    );
    // What waits hangs for good; the watchdog's start is the first that is answered (it
    // may be offline for a moment, on a machine that takes long over the start).
    server.stall_sync.store(false, Ordering::SeqCst);
    let mut said = says(&mut events, 1).await;
    if said == [SyncStatus::Offline] {
        said = says(&mut events, 1).await;
    }
    assert_eq!(said, [SyncStatus::Synced]);

    handle.send(MatrixCmd::NetworkGone);
    assert_eq!(says(&mut events, 1).await, [SyncStatus::Offline]);
    handle.send(MatrixCmd::NudgeSync);
    assert_eq!(says(&mut events, 1).await, [SyncStatus::Synced]);

    handle.send(MatrixCmd::Shutdown);
    let _ = std::fs::remove_dir_all(&root);
}

/// A server that fails on the session's position for good (its own error, 500, start
/// after start: Continuwuity did so) gets fresh sync sessions, which it
/// answers, and the sync comes back. Asked from that position again and again, as the
/// SDK does by itself, it never came back, nor did what changed meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_the_server_fails_on_for_good_starts_anew_and_comes_back() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-sync-anew-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "syncanew".into(),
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
    .expect("the first sync");
    // Both sync sessions run from a position by now (the mock answers at once).
    tokio::time::sleep(Duration::from_secs(1)).await;

    server.fail_pos.store(true, Ordering::SeqCst);
    let mut failed = 0_u32;
    tokio::time::timeout(Duration::from_secs(30), async {
        while server.fresh_syncs.load(Ordering::SeqCst) == 0 {
            tokio::select! {
                event = events.recv() => {
                    if let MatrixEvent::SyncTrouble(_) = event.expect("worker stopped") {
                        failed += 1;
                    }
                }
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("the sessions never started anew ({failed} failures told meanwhile)")
    });
    assert!(
        failed >= 2,
        "the sessions start anew only after failures: {failed}"
    );
    server.fail_pos.store(false, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let MatrixEvent::Sync(SyncStatus::Synced) =
                events.recv().await.expect("worker stopped")
            {
                return;
            }
        }
    })
    .await
    .expect("synced again");

    handle.send(MatrixCmd::Shutdown);
    let _ = tokio::time::timeout(Duration::from_secs(10), async {
        while events.recv().await.is_some() {}
    })
    .await;
    let _ = std::fs::remove_dir_all(&root);
}

/// The SDK does not say why a change of the notification rules failed, but the sync knows that
/// nobody is there. "The server did not take the change" was told of a server nobody had reached.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_the_notification_rules_says_that_the_server_could_not_be_reached() {
    const ROOM: &str = "!room:localhost";
    let server = MockMatrixServer::start_with_room(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-rules-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "rulestest".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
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
                MatrixEvent::Rooms(rooms) => saw_room |= rooms.iter().any(|it| it.id == ROOM),
                _ => {}
            }
        }
    })
    .await
    .expect("the first sync, with the room");

    // One that is there to be removed. (The SDK asks nobody about any other.)
    handle.send(MatrixCmd::Keywords(KeywordsCmd::Add {
        request: 7,
        keyword: "deploy".into(),
    }));
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let MatrixEvent::Keywords(KeywordsEvent::Done { request: 7, result }) =
                events.recv().await.expect("worker stopped")
            {
                return assert_eq!(result, Ok(()));
            }
        }
    })
    .await
    .expect("added");

    // From here on nobody listens at its address.
    drop(server);
    tokio::time::timeout(Duration::from_secs(30), async {
        while !matches!(
            events.recv().await.expect("worker stopped"),
            MatrixEvent::Sync(SyncStatus::Offline)
        ) {}
    })
    .await
    .expect("offline without a server");

    handle.send(MatrixCmd::Keywords(KeywordsCmd::Add {
        request: 1,
        keyword: "lunch".into(),
    }));
    handle.send(MatrixCmd::Keywords(KeywordsCmd::Remove {
        request: 2,
        keyword: "deploy".into(),
    }));
    handle.send(MatrixCmd::Manage(ManageCmd::SetNotify {
        room_id: ROOM.into(),
        level: NotifyLevel::Mute,
    }));
    let (mut keyword, mut removed, mut room) = (None, None, None);
    tokio::time::timeout(Duration::from_secs(60), async {
        while keyword.is_none() || removed.is_none() || room.is_none() {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Keywords(KeywordsEvent::Done { request: 1, result }) => {
                    keyword = Some(result);
                }
                MatrixEvent::Keywords(KeywordsEvent::Done { request: 2, result }) => {
                    removed = Some(result);
                }
                MatrixEvent::Manage(ManageEvent::Done { result, .. }) => room = Some(result),
                _ => {}
            }
        }
    })
    .await
    .expect("all are answered");
    let nobody = |what: &str| Some(Err(format!("{what}: the server could not be reached")));
    assert_eq!(keyword, nobody("Could not add the keyword"));
    assert_eq!(removed, nobody("Could not remove the keyword"));
    assert_eq!(room, nobody("Could not change the notifications"));

    handle.send(MatrixCmd::Shutdown);
    let _ = std::fs::remove_dir_all(&root);
}
