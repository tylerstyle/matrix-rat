//! The tests of `shell/terminal/fs_runner.rs`: threads, slots, and folders that do not answer.

use std::sync::{Arc, Barrier};
use std::time::Duration;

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

/// Hung tracking is keyed by mount/folder rather than query kind:
/// - Hanging kind A on `/mnt/dead/a.txt` and resubmitting kind A on `/mnt/dead/b.txt`
///   5 times replies `Hung` immediately with NO extra threads (`in_flight == 1`).
/// - Submitting the SAME kind A on a healthy temp dir still runs and succeeds!
/// - Submitting a DIFFERENT kind B on `/mnt/dead/c.txt` immediately replies `Hung`
///   with NO extra threads, so one dead folder holds at most 1 global slot across all kinds.
#[tokio::test]
async fn hung_folder_blocks_all_kinds_on_dead_mount_while_same_kind_runs_on_healthy_path() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));

    let started = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let s = Arc::clone(&started);
    let r = Arc::clone(&release);
    runner.submit_custom_paths(
        1,
        FsKindKey::UploadComplete,
        vec![PathBuf::from("/mnt/dead/a.txt")],
        move || {
            s.wait();
            r.wait();
            FsReply::failed(1)
        },
    );
    let started_wait = Arc::clone(&started);
    tokio::task::spawn_blocking(move || started_wait.wait())
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(40)).await;

    // 1. Resubmit kind A on `/mnt/dead` 5 times -> all reply `Hung`, 0 new threads!
    for n in 0..5u64 {
        let id = 10 + n;
        runner.submit_custom_paths(
            id,
            FsKindKey::UploadComplete,
            vec![PathBuf::from(format!("/mnt/dead/sub-{n}/file.txt"))],
            move || FsReply::failed(id),
        );
        let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("Hung reply must arrive immediately")
            .expect("channel open");
        assert_eq!(reply.id, id);
        assert!(reply.is_hung(), "expected Hung reply, got {reply:?}");
    }
    assert_eq!(runner.spawned_threads(), 1);
    assert_eq!(runner.in_flight(), 1);

    // 2. Submit SAME kind A on a healthy temp dir -> runs and succeeds!
    let healthy_path = std::env::temp_dir().join("healthy-fs-runner-file.txt");
    runner.submit_custom_paths(200, FsKindKey::UploadComplete, vec![healthy_path], || {
        FsReply::failed(200)
    });
    let healthy_reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("healthy path of same kind must still run while another mount is hung")
        .expect("channel open");
    assert_eq!(healthy_reply.id, 200);
    assert!(!healthy_reply.is_hung() && !healthy_reply.is_busy());
    for _ in 0..50 {
        if runner.in_flight() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(runner.in_flight(), 1);

    // 3. Submit DIFFERENT kind B on `/mnt/dead/c.txt` -> `Hung` immediately, 0 new threads!
    let threads_before_b = runner.spawned_threads();
    runner.submit_custom_paths(
        300,
        FsKindKey::ExportStat,
        vec![PathBuf::from("/mnt/dead/c.txt")],
        || FsReply::failed(300),
    );
    let dead_b = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("different kind on same hung mount must immediately reply Hung")
        .expect("channel open");
    assert_eq!(dead_b.id, 300);
    assert!(dead_b.is_hung(), "expected Hung for kind B on dead mount");
    assert_eq!(
        runner.spawned_threads(),
        threads_before_b,
        "kind B on dead mount must not spawn a thread"
    );
    assert_eq!(
        runner.in_flight(),
        1,
        "dead mount must hold at most 1 global slot across all kinds"
    );

    // Release the hung thread and confirm `/mnt/dead` recovers cleanly.
    let release_wait = Arc::clone(&release);
    tokio::task::spawn_blocking(move || release_wait.wait())
        .await
        .unwrap();
    let final_a = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("released hung thread replies")
        .expect("channel open");
    assert_eq!(final_a.id, 1);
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

/// A multi-path query that checks a healthy folder and then hangs on a dead mount
/// marks ONLY the dead mount hung; a follow-up query targeting the healthy folder
/// alone still runs and succeeds.
#[tokio::test]
async fn multi_path_hang_marks_only_the_hung_folder_not_healthy_siblings() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));

    let healthy = std::env::temp_dir().join("healthy-sibling-file.txt");
    let dead = PathBuf::from("/mnt/dead-multi/file.txt");
    let started = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let s = Arc::clone(&started);
    let r = Arc::clone(&release);
    let h_clone = healthy.clone();
    let d_clone = dead.clone();

    runner.submit_custom_paths_with_touch(
        1,
        FsKindKey::SendAttachmentsCheck,
        vec![healthy.clone(), dead.clone()],
        move |on_touch| {
            on_touch(&h_clone);
            on_touch(&d_clone);
            s.wait();
            r.wait();
            FsReply::failed(1)
        },
    );
    let s_wait = Arc::clone(&started);
    tokio::task::spawn_blocking(move || s_wait.wait())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;

    // Dead path is refused immediately with Hung.
    runner.submit_custom_paths(2, FsKindKey::SendAttachmentsCheck, vec![dead], || {
        FsReply::failed(2)
    });
    let dead_reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(dead_reply.id, 2);
    assert!(dead_reply.is_hung());

    // Healthy sibling folder STILL runs and succeeds (not poisoned by the multi-path hang!).
    runner.submit_custom_paths(3, FsKindKey::SendAttachmentsCheck, vec![healthy], || {
        FsReply::failed(3)
    });
    let ok_reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ok_reply.id, 3);
    assert!(!ok_reply.is_hung() && !ok_reply.is_busy());

    let r_wait = Arc::clone(&release);
    tokio::task::spawn_blocking(move || r_wait.wait())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
}

