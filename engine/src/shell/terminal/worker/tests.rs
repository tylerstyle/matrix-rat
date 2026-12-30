#[test]
fn drain_matrix_events_coalesces_snapshots_respects_held_order_and_caps_budget() {
    use std::time::Duration;

    use crate::app::App;
    use crate::matrix::{MatrixEvent, SyncStatus};
    use crate::model::{ItemRef, Message};

    let mut app = App::demo();
    let room_id = app.rooms[0].id.clone();
    let msg = |id: &str, body: &str| Message {
        id: id.to_owned(),
        item: Some(ItemRef::Event(format!("${id}"))),
        sender: "ann".to_owned(),
        body: body.to_owned(),
        ..Message::default()
    };
    let timeline = |id: &str, body: &str| MatrixEvent::Timeline {
        room_id: room_id.clone(),
        generation: 0,
        messages: vec![msg(id, body)],
        reached_start: true,
        detached: None,
    };

    let limits = |most| crate::shell::terminal::BatchLimits {
        taken: most,
        given: most,
        time: Duration::from_secs(1),
        ..crate::shell::terminal::MATRIX_BATCH
    };

    // 1. With no older held events, `first` is coalesced with a newer snapshot of the
    //    same generation already waiting in the channel before `on_matrix` runs.
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let mut held = crate::shell::terminal::external_editor::HeldEvents::default();
    let rev_before = app.timeline_rev;
    tx.send(timeline("2", "fresh")).unwrap();
    tx.send(MatrixEvent::Typing {
        generation: 0,
        names: vec!["ann".into()],
    })
    .unwrap();
    crate::shell::terminal::drain_matrix_events(
        timeline("1", "stale"),
        &mut held,
        Some(&mut rx),
        &mut app,
        limits(8),
    );
    assert_eq!(app.rooms[0].messages.len(), 1);
    assert_eq!(app.rooms[0].messages[0].body, "fresh");
    assert_eq!(app.timeline_rev, rev_before + 1);
    assert_eq!(app.rooms[0].typing.as_deref(), Some("ann"));
    assert!(held.is_empty());

    // 2. With older held events present, held events apply first, a newer channel
    //    snapshot replaces the queued held one, and a 1-event cap leaves the rest
    //    safely held for the next turn without losing any.
    held.push(MatrixEvent::Sync(SyncStatus::Offline));
    held.push(timeline("3", "old-held"));
    held.push(MatrixEvent::Typing {
        generation: 0,
        names: vec!["bob".into()],
    });
    tx.send(timeline("4", "newer-chan")).unwrap();

    let rev_mid = app.timeline_rev;
    let first = held.pop().unwrap();
    crate::shell::terminal::drain_matrix_events(
        first,
        &mut held,
        Some(&mut rx),
        &mut app,
        limits(1),
    );
    assert_eq!(app.sync, Some(SyncStatus::Offline));
    assert_eq!(app.rooms[0].messages[0].body, "fresh");
    assert_eq!(app.timeline_rev, rev_mid);
    assert!(!held.is_empty());

    let second = held.pop().unwrap();
    crate::shell::terminal::drain_matrix_events(
        second,
        &mut held,
        Some(&mut rx),
        &mut app,
        limits(8),
    );
    assert_eq!(app.rooms[0].messages[0].body, "newer-chan");
    assert_eq!(app.timeline_rev, rev_mid + 1);
    assert_eq!(app.rooms[0].typing.as_deref(), Some("bob"));
    assert!(held.is_empty());
}

#[test]
fn worker_restart_budget_enforces_three_per_five_minutes_backoff_and_reset() {
    use super::super::{Duration, Instant};
    let mut budget = crate::shell::terminal::WorkerRestartBudget::default();
    let t0 = Instant::now();
    assert_eq!(budget.record_crash(t0), Some(Duration::from_secs(2)));
    assert_eq!(
        budget.record_crash(t0 + Duration::from_secs(10)),
        Some(Duration::from_secs(5))
    );
    assert_eq!(
        budget.record_crash(t0 + Duration::from_secs(20)),
        Some(Duration::from_secs(15))
    );
    // 4th crash inside 5 minutes exhausts the budget.
    assert_eq!(budget.record_crash(t0 + Duration::from_secs(30)), None);
    // Still exhausted at 299s from t0.
    assert_eq!(budget.record_crash(t0 + Duration::from_secs(299)), None);
    // At 300s from t0, the t0 entry ages out so one restart slot reopens (3rd-level 15s backoff).
    assert_eq!(
        budget.record_crash(t0 + Duration::from_secs(300)),
        Some(Duration::from_secs(15))
    );
    // Once all entries age past 5 minutes, backoff resets back to 2s.
    assert_eq!(
        budget.record_crash(t0 + Duration::from_secs(601)),
        Some(Duration::from_secs(2))
    );
    // Explicit manual reset clears the window immediately.
    budget.reset();
    assert_eq!(
        budget.record_crash(t0 + Duration::from_secs(602)),
        Some(Duration::from_secs(2))
    );
}

