//! Links into a share that does not answer: the share is what counts as hanging, not the folder of
//! the link, and nobody walks into it a second time.

use std::sync::Barrier;

use super::super::*;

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