/// A query for another folder never waits behind a live lane of its kind that does
/// not answer: it gets a lane of its own and answers at once, with no other query
/// needed to move it on.
#[tokio::test]
async fn a_query_for_another_folder_never_waits_behind_a_lane_that_does_not_answer() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    // A lane timeout far beyond the test: nothing is promoted while it runs.
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(30));

    let started = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let s = Arc::clone(&started);
    let r = Arc::clone(&release);
    runner.submit_custom_paths(
        1,
        FsKindKey::UploadComplete,
        vec![PathBuf::from("/mnt/dead-queue/a.txt")],
        move || {
            s.wait();
            r.wait();
            FsReply::failed(1)
        },
    );
    let s_wait = Arc::clone(&started);
    tokio::task::spawn_blocking(move || s_wait.wait())
        .await
        .unwrap();

    let healthy = std::env::temp_dir().join("queued-healthy-file.txt");
    runner.submit_custom_paths(2, FsKindKey::UploadComplete, vec![healthy], || {
        FsReply::failed(2)
    });
    let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("the healthy query answers without waiting for the dead lane")
        .unwrap();
    assert_eq!(reply.id, 2);
    assert!(!reply.is_hung() && !reply.is_busy());
    assert_eq!(runner.spawned_threads(), 2);

    let r_wait = Arc::clone(&release);
    tokio::task::spawn_blocking(move || r_wait.wait())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
}

/// A query waiting behind a lane of the same folder that times out is answered
/// (`Hung`) by `promote_expired` alone, without another query, and no thread is
/// started for it.
#[tokio::test]
async fn a_query_waiting_on_a_lane_that_times_out_is_answered_without_another_query() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));

    let started = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let s = Arc::clone(&started);
    let r = Arc::clone(&release);
    runner.submit_custom_paths(
        1,
        FsKindKey::UploadComplete,
        vec![PathBuf::from("/mnt/dead-wait/a.txt")],
        move || {
            s.wait();
            r.wait();
            FsReply::failed(1)
        },
    );
    let s_wait = Arc::clone(&started);
    tokio::task::spawn_blocking(move || s_wait.wait())
        .await
        .unwrap();
    // Same folder: it waits on that lane.
    runner.submit_custom_paths(
        2,
        FsKindKey::UploadComplete,
        vec![PathBuf::from("/mnt/dead-wait/b.txt")],
        || FsReply::failed(2),
    );
    assert!(rx.try_recv().is_err());

    tokio::time::sleep(Duration::from_millis(40)).await;
    runner.promote_expired();
    let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("the waiting query is answered")
        .unwrap();
    assert_eq!(reply.id, 2);
    assert!(reply.is_hung(), "expected Hung, got {reply:?}");
    assert_eq!(runner.spawned_threads(), 1);

    let r_wait = Arc::clone(&release);
    tokio::task::spawn_blocking(move || r_wait.wait())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
}

/// An older query of a kind, queued behind a lane that times out, is not relaunched
/// once a newer query of its kind has come, even when the newer one is refused: the
/// app no longer waits for it.
#[tokio::test]
async fn a_superseded_query_is_not_relaunched_when_its_successor_is_refused() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));
    // No mount table: the two folders are keyed apart whatever this machine mounts.
    lock_or_recover(&runner.state).mounts_override = Some(Vec::new());

    let started = Arc::new(Barrier::new(2));
    let go = Arc::new(Barrier::new(2));
    let touched = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let (s, g, t, r) = (
        Arc::clone(&started),
        Arc::clone(&go),
        Arc::clone(&touched),
        Arc::clone(&release),
    );
    // Names one folder, hangs in another: the timeout marks only the one touched.
    runner.submit_custom_paths_with_touch(
        1,
        FsKindKey::UploadCommand,
        vec![PathBuf::from("/mnt/alive-sup/a.txt")],
        move |on_touch| {
            s.wait();
            g.wait();
            on_touch(Path::new("/mnt/dead-sup/x.txt"));
            t.wait();
            r.wait();
            FsReply::failed(1)
        },
    );
    let s_wait = Arc::clone(&started);
    tokio::task::spawn_blocking(move || s_wait.wait())
        .await
        .unwrap();
    // Queued while the lane has touched nothing yet; then it hangs elsewhere.
    runner.submit_custom_paths(
        2,
        FsKindKey::UploadCommand,
        vec![PathBuf::from("/mnt/alive-sup/b.txt")],
        || FsReply::failed(2),
    );
    let (g_wait, t_wait) = (Arc::clone(&go), Arc::clone(&touched));
    tokio::task::spawn_blocking(move || {
        g_wait.wait();
        t_wait.wait();
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;

    // The newer query of that kind is refused (its folder is the hung one).
    runner.submit_custom_paths(
        3,
        FsKindKey::UploadCommand,
        vec![PathBuf::from("/mnt/dead-sup/y.txt")],
        || FsReply::failed(3),
    );
    let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.id, 3);
    assert!(reply.is_hung());
    assert!(
        tokio::time::timeout(Duration::from_millis(200), rx.recv())
            .await
            .is_err(),
        "the superseded query 2 must not run"
    );
    assert_eq!(runner.spawned_threads(), 1);

    let r_wait = Arc::clone(&release);
    tokio::task::spawn_blocking(move || r_wait.wait())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
}