#[test]
fn drain_matrix_events_stops_and_reports_worker_crashed() {
    use super::super::{App, Config, MatrixEvent};
    let (handle, _cmds) = crate::matrix::MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle),
        crate::theme::ColorScheme::Dark,
    );
    let mut held = crate::shell::terminal::external_editor::HeldEvents::default();
    let (tx, mut rx) = crate::matrix::matrix_event_channel();

    // Direct WorkerCrashed returns Crashed immediately.
    assert_eq!(
        crate::shell::terminal::drain_matrix_events(
            MatrixEvent::WorkerCrashed,
            &mut held,
            Some(&mut rx),
            &mut app,
            crate::shell::terminal::MATRIX_BATCH,
        ),
        Some(crate::shell::terminal::WorkerStop::Crashed)
    );

    // Direct WorkerNeedsRestart returns NeedsRestart immediately.
    assert_eq!(
        crate::shell::terminal::drain_matrix_events(
            MatrixEvent::WorkerNeedsRestart,
            &mut held,
            Some(&mut rx),
            &mut app,
            crate::shell::terminal::MATRIX_BATCH,
        ),
        Some(crate::shell::terminal::WorkerStop::NeedsRestart)
    );

    // Queued WorkerCrashed behind another event applies earlier events then returns Crashed.
    tx.send(MatrixEvent::WorkerCrashed).unwrap();
    assert_eq!(
        crate::shell::terminal::drain_matrix_events(
            MatrixEvent::Sync(crate::matrix::SyncStatus::Offline),
            &mut held,
            Some(&mut rx),
            &mut app,
            crate::shell::terminal::MATRIX_BATCH,
        ),
        Some(crate::shell::terminal::WorkerStop::Crashed)
    );
    assert_eq!(app.sync, Some(crate::matrix::SyncStatus::Offline));
}

/// `WorkerLoopState::on_crash` / `try_respawn_with` enforces
/// the `dying_client` drop fence (refusing respawn while the old `Client` stays alive
/// and transitioning to `Stopped` once the fence expires, then respawning cleanly once
/// the old `Client` actually drops), and enforces the 3-in-5-min restart budget.
#[tokio::test]
async fn worker_loop_state_fences_respawn_on_live_client_and_enforces_budget() {
    use super::super::{App, Config, Duration, Instant, Paths, WORKER_CLIENT_DROP_FENCE};

    let nowhere = std::env::temp_dir().join("matrix-rat-worker-loop-fence");
    let paths = Paths {
        config_dir: nowhere.join("config"),
        data_dir: nowhere.join("data"),
        log_dir: nowhere.join("log"),
        runtime_dir: nowhere.join("run"),
        profile: "test-worker-loop-fence".into(),
    };
    let (handle, _cmds) = crate::matrix::MatrixHandle::for_test();
    let client = matrix_sdk::Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    handle.client_slot().set_for_test(&client);
    let (_tx, rx) = crate::matrix::matrix_event_channel();

    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle.clone()),
        crate::theme::ColorScheme::Dark,
    );
    let mut worker = crate::shell::terminal::WorkerLoopState {
        matrix: Some(handle),
        events: Some(rx),
        alive: true,
        held: crate::shell::terminal::external_editor::HeldEvents::default(),
        budget: crate::shell::terminal::WorkerRestartBudget::default(),
        restart_at: None,
        dying_client: None,
        fence_deadline: None,
    };

    let t0 = Instant::now();
    worker.on_crash(&paths, &mut app, t0);
    assert!(!worker.alive);
    assert!(app.worker_restarting());
    assert_eq!(worker.restart_at, Some(t0 + Duration::from_secs(2)));

    // While the previous Client is still strongly referenced, respawn MUST NOT run!
    let mut spawns = 0usize;
    let t_backoff = t0 + Duration::from_secs(2);
    let spawned = worker.try_respawn_with(&paths, &mut app, t_backoff, || {
        spawns += 1;
        let (h, _c) = crate::matrix::MatrixHandle::for_test();
        let (_tx, r) = crate::matrix::matrix_event_channel();
        (h, r)
    });
    assert!(!spawned, "must not respawn while old Client is still alive");
    assert_eq!(spawns, 0);
    assert!(
        worker.restart_at.is_some(),
        "should schedule brief fence poll"
    );
    assert!(app.worker_restarting());

    // Past the 4 s fence deadline with Client still alive -> refuse auto-respawn and
    // transition directly to Stopped with a truthful manual-restart message.
    let t_expired = t_backoff + WORKER_CLIENT_DROP_FENCE;
    let spawned = worker.try_respawn_with(&paths, &mut app, t_expired, || {
        spawns += 1;
        let (h, _c) = crate::matrix::MatrixHandle::for_test();
        let (_tx, r) = crate::matrix::matrix_event_channel();
        (h, r)
    });
    assert!(!spawned);
    assert_eq!(spawns, 0);
    assert!(app.worker_stopped());
    assert!(worker.restart_at.is_none());

    // Once the old Client finally drops, a manual restart succeeds immediately.
    drop(client);
    let spawned =
        worker.try_respawn_with(&paths, &mut app, t_expired + Duration::from_secs(1), || {
            spawns += 1;
            let (h, _c) = crate::matrix::MatrixHandle::for_test();
            let (_tx, r) = crate::matrix::matrix_event_channel();
            (h, r)
        });
    assert!(spawned, "respawn must succeed once previous Client drops");
    assert_eq!(spawns, 1);
    assert!(worker.alive);
    // Finding B: worker counts as Restarting (not live) until LoggedIn arrives!
    assert!(app.worker_restarting());
    assert!(!app.worker_live());
    app.on_matrix(crate::matrix::MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    assert!(app.worker_live());

    // Crash 3 more times inside 5 minutes (4 total) -> budget exhausts into Stopped.
    worker.on_crash(&paths, &mut app, t0 + Duration::from_secs(10));
    assert!(app.worker_restarting());
    worker.on_crash(&paths, &mut app, t0 + Duration::from_secs(20));
    assert!(app.worker_restarting());
    worker.on_crash(&paths, &mut app, t0 + Duration::from_secs(30));
    assert!(app.worker_stopped());
    assert!(worker.restart_at.is_none());
}

