use std::time::Duration;

use super::{WorkerOptions, supervise_spawned_worker};
use crate::matrix::{MatrixEvent, Owed, STOPPED, SecretStoreMode, session};
use crate::rt;

/// The app always has the back-pagination queue, so that search history turned on
/// in the middle of a session fetches; `serve` has neither.
#[test]
fn the_app_always_has_the_queue_and_serve_never() {
    for setting in [true, false] {
        let app = WorkerOptions::app(SecretStoreMode::File, setting);
        assert!(app.back_pagination);
        assert_eq!(app.search_history, setting);
    }
    let agent = WorkerOptions::agent(SecretStoreMode::Keyring);
    assert!(!agent.back_pagination);
    assert!(!agent.search_history);
    assert_eq!(agent.secret_store, SecretStoreMode::Keyring);
}

/// `supervise_spawned_worker` records a crash note, emits `MatrixEvent::WorkerCrashed`,
/// and closes `events` when the worker task panics — and stays silent on clean `Ok(())`.
#[tokio::test]
async fn supervise_spawned_worker_emits_worker_crashed_only_on_panic() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    // 1. Panicking inner task -> record_panic called + WorkerCrashed + channel closes.
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let recorded = Arc::new(AtomicBool::new(false));
    let recorded_flag = Arc::clone(&recorded);
    let worker_events = events_tx.clone();
    let inner = rt::spawn(async move {
        let _hold = worker_events;
        panic!("synthetic worker panic");
    });
    let nowhere = std::env::temp_dir().join("matrix-rat-supervise-no-store");
    supervise_spawned_worker(
        inner,
        events_tx,
        session::until_closed(&nowhere),
        move || {
            recorded_flag.store(true, Ordering::SeqCst);
        },
    )
    .await;
    assert!(recorded.load(Ordering::SeqCst), "panic must be recorded");
    assert!(matches!(
        events_rx.recv().await,
        Some(MatrixEvent::WorkerCrashed)
    ));
    assert!(
        events_rx.recv().await.is_none(),
        "event channel must close right after WorkerCrashed"
    );

    // 2. Clean Ok(()) exit -> record_panic NOT called, NO WorkerCrashed, channel closes.
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let recorded = Arc::new(AtomicBool::new(false));
    let recorded_flag = Arc::clone(&recorded);
    let worker_events = events_tx.clone();
    let inner = rt::spawn(async move {
        let _hold = worker_events;
    });
    supervise_spawned_worker(
        inner,
        events_tx,
        session::until_closed(&nowhere),
        move || {
            recorded_flag.store(true, Ordering::SeqCst);
        },
    )
    .await;
    assert!(
        !recorded.load(Ordering::SeqCst),
        "clean exit must not record a worker panic"
    );
    assert!(
        events_rx.recv().await.is_none(),
        "clean exit must close events without WorkerCrashed"
    );
}

/// The work a crash stops answers what it owed as the runtime drops it, a moment
/// after the unwind: the crash is told only after those answers, as the app reads no
/// answer of this worker after it. Before, a send stopped part-way could answer after
/// the crash was told, and the files and caption that went were given back too.
#[tokio::test]
async fn a_crash_is_told_after_the_answers_of_the_work_it_stopped() {
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let owed = Owed::new(
        events_tx.clone(),
        MatrixEvent::TextNotSent {
            send: 3,
            reason: STOPPED.to_owned(),
        },
    );
    let worker_events = events_tx.clone();
    let inner = rt::spawn(async move {
        let _hold = worker_events;
        panic!("synthetic worker panic");
    });
    // Dropped well after the unwind.
    let late = rt::spawn(async move {
        rt::sleep(Duration::from_millis(300)).await;
        drop(owed);
    });
    supervise_spawned_worker(inner, events_tx, async { true }, || {}).await;
    late.await.unwrap();
    let mut told = Vec::new();
    while let Some(event) = events_rx.recv().await {
        told.push(event);
    }
    assert!(
        matches!(
            told.as_slice(),
            [
                MatrixEvent::TextNotSent { send: 3, .. },
                MatrixEvent::WorkerCrashed
            ]
        ),
        "{told:?}"
    );
}

/// After a crash, the restart is announced only once no file of the crashed
/// session's stores is open any more: what the unwind dropped closes them a moment
/// later, and the next worker opens them again (or sets them aside).
#[tokio::test]
async fn a_crash_is_announced_only_once_the_stores_files_are_closed() {
    /// Tells the test once the panic unwinds the task. That comes after the panic
    /// hook, which can take long to print a backtrace: from then on the supervisor
    /// has the crash in hand, so a window measured from here is not eaten by it.
    struct Unwound(Option<tokio::sync::oneshot::Sender<()>>);
    impl Drop for Unwound {
        fn drop(&mut self) {
            if let Some(told) = self.0.take() {
                let _ = told.send(());
            }
        }
    }

    let store_dir = std::env::temp_dir().join(format!(
        "matrix-rat-supervise-store-open-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&store_dir);
    std::fs::create_dir_all(&store_dir).unwrap();
    // A file of the stores the unwind left open (the blocking threads close it later).
    let open = std::fs::File::create(store_dir.join("matrix-sdk-state.sqlite3")).unwrap();
    if session::store_open_below(store_dir.clone()).await.is_none() {
        eprintln!("skipped: without /proc what is open cannot be told");
        drop(open);
        let _ = std::fs::remove_dir_all(&store_dir);
        return;
    }
    let (unwound_tx, unwound_rx) = tokio::sync::oneshot::channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let worker_events = events_tx.clone();
    let inner = rt::spawn(async move {
        let _hold = worker_events;
        let _unwound = Unwound(Some(unwound_tx));
        panic!("synthetic worker panic");
    });
    let stores = store_dir.clone();
    let supervisor = rt::spawn(supervise_spawned_worker(
        inner,
        events_tx,
        async move { session::until_closed(&stores).await },
        || {},
    ));
    tokio::time::timeout(Duration::from_secs(10), unwound_rx)
        .await
        .expect("the task unwinds")
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(400), events_rx.recv())
            .await
            .is_err(),
        "the crash was announced while a store file was still open"
    );
    drop(open);
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), events_rx.recv()).await,
        Ok(Some(MatrixEvent::WorkerCrashed))
    ));
    supervisor.await.unwrap();
    let _ = std::fs::remove_dir_all(&store_dir);
}

/// A wait for the stores' files that never ends (a look at a folder on a mount that
/// does not answer) holds a crash's announcement for its bound only.
#[tokio::test(start_paused = true)]
async fn a_crash_is_announced_after_the_bound_when_the_stores_never_close() {
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let worker_events = events_tx.clone();
    let inner = rt::spawn(async move {
        let _hold = worker_events;
        panic!("synthetic worker panic");
    });
    // The supervisor has the crash once the task is over.
    let crashed = loop {
        if inner.is_finished() {
            break tokio::time::Instant::now();
        }
        tokio::task::yield_now().await;
    };
    let supervisor = rt::spawn(supervise_spawned_worker(
        inner,
        events_tx,
        std::future::pending(),
        || {},
    ));
    let told = tokio::time::timeout(Duration::from_secs(600), events_rx.recv())
        .await
        .expect("the crash was never announced");
    assert!(matches!(told, Some(MatrixEvent::WorkerCrashed)));
    let waited = crashed.elapsed();
    let bound = session::CLOSE_MOST + Duration::from_secs(1);
    assert!(
        waited >= bound && waited < bound + Duration::from_millis(100),
        "announced after {waited:?}"
    );
    supervisor.await.unwrap();
}