/// A query through a link to a folder that then hangs marks the target; retries
/// through the link, of any kind, are refused without a thread, and a file beside
/// the link still runs.
#[cfg(unix)]
#[tokio::test]
async fn retries_through_a_link_to_a_hung_folder_are_refused_without_a_thread() {
    use crate::user_fs::tests::LinkedShare;

    let share = LinkedShare::new("fs-runner-retry");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));
    lock_or_recover(&runner.state).mounts_override = Some(share.mounts());

    let started = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let s = Arc::clone(&started);
    let r = Arc::clone(&release);
    let through_link = share.link.join("movie.mp4");
    let touched = through_link.clone();
    runner.submit_custom_paths_with_touch(
        1,
        FsKindKey::UploadComplete,
        vec![through_link],
        move |on_touch| {
            on_touch(&touched);
            // The walk got through; the read of the dead share hangs.
            s.wait();
            r.wait();
            FsReply::failed(1)
        },
    );
    let s_wait = Arc::clone(&started);
    tokio::task::spawn_blocking(move || s_wait.wait())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;

    let kinds = [
        FsKindKey::UploadComplete,
        FsKindKey::UploadCommand,
        FsKindKey::ExportStat,
        FsKindKey::PastePaths,
    ];
    for (n, kind) in kinds.into_iter().enumerate() {
        let id = 10 + n as u64;
        runner.submit_custom_paths(
            id,
            kind,
            vec![share.link.join(format!("other-{n}.mp4"))],
            move || FsReply::failed(id),
        );
        let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.id, id);
        assert!(
            reply.is_hung(),
            "expected Hung through the link, got {reply:?}"
        );
    }
    assert_eq!(runner.spawned_threads(), 1);

    runner.submit_custom_paths(
        20,
        FsKindKey::UploadComplete,
        vec![share.home.join("docs/report.pdf")],
        || FsReply::failed(20),
    );
    let beside = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(beside.id, 20);
    assert!(!beside.is_hung() && !beside.is_busy());

    let r_wait = Arc::clone(&release);
    tokio::task::spawn_blocking(move || r_wait.wait())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
}

/// A walk that hangs inside a link's target (a dead mount whose cached entries
/// expired) has keyed the target already: the target is refused, the folder holding
/// the link still runs.
#[cfg(unix)]
#[tokio::test]
async fn a_walk_that_hangs_inside_a_links_target_marks_the_target_not_the_links_folder() {
    use crate::user_fs::tests::LinkedShare;

    let share = LinkedShare::new("fs-runner-walk");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));
    let at_hop = Arc::new(Barrier::new(2));
    let resume = Arc::new(Barrier::new(2));
    {
        let mut state = lock_or_recover(&runner.state);
        state.mounts_override = Some(share.mounts());
        state.pause_after_hop = Some((Arc::clone(&at_hop), Arc::clone(&resume)));
    }
    let through_link = share.link.join("deep/movie.mp4");
    let touched = through_link.clone();
    runner.submit_custom_paths_with_touch(
        1,
        FsKindKey::UploadComplete,
        vec![through_link],
        move |on_touch| {
            on_touch(&touched);
            FsReply::failed(1)
        },
    );
    let hop_wait = Arc::clone(&at_hop);
    tokio::task::spawn_blocking(move || hop_wait.wait())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;

    runner.submit_custom_paths(
        2,
        FsKindKey::ExportStat,
        vec![share.home.join("docs/report.pdf")],
        || FsReply::failed(2),
    );
    let beside = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(beside.id, 2);
    assert!(
        !beside.is_hung() && !beside.is_busy(),
        "the folder holding the link is not marked hung"
    );
    runner.submit_custom_paths(
        3,
        FsKindKey::ImportStat,
        vec![share.nas.join("film.mkv")],
        || FsReply::failed(3),
    );
    let target = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(target.id, 3);
    assert!(target.is_hung(), "the link's target is marked hung");

    let resume_wait = Arc::clone(&resume);
    tokio::task::spawn_blocking(move || resume_wait.wait())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
}