#[tokio::test]
async fn manual_restart_during_restarting_window_never_spawns_second_worker() {
    use super::super::{App, Config, Duration, Instant, Paths};
    use crate::action::Action;

    let nowhere = std::env::temp_dir().join("matrix-rat-single-respawn-fence");
    let paths = Paths {
        config_dir: nowhere.join("config"),
        data_dir: nowhere.join("data"),
        log_dir: nowhere.join("log"),
        runtime_dir: nowhere.join("run"),
        profile: "test-single-respawn-fence".into(),
    };
    let (handle, _cmds) = crate::matrix::MatrixHandle::for_test();
    let (_tx, rx) = crate::matrix::matrix_event_channel();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle.clone()),
        crate::theme::ColorScheme::Dark,
    );
    let mut worker = crate::shell::terminal::WorkerLoopState {
        matrix: Some(handle),
        events: Some(rx),
        alive: true,
        held: crate::shell::terminal::external_editor::HeldEvents::default(),
        budget: crate::shell::terminal::WorkerRestartBudget::default(),
        restart_at: None,
        dying_client: None,
        fence_deadline: None,
    };

    let t0 = Instant::now();
    worker.on_crash(&paths, &mut app, t0);
    assert!(app.worker_restarting());
    assert!(
        !app.worker_can_restart(),
        "manual restart must not be offered during automatic restart backoff"
    );

    let mut spawns = 0usize;
    let spawned = worker.try_respawn_with(&paths, &mut app, t0 + Duration::from_secs(2), || {
        spawns += 1;
        let (h, _c) = crate::matrix::MatrixHandle::for_test();
        let (_tx, r) = crate::matrix::matrix_event_channel();
        (h, r)
    });
    assert!(spawned);
    assert_eq!(spawns, 1);
    assert!(worker.alive);
    assert!(app.worker_restarting());

    // While the respawned worker is still starting (before LoggedIn), requesting a
    // restart via Action OR calling try_respawn_with directly must spawn NO second worker.
    assert!(
        !app.worker_can_restart(),
        "manual restart must stay disabled while respawned worker awaits LoggedIn"
    );
    app.perform(Action::RestartWorker);
    assert!(!app.take_worker_restart_request());
    let second = worker.try_respawn_with(&paths, &mut app, t0 + Duration::from_secs(3), || {
        spawns += 1;
        let (h, _c) = crate::matrix::MatrixHandle::for_test();
        let (_tx, r) = crate::matrix::matrix_event_channel();
        (h, r)
    });
    assert!(
        !second,
        "try_respawn_with must refuse while worker is alive"
    );
    assert_eq!(spawns, 1, "exactly one worker must have been spawned");
}
