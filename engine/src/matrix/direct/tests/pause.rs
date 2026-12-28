//! What is on its way as the page is paused waits for the end of the pause, and then goes once.

use std::sync::atomic::Ordering;
use std::time::Duration;

use super::stage::*;
use crate::matrix::verify::tests::wait_for;
use crate::matrix::{MatrixCmd, MatrixEvent};

/// A forward already in flight when the worker pauses must not send while paused, and must
/// still go out once after `ResumeSync`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a forward does not wait for the end of a pause yet"]
async fn forward_waits_when_paused_mid_flight() {
    let stage = Stage::new("forward-paused", true, true).await;
    let (handle, mut events) = stage.log_in(false).await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    stage.turns.hold_event.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::Forward {
        from_room_id: SRC.to_owned(),
        event_id: SRC_REMOTE.to_owned(),
        to_room_id: ROOM.to_owned(),
    });
    stage
        .until("forward event fetch", || {
            stage
                .server
                .requests()
                .iter()
                .any(|r| r.path.ends_with(&format!("/event/{SRC_REMOTE}")))
        })
        .await;
    stage.pause_sync(&handle).await;
    let from = stage.server.requests().len();
    stage.turns.event_way.add_permits(1);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let sent_while_paused = stage.server.requests()[from..]
        .iter()
        .filter(|r| is_send_to_room(r))
        .count();
    if sent_while_paused != 0 {
        stop(handle, events).await;
        panic!("forward sent while worker was paused ({sent_while_paused} sent)");
    }

    handle.send(MatrixCmd::ResumeSync);
    wait_for(&mut events, "forward succeeded after resume", |e| {
        matches!(e, MatrixEvent::ForwardResult { result: Ok(()), .. })
    })
    .await;
    let sent_after_resume = stage.server.requests()[from..]
        .iter()
        .filter(|r| is_send_to_room(r))
        .count();
    stop(handle, events).await;
    assert_eq!(
        sent_after_resume, 1,
        "forward must send exactly once after resume"
    );
}

/// Ending a poll already waiting for an in-flight vote must not send while paused, and must
/// still go out once after `ResumeSync`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "the end of a poll does not wait for the end of a pause yet"]
async fn end_of_poll_waits_when_paused_mid_flight() {
    let stage = Stage::new("poll-paused", false, false).await;
    let (handle, events) = stage.log_in(true).await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    stage.turns.hold_vote.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::VotePoll {
        room_id: ROOM.to_owned(),
        poll_event_id: POLL.to_owned(),
        answers: vec!["a".to_owned()],
    });
    stage
        .until("in-flight poll vote", || {
            stage.server.requests().iter().any(is_poll_vote_send)
        })
        .await;
    handle.send(MatrixCmd::EndPoll {
        room_id: ROOM.to_owned(),
        poll_event_id: POLL.to_owned(),
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    stage.pause_sync(&handle).await;
    let from = stage.server.requests().len();
    stage.turns.vote_way.add_permits(1);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let sent_while_paused = stage.server.requests()[from..]
        .iter()
        .filter(|r| is_poll_end_send(r))
        .count();
    if sent_while_paused != 0 {
        stop(handle, events).await;
        panic!("end of poll sent while worker was paused ({sent_while_paused} sent)");
    }

    handle.send(MatrixCmd::ResumeSync);
    stage
        .until("poll end sent after resume", || {
            stage.server.requests()[from..].iter().any(is_poll_end_send)
        })
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let sent_after_resume = stage.server.requests()[from..]
        .iter()
        .filter(|r| is_poll_end_send(r))
        .count();
    stop(handle, events).await;
    assert_eq!(
        sent_after_resume, 1,
        "end of poll must send exactly once after resume"
    );
}