/// Tab completion of a name that a link in the listed folder matches follows the
/// link: where it leads is keyed first, so a dead mount behind it marks only itself,
/// never the folder listed (the home folder, as often as not).
#[cfg(unix)]
#[tokio::test]
async fn completing_a_link_to_a_mount_that_does_not_answer_marks_only_the_mount() {
    use crate::user_fs::tests::LinkedShare;

    let share = LinkedShare::new("fs-runner-complete-link");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));
    let at_hop = Arc::new(Barrier::new(2));
    let resume = Arc::new(Barrier::new(2));
    {
        let mut state = lock_or_recover(&runner.state);
        state.mounts_override = Some(share.mounts());
        state.pause_after_hop = Some((Arc::clone(&at_hop), Arc::clone(&resume)));
    }
    // `~/n` and Tab: the home folder is listed, and its link `nas` matches.
    runner.submit(crate::app::FsQuery::upload_complete_for_test(
        1,
        &format!("{}/n", share.home.display()),
    ));
    let hop_wait = Arc::clone(&at_hop);
    let reached = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::task::spawn_blocking(move || hop_wait.wait()),
    )
    .await
    .is_ok();
    if !reached {
        // The waiting thread is let go before the test fails.
        let hop_wait = Arc::clone(&at_hop);
        tokio::task::spawn_blocking(move || hop_wait.wait())
            .await
            .unwrap();
    }
    assert!(
        reached,
        "the link was followed before where it leads was keyed"
    );
    // The lane outlives its bound in the link's target.
    tokio::time::sleep(Duration::from_millis(40)).await;

    runner.submit_custom_paths(
        2,
        FsKindKey::ExportStat,
        vec![share.home.join("docs/report.pdf")],
        || FsReply::failed(2),
    );
    let beside = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(beside.id, 2);
    assert!(
        !beside.is_hung() && !beside.is_busy(),
        "the folder listed is marked hung"
    );
    runner.submit_custom_paths(
        3,
        FsKindKey::ImportStat,
        vec![share.link.join("film.mkv")],
        || FsReply::failed(3),
    );
    let through = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(through.id, 3);
    assert!(through.is_hung(), "the link's target is marked hung");

    let resume_wait = Arc::clone(&resume);
    tokio::task::spawn_blocking(move || resume_wait.wait())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
}

/// Tab in a folder that answers, beside a link into a mount already marked as not
/// answering: the link is listed as a plain name, unfollowed, and the rest completes.
/// Only a look that must go into the mount is refused.
#[cfg(unix)]
#[tokio::test]
async fn completing_beside_a_link_to_a_mount_that_does_not_answer_lists_the_rest() {
    use crate::user_fs::tests::LinkedShare;

    let share = LinkedShare::new("fs-runner-complete-beside");
    std::fs::write(share.home.join("notes.txt"), b"plans").unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));
    let at_hop = Arc::new(Barrier::new(2));
    let resume = Arc::new(Barrier::new(2));
    {
        let mut state = lock_or_recover(&runner.state);
        state.mounts_override = Some(share.mounts());
        state.pause_after_hop = Some((Arc::clone(&at_hop), Arc::clone(&resume)));
    }
    // A look through the link hangs in its target, and outlives its bound.
    let through_link = share.link.join("film.mkv");
    let touched = through_link.clone();
    runner.submit_custom_paths_with_touch(
        1,
        FsKindKey::ImportStat,
        vec![through_link],
        move |on_touch| {
            on_touch(&touched);
            FsReply::failed(1)
        },
    );
    let hop_wait = Arc::clone(&at_hop);
    tokio::task::spawn_blocking(move || hop_wait.wait())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    let _ = lock_or_recover(&runner.state).promote_timed_out_lanes(Instant::now());

    // `~/n` and Tab: the home folder answers; its link `nas` and `notes.txt` match.
    runner.submit(crate::app::FsQuery::upload_complete_for_test(
        2,
        &format!("{}/n", share.home.display()),
    ));
    let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.id, 2);
    assert!(!reply.is_hung(), "the folder that answers is refused");
    assert_eq!(
        reply.completion_options(),
        Some(["nas".to_owned(), "notes.txt".to_owned()].as_slice())
    );

    let resume_wait = Arc::clone(&resume);
    tokio::task::spawn_blocking(move || resume_wait.wait())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
}

