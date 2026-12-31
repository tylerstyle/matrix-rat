//! The check of a picture's file, which may go on for long after the file opened: it marks nothing
//! as hanging, and the same file is not read twice.

use std::sync::Barrier;

use super::super::*;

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
