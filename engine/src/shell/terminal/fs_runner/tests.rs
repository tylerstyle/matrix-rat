//! The runner's threads and slots: how many there are, what a panic leaves behind, which questions
//! wait.

mod folders;
mod links;
mod pictures;

use std::sync::Barrier;

use super::*;

/// 50 rapid Tab completions on a hung lane coalesce onto 1 OS thread; blocking all
/// `MAX_IN_FLIGHT` detached FS lanes returns `FsReply::busy` for additional healthy
/// lanes without spawning a 5th OS thread, AND Tokio's `spawn_blocking` pool stays
/// completely unblocked.
#[tokio::test]
async fn hung_fs_queries_stay_bounded_off_tokio_pool_and_coalesce() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap(tx, MAX_IN_FLIGHT);

    let started = Arc::new(Barrier::new(MAX_IN_FLIGHT + 1));
    let release = Arc::new(Barrier::new(MAX_IN_FLIGHT + 1));

    let blocked_kinds = [
        FsKindKey::UploadComplete,
        FsKindKey::UploadCommand,
        FsKindKey::ExportStat,
        FsKindKey::ImportStat,
    ];
    for (idx, kind) in blocked_kinds.into_iter().enumerate() {
        let s = Arc::clone(&started);
        let r = Arc::clone(&release);
        let id = (idx + 1) as u64;
        runner.submit_custom(id, kind, move || {
            s.wait();
            r.wait();
            FsReply::failed(id)
        });
    }

    // Wait until all 4 detached FS threads are parked on `release`.
    let started_wait = Arc::clone(&started);
    tokio::task::spawn_blocking(move || started_wait.wait())
        .await
        .unwrap();
    assert_eq!(runner.in_flight(), MAX_IN_FLIGHT);
    assert_eq!(runner.spawned_threads(), MAX_IN_FLIGHT);

    // Fire 50 rapid Tab completions on the already-blocked UploadComplete lane:
    // all 50 coalesce into `queued_latest` with ZERO additional OS threads spawned.
    for n in 0..50u64 {
        let id = 100 + n;
        runner.submit_custom(id, FsKindKey::UploadComplete, move || FsReply::failed(id));
    }
    assert_eq!(
        runner.spawned_threads(),
        MAX_IN_FLIGHT,
        "50 rapid Tabs on a hung lane must never spawn extra OS threads"
    );

    // A 5th distinct healthy kind while all 4 global slots are parked gets `Busy`.
    runner.submit_custom(999, FsKindKey::DefaultExportPath, || FsReply::failed(999));
    assert_eq!(runner.spawned_threads(), MAX_IN_FLIGHT);
    let busy_reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("Busy reply must arrive immediately")
        .expect("channel open");
    assert_eq!(busy_reply.id, 999);
    assert!(
        busy_reply.is_busy(),
        "expected Busy reply, got {busy_reply:?}"
    );

    // Canary: Tokio's blocking pool stays completely healthy while all 4 FS threads hang.
    let canary = tokio::time::timeout(
        Duration::from_secs(1),
        tokio::task::spawn_blocking(|| 42usize),
    )
    .await
    .expect("Tokio spawn_blocking canary must not be starved by hung FS queries")
    .unwrap();
    assert_eq!(canary, 42);

    let release_wait = Arc::clone(&release);
    tokio::task::spawn_blocking(move || release_wait.wait())
        .await
        .unwrap();

    let mut seen = Vec::new();
    for _ in 0..(MAX_IN_FLIGHT + 1) {
        let reply = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("released threads must reply")
            .expect("channel open");
        seen.push(reply.id);
    }
    assert!(
        seen.contains(&149),
        "only the latest coalesced Tab (149) should run after release, got {seen:?}"
    );
    assert!(
        !seen.contains(&100),
        "superseded queued Tab (100) must have been coalesced away, got {seen:?}"
    );
    for _ in 0..50 {
        if runner.in_flight() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(runner.in_flight(), 0);
    assert_eq!(runner.spawned_threads(), MAX_IN_FLIGHT);
}

/// Queries run on threads of their own, never on Tokio's blocking pool: one starts and
/// answers from a thread with no Tokio runtime at all, which `spawn_blocking` (or any
/// runtime handle) could not do. Queries that hang can then never use up the pool the
/// rest of the app's blocking work runs on.
#[test]
fn a_query_runs_on_a_thread_of_its_own_without_any_tokio_runtime() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap(tx, MAX_IN_FLIGHT);
    let started = Arc::new(Barrier::new(2));
    let in_query = Arc::clone(&started);
    let submitted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        runner.submit_custom(7, FsKindKey::ExportStat, move || {
            in_query.wait();
            FsReply::failed(7)
        });
    }));
    assert!(
        submitted.is_ok(),
        "a query must start without a Tokio runtime"
    );
    started.wait();
    let mut answered = None;
    for _ in 0..200 {
        if let Ok(reply) = rx.try_recv() {
            answered = Some(reply.id);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(answered, Some(7));
    assert_eq!(runner.spawned_threads(), 1);
}

/// A panicking query inside `FsRunner` delivers `FsReply::failed(id)` and frees its slot.
#[tokio::test]
async fn panicking_fs_query_sends_failed_reply_and_releases_slot() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap(tx, 2);

    runner.submit_custom(77, FsKindKey::UploadComplete, || {
        panic!("synthetic fs panic");
    });
    let reply = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("panic fallback must arrive")
        .expect("channel open");
    assert_eq!(reply.id, 77);
    assert!(!reply.is_busy());
    for _ in 0..50 {
        if runner.in_flight() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(runner.in_flight(), 0);
}

/// A same-kind query submitted in the exact window between a worker thread's loop
/// `break` and `SlotGuard::drop` is never dropped, and `in_flight` is already freed
/// before `break` so another kind at cap never sees a spurious `Busy`.
#[tokio::test]
async fn same_kind_submit_during_lane_exit_is_never_dropped_and_frees_slot_atomically() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap(tx, 1);

    let at_break = Arc::new(Barrier::new(2));
    let resume_drop = Arc::new(Barrier::new(2));
    lock_or_recover(&runner.state).pause_before_slot_drop =
        Some((Arc::clone(&at_break), Arc::clone(&resume_drop)));

    runner.submit_custom(1, FsKindKey::UploadComplete, || FsReply::failed(1));
    let first = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("first job replies")
        .expect("channel open");
    assert_eq!(first.id, 1);

    // Park the exiting worker thread right between `break` and `SlotGuard::drop`.
    let at_break_wait = Arc::clone(&at_break);
    tokio::task::spawn_blocking(move || at_break_wait.wait())
        .await
        .unwrap();

    // Even with max_in_flight == 1 while thread 1 is paused before Drop, `in_flight`
    // is already 0 so another kind succeeds immediately without spurious `Busy`!
    assert_eq!(runner.in_flight(), 0);
    runner.submit_custom(2, FsKindKey::ExportStat, || FsReply::failed(2));
    let resume_wait = Arc::clone(&resume_drop);
    tokio::task::spawn_blocking(move || resume_wait.wait())
        .await
        .unwrap();

    let second = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("job 2 submitted during lane exit must succeed without Busy or drop")
        .expect("channel open");
    assert_eq!(second.id, 2);
    assert!(!second.is_busy() && !second.is_hung());
}