/// Once a link's target is marked as not answering, a walk through another link that
/// leads there stops at that link: it answers at once that the folder does not
/// answer, and holds no slot, instead of hanging there too.
#[cfg(unix)]
#[tokio::test]
async fn a_walk_through_another_link_to_a_target_that_does_not_answer_stops_at_the_link() {
    use crate::user_fs::tests::LinkedShare;

    let share = LinkedShare::new("fs-runner-second-link");
    let second_link = share.home.join("films");
    std::os::unix::fs::symlink(&share.nas, &second_link).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_millis(25));
    let at_hop = Arc::new(Barrier::new(2));
    let resume = Arc::new(Barrier::new(2));
    {
        let mut state = lock_or_recover(&runner.state);
        state.mounts_override = Some(share.mounts());
        state.pause_after_hop = Some((Arc::clone(&at_hop), Arc::clone(&resume)));
    }
    // A walk through the first link hangs in its target, and outlives its bound.
    let through_first = share.link.join("deep/movie.mp4");
    let touched = through_first.clone();
    runner.submit_custom_paths_with_touch(
        1,
        FsKindKey::UploadComplete,
        vec![through_first],
        move |on_touch| {
            on_touch(&touched);
            FsReply::failed(1)
        },
    );
    let hop_wait = Arc::clone(&at_hop);
    tokio::task::spawn_blocking(move || hop_wait.wait())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    let _ = lock_or_recover(&runner.state).promote_timed_out_lanes(Instant::now());

    // Through the second link, which no walk has met yet.
    let through_second = second_link.join("other.mkv");
    let touched = through_second.clone();
    runner.submit_custom_paths_with_touch(
        2,
        FsKindKey::ImportStat,
        vec![through_second],
        move |on_touch| {
            on_touch(&touched);
            FsReply::failed(2)
        },
    );
    let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.id, 2);
    assert!(
        reply.is_hung(),
        "the walk went on into the target that does not answer"
    );

    let resume_wait = Arc::clone(&resume);
    tokio::task::spawn_blocking(move || resume_wait.wait())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
}

/// A query never waits behind a lane of its kind that names the same folder but is
/// stuck in another one: the lane's walk went through a link in that folder and
/// hangs in the link's target. The query gets a thread of its own and answers.
#[cfg(unix)]
#[tokio::test]
async fn a_query_never_waits_behind_a_lane_stuck_in_a_links_target() {
    use crate::user_fs::tests::LinkedShare;

    let share = LinkedShare::new("fs-runner-wait-link");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(10));
    let at_hop = Arc::new(Barrier::new(2));
    let resume = Arc::new(Barrier::new(2));
    {
        let mut state = lock_or_recover(&runner.state);
        state.mounts_override = Some(share.mounts());
        state.pause_after_hop = Some((Arc::clone(&at_hop), Arc::clone(&resume)));
    }
    let through_link = share.link.join("film.mkv");
    let touched = through_link.clone();
    runner.submit_custom_paths_with_touch(
        1,
        FsKindKey::UploadComplete,
        vec![through_link],
        move |on_touch| {
            on_touch(&touched);
            FsReply::failed(1)
        },
    );
    let hop_wait = Arc::clone(&at_hop);
    tokio::task::spawn_blocking(move || hop_wait.wait())
        .await
        .unwrap();

    // The same kind, for the folder holding the link.
    runner.submit_custom_paths(
        2,
        FsKindKey::UploadComplete,
        vec![share.home.join("docs")],
        || FsReply::failed(2),
    );
    let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("the query waited behind the lane stuck in the link's target")
        .unwrap();
    assert_eq!(reply.id, 2);
    assert_eq!(runner.spawned_threads(), 2);

    let resume_wait = Arc::clone(&resume);
    tokio::task::spawn_blocking(move || resume_wait.wait())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
}

/// A second query through the link a lane walked into its target, where the lane is
/// stuck, waits on that lane instead of parking a thread of its own on the target:
/// a dead mount behind a link holds one slot, however often Tab is pressed.
#[cfg(unix)]
#[tokio::test]
async fn a_query_through_the_link_a_lane_is_stuck_behind_waits_on_it() {
    use crate::user_fs::tests::LinkedShare;

    let share = LinkedShare::new("fs-runner-same-link");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(10));
    let at_hop = Arc::new(Barrier::new(2));
    let resume = Arc::new(Barrier::new(2));
    {
        let mut state = lock_or_recover(&runner.state);
        state.mounts_override = Some(share.mounts());
        state.pause_after_hop = Some((Arc::clone(&at_hop), Arc::clone(&resume)));
    }
    let through_link = share.link.join("film.mkv");
    let touched = through_link.clone();
    runner.submit_custom_paths_with_touch(
        1,
        FsKindKey::UploadComplete,
        vec![through_link],
        move |on_touch| {
            on_touch(&touched);
            FsReply::failed(1)
        },
    );
    let hop_wait = Arc::clone(&at_hop);
    tokio::task::spawn_blocking(move || hop_wait.wait())
        .await
        .unwrap();

    // The same kind, through the same link.
    runner.submit_custom_paths(
        2,
        FsKindKey::UploadComplete,
        vec![share.link.join("other")],
        || FsReply::failed(2),
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(200), rx.recv())
            .await
            .is_err(),
        "the query through the link took a thread of its own"
    );
    assert_eq!(runner.spawned_threads(), 1);

    // Once the lane goes on, the query runs on its thread.
    let resume_wait = Arc::clone(&resume);
    tokio::task::spawn_blocking(move || resume_wait.wait())
        .await
        .unwrap();
    let mut ids = Vec::new();
    for _ in 0..2 {
        let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        ids.push(reply.id);
    }
    assert_eq!(ids, vec![1, 2]);
    assert_eq!(runner.spawned_threads(), 1);
}

