//! A folder that does not answer: what is refused because of it, and what goes on beside it.

use std::sync::Barrier;

use super::super::*;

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
