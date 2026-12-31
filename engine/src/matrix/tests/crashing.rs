//! A session that breaks down, by a panic or an error at its start: nothing of it goes on in the
//! background, its client lets go of the stores, and the app gets its answers.

use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk_ui::sync_service::{State, SyncService};
use tokio::sync::mpsc::unbounded_channel;

#[cfg(not(target_family = "wasm"))]
use crate::matrix::ActiveClientSlot;
use crate::matrix::ended::Ended;
use crate::matrix::keep_tokens::TokenWrites;
use crate::matrix::session_loop::watch_room_state;
use crate::matrix::sync_start_stop::{SyncStarted, SyncStopGuard};
use crate::matrix::{
    DevicesEvent, Fetching, MatrixEvent, ReauthKind, ReauthTarget, Recovered, SecretStoreMode,
    Worker, WorkerOptions, agent, calls, direct, emotes, left, manage, people, recovery, rooms,
    safety, session,
};
use crate::paths::Paths;
use crate::picture_metadata::Metadata;
use crate::rt;

/// Unwinding a task that owns session managers and event handler drop guards drops
/// `Client` (no `Calls` handler `Arc` cycle) and aborts every background task so
/// `events` closes immediately without calling `.stop()` (`A4-1`).
#[tokio::test]
async fn worker_unwind_drops_client_and_closes_events_without_calling_stop() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let weak_client = client.downgrade();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();

    let task = rt::spawn(async move {
        let (_ignored_tx, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
        let own_refresh = std::sync::Arc::new(tokio::sync::watch::Sender::new(0u64));
        let own_room_names = people::OwnRoomNames::default();
        let left = left::LeftRooms::default();
        let notification_settings = client.notification_settings().await;
        let space_service =
            std::sync::Arc::new(matrix_sdk_ui::spaces::SpaceService::new(client.clone()).await);
        let people = people::People::start(
            client.clone(),
            events_tx.clone(),
            own_refresh.clone(),
            own_room_names.clone(),
            left.clone(),
            direct::Door::default(),
        );
        let relist = std::sync::Arc::new(tokio::sync::Notify::new());
        let manager = manage::Manager::new(
            client.clone(),
            events_tx.clone(),
            own_room_names.clone(),
            people.sync_poke(),
            own_refresh.clone(),
            left.clone(),
            notification_settings.clone(),
            relist,
            std::sync::Arc::clone(&space_service),
        );
        let manage_refresh = manager.refresh_signal();

        let _timelines = rooms::Timelines::new(
            client.clone(),
            events_tx.clone(),
            ignored.clone(),
            own_refresh.subscribe(),
            own_room_names,
            left.clone(),
        );
        let _people = people;
        let _manager = manager;
        let calls = calls::Calls::new(
            client.clone(),
            events_tx.clone(),
            ignored.clone(),
            left.clone(),
            true,
            notification_settings,
        );
        let _rtc_guard = calls.register_handler();
        let emote_mgr = emotes::EmoteManager::new(
            client.clone(),
            events_tx.clone(),
            left.clone(),
            space_service,
            manage_refresh.clone(),
        );
        let _emote_guards = emote_mgr.register_handlers(&client);
        let _state_guard = watch_room_state::<
            matrix_sdk::ruma::events::room::name::SyncRoomNameEvent,
        >(&client, &manage_refresh);
        let _agent = agent::Agent::new(
            client.clone(),
            events_tx.clone(),
            ignored,
            left,
            Metadata::Keep,
        );

        // Simulate an unexpected panic in the session loop — `.stop()` is never called.
        panic!("simulated mid-session unwind");
    });

    let join_err = task.await.expect_err("task should panic");
    assert!(join_err.is_panic());

    // Drain any initial event (`OwnProfile`) until EOF; must close promptly.
    let closed = rt::timeout(Duration::from_secs(3), async {
        while events_rx.recv().await.is_some() {}
    })
    .await;
    assert!(
        closed.is_ok(),
        "all background tasks holding events_tx must abort on unwind"
    );

    // Give aborted tasks a brief turn to release their dropped futures and `Client` clones.
    let released = rt::timeout(Duration::from_secs(3), async {
        while weak_client.get().is_some() {
            tokio::task::yield_now().await;
            rt::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(
        released.is_ok(),
        "Client must drop on unwind with zero Arc cycle in event handlers"
    );
}

/// Unwinding a task that started a REAL `SyncService`
/// genuinely held in `State::Running` (sliding-sync request held open by the stand-in
/// server) drops `SyncStopGuard`, which stops `SyncService` so the `Client` drops
/// before any respawn. Without `SyncStopGuard`, `SyncService` stays running forever.
#[tokio::test]
async fn worker_unwind_with_real_sync_service_stops_sync_and_drops_client() {
    let client = left::testing::Server {
        hold_sliding_sync: true,
        ..Default::default()
    }
    .client()
    .await;
    let slot = ActiveClientSlot::default();
    slot.set(&client);
    assert!(slot.is_alive());

    let task = rt::spawn(async move {
        let sync = std::sync::Arc::new(
            SyncService::builder(client.clone())
                .with_room_list_timeline_limit(20)
                .build()
                .await
                .expect("build real SyncService against stand-in server"),
        );
        let _sync_guard = SyncStopGuard::new(sync.clone(), SyncStarted::now());
        let state = sync.state();
        sync.start().await;
        // Verify sliding-sync is genuinely held in State::Running (never fell into
        // State::Error due to invalid sliding-sync body!).
        rt::sleep(Duration::from_millis(50)).await;
        assert!(
            matches!(state.get(), State::Running),
            "SyncService must still be genuinely Running right before unwind (T1)"
        );
        // Drop `client` local and unwind without calling normal `sync.stop()`.
        drop(client);
        panic!("simulated worker panic with running SyncService");
    });

    let err = task.await.expect_err("task should panic");
    assert!(err.is_panic());
    assert!(
        slot.wait_until_dropped(Duration::from_secs(4)).await,
        "SyncStopGuard must stop SyncService on unwind so Client drops before respawn"
    );
}

/// cancelling/dropping `Worker::run_session` itself mid-session against
/// a running sliding-sync stand-in drops `SyncStopGuard` and every handler/manager so
/// the `Client` drops cleanly and `events` closes.
#[tokio::test]
async fn run_session_unwind_drops_client_and_closes_events() {
    let client = left::testing::Server {
        hold_sliding_sync: true,
        ..Default::default()
    }
    .client()
    .await;
    let slot = ActiveClientSlot::default();
    slot.set(&client);
    let (_cmd_tx, cmd_rx) = unbounded_channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-run-session-unwind-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut worker = Worker {
        paths: Paths {
            config_dir: dir.join("config"),
            data_dir: dir.join("data"),
            log_dir: dir.join("log"),
            runtime_dir: dir.join("run"),
            profile: "test-run-session-unwind".into(),
        },
        options: WorkerOptions::app(SecretStoreMode::File, false),
        commands: cmd_rx,
        events: events_tx,
        fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        fence_is_up: tokio::sync::watch::Sender::new(false),
        ended: Ended::default(),
        client_slot: slot.clone(),
    };
    let active = session::ActiveSession {
        client,
        target: ReauthTarget {
            homeserver: "http://127.0.0.1:1".to_owned(),
            user_id: left::testing::ME.to_owned(),
            device_id: "STANDIN".to_owned(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        passphrase: String::new(),
        in_keyring: false,
        keyring_profile: None,
        crypto: Default::default(),
    };
    let left = left::LeftRooms::default();

    let handle = rt::spawn(async move {
        let _ = worker
            .run_session(&active, None, &left, &TokenWrites::default())
            .await;
        drop(active);
        drop(worker);
    });

    // Wait until `run_session` completes setup (SyncService::build + all_rooms + LoggedIn).
    let logged_in = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(ev) = events_rx.recv().await {
            if matches!(ev, MatrixEvent::LoggedIn { .. }) {
                return true;
            }
        }
        false
    })
    .await
    .expect("run_session must emit LoggedIn");
    assert!(logged_in);
    assert!(slot.is_alive());

    // Abort `run_session` directly (dropping every guard/manager on its stack).
    handle.abort();
    let _ = handle.await;

    assert!(
        slot.wait_until_dropped(Duration::from_secs(4)).await,
        "dropping run_session mid-flight must stop SyncService and drop Client"
    );
    // Event channel closes once worker's event sender drops with run_session.
    let closed = tokio::time::timeout(Duration::from_secs(2), async {
        while events_rx.recv().await.is_some() {}
    })
    .await;
    assert!(
        closed.is_ok(),
        "events channel must close when worker drops"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `run_session` emits `LoggedIn` only after `SyncService::build()`
/// and `all_rooms()` both succeed — an unauthenticated / failing setup emits no
/// `MatrixEvent::LoggedIn`.
#[tokio::test]
async fn run_session_does_not_emit_logged_in_when_setup_fails() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (_cmd_tx, cmd_rx) = unbounded_channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let nowhere = std::env::temp_dir().join("matrix-rat-no-login-on-fail");
    let mut worker = Worker {
        paths: Paths {
            config_dir: nowhere.join("config"),
            data_dir: nowhere.join("data"),
            log_dir: nowhere.join("log"),
            runtime_dir: nowhere.join("run"),
            profile: "test-no-login-on-fail".into(),
        },
        options: WorkerOptions::app(SecretStoreMode::File, false),
        commands: cmd_rx,
        events: events_tx,
        fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        fence_is_up: tokio::sync::watch::Sender::new(false),
        #[cfg(not(target_family = "wasm"))]
        client_slot: ActiveClientSlot::default(),
        ended: Ended::default(),
    };
    let active = session::ActiveSession {
        client,
        target: ReauthTarget {
            homeserver: "http://127.0.0.1:1".to_owned(),
            user_id: "@alice:example.org".to_owned(),
            device_id: "DEV".to_owned(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        passphrase: String::new(),
        in_keyring: false,
        keyring_profile: None,
        crypto: Default::default(),
    };
    let left = left::LeftRooms::default();
    let err = worker
        .run_session(&active, None, &left, &TokenWrites::default())
        .await;
    assert!(err.is_err(), "failing session setup must return Err");
    while let Ok(ev) = events_rx.try_recv() {
        assert!(
            !matches!(ev, MatrixEvent::LoggedIn { .. }),
            "LoggedIn must not be emitted when session setup fails: {ev:?}"
        );
    }
}

/// The window with the recovery key waits for the answer, also if entering it panics.
#[tokio::test]
async fn a_recovery_that_panics_is_answered_and_nothing_is_fetched_after_it() {
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let looked = |found| std::future::ready(found);
    let panics = async { panic!("synthetic recover panic") };
    let recovered = recovery::told(tx.clone(), panics, looked(Recovered::All)).await;
    assert!(matches!(
        rx.try_recv(),
        Ok(MatrixEvent::RecoverResult(Err(_)))
    ));
    assert!(!recovered, "nothing is fetched after it");
    // Fetching what was caught while logged out follows a key that was accepted, and
    // only that; its own panic is told as well.
    for (unlocked, found) in [
        (Ok(()), Recovered::All),
        (Ok(()), Recovered::NotTheMainKey),
        (Err("no".to_owned()), Recovered::All),
    ] {
        let wanted = unlocked.clone().map(|()| found);
        let recovered = recovery::told(tx.clone(), async { unlocked }, looked(found)).await;
        assert_eq!(recovered, wanted.is_ok());
        let Ok(MatrixEvent::RecoverResult(result)) = rx.try_recv() else {
            panic!("not told");
        };
        assert_eq!(result, wanted);
    }
    recovery::fetch_caught(tx, async {
        panic!("synthetic fetching panic");
    })
    .await;
    assert!(matches!(
        rx.try_recv(),
        Ok(MatrixEvent::Devices(DevicesEvent::Fetching(
            Fetching::Failed(Some(_))
        )))
    ));
}

/// The browser gives no request up by itself, and the window with the recovery key has no other
/// way on.
#[tokio::test(start_paused = true)]
async fn a_recovery_that_the_server_never_answers_is_given_up() {
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let looking = std::future::ready(Recovered::All);
    let unlocking = recovery::told(tx, std::future::pending(), looking);
    let recovered = tokio::time::timeout(Duration::from_secs(3_600), unlocking).await;
    assert!(!recovered.expect("not answered"));
    assert!(matches!(
        rx.try_recv(),
        Ok(MatrixEvent::RecoverResult(Err(why)))
            if why == "Could not unlock your history: the server did not answer in time"
    ));
}

/// The server took the key: that this device could not be signed in time, or that looking at it
/// went wrong, does not make "wrong key" of it, and what was caught while logged out is fetched.
#[tokio::test(start_paused = true)]
async fn a_recovery_key_that_was_accepted_stays_accepted_whatever_becomes_of_the_look_after_it() {
    let looks: [futures::future::LocalBoxFuture<'_, Recovered>; 2] = [
        Box::pin(std::future::pending()),
        Box::pin(async { panic!("synthetic look panic") }),
    ];
    for looking in looks {
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let unlocking = recovery::told(tx, async { Ok(()) }, looking);
        let recovered = tokio::time::timeout(Duration::from_secs(3_600), unlocking).await;
        assert_eq!(recovered, Ok(true));
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::RecoverResult(Ok(Recovered::All)))
        ));
        assert!(rx.try_recv().is_err(), "told once");
    }
}

/// Verifies that a genuine panic unwind drops `SyncStopGuard` and stops `SyncService`
/// so the `Client` reference count drops to zero. Paired with
/// `worker_unwind_with_real_sync_service_stops_sync_and_drops_client` (which cancels
/// `run_session` directly, dropping all `run_session` locals in the same order),
/// this covers both real panic unwinding of the stop guard and `run_session` teardown.
#[tokio::test]
async fn run_session_panic_unwind_stops_sync_and_drops_client() {
    let client = left::testing::Server {
        hold_sliding_sync: true,
        ..Default::default()
    }
    .client()
    .await;
    let slot = ActiveClientSlot::default();
    slot.set(&client);
    let sync = std::sync::Arc::new(
        SyncService::builder(client.clone())
            .build()
            .await
            .expect("build SyncService against sliding-sync stand-in"),
    );
    sync.start().await;
    let mut state_stream = sync.state();
    let running = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if matches!(
                state_stream.get(),
                matrix_sdk_ui::sync_service::State::Running
            ) {
                return true;
            }
            if state_stream.next().await.is_none() {
                return false;
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        running,
        "SyncService must reach State::Running before panic"
    );
    drop(state_stream);
    drop(client);

    let guard_handle = rt::spawn(async move {
        let _stop_guard = SyncStopGuard::new(sync, SyncStarted::now());
        panic!("synthetic mid-session panic unwind");
    });
    let join_err = guard_handle
        .await
        .expect_err("task must unwind via real panic");
    assert!(join_err.is_panic(), "must be a real panic, not an abort");

    assert!(
        slot.wait_until_dropped(Duration::from_secs(4)).await,
        "SyncStopGuard unwind drop must stop SyncService and drop Client"
    );
}

#[tokio::test]
async fn run_active_session_emits_worker_needs_restart_when_client_outlives_fence() {
    let client = matrix_sdk::Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    // Hold a strong clone outside `ActiveSession` so the drop fence times out.
    let _pinned = client.clone();

    let (_cmd_tx, cmd_rx) = unbounded_channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let nowhere = std::env::temp_dir().join("matrix-rat-active-session-fence");
    let mut worker = Worker {
        paths: Paths {
            config_dir: nowhere.join("config"),
            data_dir: nowhere.join("data"),
            log_dir: nowhere.join("log"),
            runtime_dir: nowhere.join("run"),
            profile: "test-active-session-fence".into(),
        },
        options: WorkerOptions::app(SecretStoreMode::File, false),
        commands: cmd_rx,
        events: events_tx,
        fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        fence_is_up: tokio::sync::watch::Sender::new(false),
        ended: Ended::default(),
        client_slot: ActiveClientSlot::default(),
    };
    let active = session::ActiveSession {
        client,
        target: ReauthTarget {
            homeserver: "http://127.0.0.1:1".to_owned(),
            user_id: "@alice:example.org".to_owned(),
            device_id: "DEV".to_owned(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        passphrase: String::new(),
        in_keyring: false,
        keyring_profile: None,
        crypto: Default::default(),
    };
    let mut pending = None;
    let keep_running = worker
        .run_active_session_with_delays(
            active,
            None,
            &mut pending,
            Duration::from_millis(20),
            Duration::from_millis(60),
        )
        .await;
    assert!(
        !keep_running,
        "run_active_session must stop worker when old Client outlives fence"
    );
    let mut saw_restarting = false;
    let mut saw_needs_restart = false;
    while let Ok(ev) = events_rx.try_recv() {
        if matches!(ev, MatrixEvent::SessionRestarting) {
            saw_restarting = true;
        }
        if matches!(ev, MatrixEvent::WorkerNeedsRestart) {
            saw_needs_restart = true;
        }
    }
    assert!(saw_restarting, "expected SessionRestarting before retry");
    assert!(
        saw_needs_restart,
        "expected WorkerNeedsRestart when Client stayed alive past fence"
    );
}