/// The UI reads an avatar's start at the rate the worker asks of the same share when
/// it sends the picture, so a share slow enough to fail the check would fail the send
/// too.
#[test]
fn the_avatar_check_reads_at_the_workers_rate() {
    assert!(
        crate::app::AVATAR_PREPARE_TIMEOUT >= crate::user_fs::ReadBounds::for_avatar().idle_timeout,
        "the check gives up on a share the worker would read"
    );
}

/// An avatar whose file opened but whose start is read slowly outlives its lane: the
/// share answers, so a query for the same folder still runs. A lane that never got
/// its file open marks the folder as before.
#[tokio::test]
async fn a_slow_avatar_read_after_its_file_opened_marks_nothing_hung() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(60));
    // No mounts: each path is keyed by its first two folders, `/mnt/slow-share`.
    lock_or_recover(&runner.state).mounts_override = Some(Vec::new());
    let picture = PathBuf::from("/mnt/slow-share/photos/me.jpg");
    let release = Arc::new(Barrier::new(2));
    let opened = Arc::new(Barrier::new(2));
    {
        let (opened, release) = (Arc::clone(&opened), Arc::clone(&release));
        let file = picture.clone();
        runner.submit_custom_paths_with_open(
            1,
            FsKindKey::AvatarPrepare,
            vec![picture.clone()],
            move |on_open| {
                on_open(&file);
                opened.wait();
                release.wait();
                FsReply::failed(1)
            },
        );
    }
    let opened_wait = Arc::clone(&opened);
    tokio::task::spawn_blocking(move || opened_wait.wait())
        .await
        .unwrap();
    let decoding = rx.recv().await.unwrap();
    assert_eq!(decoding.id, 1);

    // The read outlives its lane.
    let later = Instant::now() + crate::app::AVATAR_PREPARE_TIMEOUT + Duration::from_secs(1);
    let (hung, relaunch) = lock_or_recover(&runner.state).promote_timed_out_lanes(later);
    assert!(hung.is_empty() && relaunch.is_empty());

    runner.submit_custom_paths(
        2,
        FsKindKey::UploadComplete,
        vec![PathBuf::from("/mnt/slow-share/photos/")],
        || FsReply::failed(2),
    );
    let beside = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(beside.id, 2);
    assert!(
        !beside.is_hung(),
        "a share that opened the file is marked as not answering"
    );

    let release_wait = Arc::clone(&release);
    tokio::task::spawn_blocking(move || release_wait.wait())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;

    // Stuck before its file opened (another picture of the folder: the first one's
    // thread may not have let go of it yet): the folder is refused while the thread
    // hangs.
    let release = Arc::new(Barrier::new(2));
    {
        let release = Arc::clone(&release);
        runner.submit_custom_paths(
            3,
            FsKindKey::AvatarPrepare,
            vec![PathBuf::from("/mnt/slow-share/photos/other.jpg")],
            move || {
                release.wait();
                FsReply::failed(3)
            },
        );
    }
    let later = Instant::now() + Duration::from_secs(61);
    let _ = lock_or_recover(&runner.state).promote_timed_out_lanes(later);
    runner.submit_custom_paths(
        4,
        FsKindKey::UploadComplete,
        vec![PathBuf::from("/mnt/slow-share/photos/")],
        || FsReply::failed(4),
    );
    let refused = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(refused.id, 4);
    assert!(refused.is_hung());
    let release_wait = Arc::clone(&release);
    tokio::task::spawn_blocking(move || release_wait.wait())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
}

/// Starts an avatar query for `picture` whose file opens and whose read then waits
/// until the test lets it go; returns once it has opened (its progress note taken).
async fn an_avatar_read_that_opened(
    runner: &FsRunner,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<FsReply>,
    id: u64,
    picture: &Path,
) -> Arc<Barrier> {
    an_avatar_read_of_candidates_that_opened(runner, rx, id, vec![picture.to_path_buf()]).await
}

/// As [`an_avatar_read_that_opened`], for the candidates the avatar field's text
/// brings (`upload::candidate_command_paths`). The text names the file whole: its
/// first candidate opens.
async fn an_avatar_read_of_candidates_that_opened(
    runner: &FsRunner,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<FsReply>,
    id: u64,
    candidates: Vec<PathBuf>,
) -> Arc<Barrier> {
    let file = candidates[0].clone();
    an_avatar_read_of_file_that_opened(runner, rx, id, candidates, file).await
}

/// As [`an_avatar_read_of_candidates_that_opened`], where `file` opens.
async fn an_avatar_read_of_file_that_opened(
    runner: &FsRunner,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<FsReply>,
    id: u64,
    candidates: Vec<PathBuf>,
    file: PathBuf,
) -> Arc<Barrier> {
    let opened = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    {
        let (opened, release) = (Arc::clone(&opened), Arc::clone(&release));
        runner.submit_custom_paths_with_open(
            id,
            FsKindKey::AvatarPrepare,
            candidates,
            move |on_open| {
                on_open(&file);
                opened.wait();
                release.wait();
                FsReply::failed(id)
            },
        );
    }
    tokio::task::spawn_blocking(move || opened.wait())
        .await
        .unwrap();
    assert_eq!(rx.recv().await.unwrap().id, id, "its progress note");
    release
}

/// A query never waits behind a lane whose file opened: it is reading, not stuck in
/// its folder, and may read for longer than the newer query's own bound.
#[tokio::test]
async fn an_avatar_query_never_waits_behind_a_lane_whose_file_opened() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(60));
    lock_or_recover(&runner.state).mounts_override = Some(Vec::new());
    let release = an_avatar_read_that_opened(
        &runner,
        &mut rx,
        1,
        Path::new("/mnt/slow-share/photos/me.jpg"),
    )
    .await;

    // Another picture of the same folder.
    runner.submit_custom_paths(
        2,
        FsKindKey::AvatarPrepare,
        vec![PathBuf::from("/mnt/slow-share/photos/other.jpg")],
        || FsReply::failed(2),
    );
    let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("the query waited behind the lane that reads")
        .unwrap();
    assert_eq!(reply.id, 2);
    assert_eq!(runner.spawned_threads(), 2);

    tokio::task::spawn_blocking(move || release.wait())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
}

/// A picture whose read is under way is the same file whether its spaced path is
/// written with quotes or without, though the two bring different candidates: a retry
/// written the other way is told that it is still being read, and no second thread
/// reads it.
#[tokio::test]
async fn a_picture_written_another_way_is_not_read_a_second_time() {
    let unquoted = crate::upload::candidate_command_paths("/mnt/slow-share/My Photos/a.jpg");
    let quoted = crate::upload::candidate_command_paths("\"/mnt/slow-share/My Photos/a.jpg\"");
    assert_ne!(unquoted, quoted);
    for (read, retry) in [(&unquoted, &quoted), (&quoted, &unquoted)] {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(60));
        lock_or_recover(&runner.state).mounts_override = Some(Vec::new());
        let release =
            an_avatar_read_of_candidates_that_opened(&runner, &mut rx, 1, read.clone()).await;

        runner.submit_custom_paths(2, FsKindKey::AvatarPrepare, retry.clone(), || {
            FsReply::failed(2)
        });
        let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.id, 2);
        assert!(reply.is_still_reading(), "the file is read a second time");
        assert_eq!(runner.spawned_threads(), 1);

        tokio::task::spawn_blocking(move || release.wait())
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    }
}

/// A picture named by a relative path with a space, unquoted, is opened whole: a
/// retry of the same text while its read hangs, past the read's bound, is told that
/// it is still being read, and no second thread reads it.
#[tokio::test]
async fn a_relative_spaced_picture_retried_while_its_read_hangs_is_not_read_again() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(60));
    lock_or_recover(&runner.state).mounts_override = Some(Vec::new());
    let text = "Pictures/My photo.jpg";
    // Not starting with a quote, the text is opened whole (`command_files_with_hook`).
    let file = PathBuf::from(text);
    let release = an_avatar_read_of_file_that_opened(
        &runner,
        &mut rx,
        1,
        crate::upload::candidate_command_paths(text),
        file,
    )
    .await;
    let later = Instant::now() + crate::app::AVATAR_PREPARE_TIMEOUT + Duration::from_secs(1);
    let _ = lock_or_recover(&runner.state).promote_timed_out_lanes(later);

    runner.submit_custom_paths(
        2,
        FsKindKey::AvatarPrepare,
        crate::upload::candidate_command_paths(text),
        || FsReply::failed(2),
    );
    let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.id, 2);
    assert!(reply.is_still_reading(), "the file is read a second time");
    assert_eq!(runner.spawned_threads(), 1);

    tokio::task::spawn_blocking(move || release.wait())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
}

/// Two pictures of a folder whose name has a space share a word of their paths: the
/// one is not refused as "still reading" while the other is read.
#[tokio::test]
async fn a_picture_is_not_refused_for_another_whose_path_shares_a_word() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(60));
    lock_or_recover(&runner.state).mounts_override = Some(Vec::new());
    let first = crate::upload::candidate_command_paths("/mnt/slow-share/My Photos/a.jpg");
    let second = crate::upload::candidate_command_paths("/mnt/slow-share/My Photos/b.jpg");
    assert!(
        first.iter().any(|path| second.contains(path)),
        "the two share a candidate, as the field's unquoted text brings them"
    );
    let release = an_avatar_read_of_candidates_that_opened(&runner, &mut rx, 1, first).await;

    runner.submit_custom_paths(2, FsKindKey::AvatarPrepare, second, || FsReply::failed(2));
    let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.id, 2);
    assert!(
        !reply.is_still_reading(),
        "the other picture is refused as being read"
    );
    assert_eq!(runner.spawned_threads(), 2);

    tokio::task::spawn_blocking(move || release.wait())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
}

/// A file whose read runs on after it opened is not read a second time beside it,
/// while the lane runs or after it outlived its bound: a file whose read hangs holds
/// one slot, however often it is tried again.
#[tokio::test]
async fn a_file_whose_read_runs_on_is_not_read_a_second_time() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(60));
    lock_or_recover(&runner.state).mounts_override = Some(Vec::new());
    let picture = PathBuf::from("/mnt/slow-share/photos/me.jpg");
    let release = an_avatar_read_that_opened(&runner, &mut rx, 1, &picture).await;

    for (id, outlived) in [(2, false), (3, true)] {
        if outlived {
            let later =
                Instant::now() + crate::app::AVATAR_PREPARE_TIMEOUT + Duration::from_secs(1);
            let _ = lock_or_recover(&runner.state).promote_timed_out_lanes(later);
        }
        runner.submit_custom_paths(
            id,
            FsKindKey::AvatarPrepare,
            vec![picture.clone()],
            move || FsReply::failed(id),
        );
        let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.id, id);
        assert!(
            reply.is_still_reading(),
            "the file is read a second time (after its lane outlived its bound: {outlived})"
        );
        assert_eq!(runner.spawned_threads(), 1);
    }

    tokio::task::spawn_blocking(move || release.wait())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
}

/// A query queued behind a lane before the lane's file opened, for that same file, is
/// not read again on a thread of its own: once the file opens it is told that the
/// file is still being read, and nothing is left to relaunch when the lane outlives
/// its bound reading it.
#[tokio::test]
async fn a_query_queued_for_the_file_a_lane_then_reads_on_is_not_relaunched() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(60));
    lock_or_recover(&runner.state).mounts_override = Some(Vec::new());
    let picture = PathBuf::from("/mnt/slow-share/photos/me.jpg");
    let (started, go, release) = a_lane_that_opens_when_told(&runner, 1, picture.clone());
    tokio::task::spawn_blocking(move || started.wait())
        .await
        .unwrap();
    // Queued behind the lane, whose file has not opened yet.
    runner.submit_custom_paths(2, FsKindKey::AvatarPrepare, vec![picture.clone()], || {
        FsReply::failed(2)
    });
    tokio::task::spawn_blocking(move || go.wait())
        .await
        .unwrap();
    assert_eq!(rx.recv().await.unwrap().id, 1, "its progress note");
    let told = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("the queued query waits behind the read")
        .unwrap();
    assert_eq!(told.id, 2);
    assert!(told.is_still_reading());
    assert_eq!(runner.spawned_threads(), 1);

    let later = Instant::now() + crate::app::AVATAR_PREPARE_TIMEOUT + Duration::from_secs(1);
    let (refused, relaunch) = lock_or_recover(&runner.state).promote_timed_out_lanes(later);
    assert!(
        relaunch.is_empty(),
        "the queued query is read a second time"
    );
    assert!(refused.is_empty(), "the queued query is answered twice");

    tokio::task::spawn_blocking(move || release.wait())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
}

/// A query for another file, queued behind a lane before the lane's file opened, gets
/// a lane of its own once it opens: the lane reads for as long as its file takes,
/// which may outlast the query's own bound.
#[tokio::test]
async fn a_query_queued_behind_a_lane_before_its_file_opened_gets_a_lane_when_it_opens() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = FsRunner::with_cap_and_timeout(tx, MAX_IN_FLIGHT, Duration::from_secs(60));
    lock_or_recover(&runner.state).mounts_override = Some(Vec::new());
    let (started, go, release) =
        a_lane_that_opens_when_told(&runner, 1, PathBuf::from("/mnt/slow-share/photos/me.jpg"));
    tokio::task::spawn_blocking(move || started.wait())
        .await
        .unwrap();
    // Another picture of the same folder, queued behind the lane before it opened.
    runner.submit_custom_paths(
        2,
        FsKindKey::AvatarPrepare,
        vec![PathBuf::from("/mnt/slow-share/photos/other.jpg")],
        || FsReply::failed(2),
    );
    assert_eq!(runner.spawned_threads(), 1, "it waits behind the lane");
    tokio::task::spawn_blocking(move || go.wait())
        .await
        .unwrap();
    assert_eq!(rx.recv().await.unwrap().id, 1, "its progress note");
    let reply = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("the query still waits behind the lane that reads")
        .unwrap();
    assert_eq!(reply.id, 2);
    assert!(!reply.is_still_reading());
    assert_eq!(runner.spawned_threads(), 2);

    tokio::task::spawn_blocking(move || release.wait())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
}

/// Starts an avatar query for `picture` that waits at its start until the test has
/// seen it start (the first barrier), opens its file when told (the second), and
/// reads until let go (the third).
fn a_lane_that_opens_when_told(
    runner: &FsRunner,
    id: u64,
    picture: PathBuf,
) -> (Arc<Barrier>, Arc<Barrier>, Arc<Barrier>) {
    let started = Arc::new(Barrier::new(2));
    let go = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    {
        let (started, go, release) = (Arc::clone(&started), Arc::clone(&go), Arc::clone(&release));
        let file = picture.clone();
        runner.submit_custom_paths_with_open(
            id,
            FsKindKey::AvatarPrepare,
            vec![picture],
            move |on_open| {
                started.wait();
                go.wait();
                on_open(&file);
                release.wait();
                FsReply::failed(id)
            },
        );
    }
    (started, go, release)
}
