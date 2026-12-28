//! What is on its way as the write fence goes up is given up at once, and nothing of it is sent
//! later either.

use std::sync::atomic::Ordering;
use std::time::Duration;

use super::stage::*;
use crate::matrix::agent::{AgentCmd, AgentEvent};
use crate::matrix::fence::Unfenced;
use crate::matrix::{MatrixCmd, MatrixEvent};

fn is_unsure_wording(why: &str) -> bool {
    let lower = why.to_lowercase();
    lower.contains("not known") || lower.contains("may or may not")
}

/// An agent upload already uploading when the write fence goes up must give up at once
/// (answering as unsure before the upload finishes) and send no room event even after the
/// fence comes down.
#[tokio::test(flavor = "multi_thread")]
async fn agent_upload_held_when_fenced_sends_nothing() {
    let stage = Stage::new("agent-upload-fence", true, true).await;
    let (handle, mut events) = stage.log_in(false).await;
    stage.turns.hold_upload.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::Agent(AgentCmd::Upload {
        request: 1,
        room_id: ROOM.to_owned(),
        file: upload_file("note.txt"),
    }));
    stage
        .until("agent media upload started", || {
            stage.server.requests().iter().any(is_media_upload)
        })
        .await;

    handle.arm_write_fence();
    // Wait briefly for the immediate fenced refusal while the upload is still held open.
    let early_answer = tokio::time::timeout(Duration::from_millis(800), async {
        while let Some(ev) = events.recv().await {
            if let MatrixEvent::Agent(AgentEvent::Sent { request: 1, result }) = ev {
                return Some(result);
            }
        }
        None
    })
    .await
    .ok()
    .flatten();

    let from = stage.server.requests().len();
    stage.turns.upload_way.add_permits(1);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let sent_while_fenced = stage.server.requests()[from..]
        .iter()
        .filter(|r| is_send_to_room(r))
        .count();
    handle.disarm_write_fence();
    tokio::time::sleep(Duration::from_millis(600)).await;
    let sent_after_disarm = stage.server.requests()[from..]
        .iter()
        .filter(|r| is_send_to_room(r))
        .count();
    stop(handle, events).await;
    assert_eq!(
        sent_while_fenced, 0,
        "agent upload sent room event after write fence was armed"
    );
    assert_eq!(
        sent_after_disarm, 0,
        "agent upload sent room event after write fence was disarmed"
    );
    let why = early_answer
        .expect("agent upload did not answer when the write fence went up")
        .expect_err("fenced agent upload must not succeed");
    assert!(
        is_unsure_wording(&why),
        "fenced agent upload answer must say it is not known whether it went, got: {why}"
    );
}

/// Forwarding a file from a room that is not encrypted into one that is, already uploading
/// when the write fence goes up, must give up at once and send no room event even after the
/// fence comes down.
#[tokio::test(flavor = "multi_thread")]
async fn forward_upload_held_when_fenced_sends_nothing() {
    let stage = Stage::new("forward-upload-fence", true, true).await;
    let (handle, mut events) = stage.log_in(false).await;
    stage.turns.hold_upload.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::Forward {
        from_room_id: SRC.to_owned(),
        event_id: SRC_MEDIA.to_owned(),
        to_room_id: ROOM.to_owned(),
        number: None,
    });
    stage
        .until("forward media upload started", || {
            stage.server.requests().iter().any(is_media_upload)
        })
        .await;

    handle.arm_write_fence();
    let early_answer = tokio::time::timeout(Duration::from_millis(800), async {
        while let Some(ev) = events.recv().await {
            if let MatrixEvent::ForwardResult { result, .. } = ev {
                return Some(result);
            }
        }
        None
    })
    .await
    .ok()
    .flatten();

    let from = stage.server.requests().len();
    stage.turns.upload_way.add_permits(1);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let sent_while_fenced = stage.server.requests()[from..]
        .iter()
        .filter(|r| is_send_to_room(r))
        .count();
    handle.disarm_write_fence();
    tokio::time::sleep(Duration::from_millis(600)).await;
    let sent_after_disarm = stage.server.requests()[from..]
        .iter()
        .filter(|r| is_send_to_room(r))
        .count();
    stop(handle, events).await;
    assert_eq!(
        sent_while_fenced, 0,
        "forward upload sent room event after write fence was armed"
    );
    assert_eq!(
        sent_after_disarm, 0,
        "forward upload sent room event after write fence was disarmed"
    );
    let why = early_answer
        .expect("forward upload did not answer when the write fence went up")
        .expect_err("fenced forward upload must not succeed");
    assert!(
        is_unsure_wording(&why),
        "fenced forward upload answer must say it is not known whether it went, got: {why}"
    );
}

/// The page that has its place is told by the fence only: also where the worker is abandoned by
/// something else than the handle.
#[tokio::test(flavor = "multi_thread")]
async fn an_abandoned_worker_puts_up_the_fence() {
    let stage = Stage::new("abandoned", false, false).await;
    let (handle, mut events) = stage.log_in(false).await;
    let fence = Unfenced::of(&handle.fence_is_up);
    handle.send(MatrixCmd::Abandon);
    let up = tokio::time::timeout(Duration::from_secs(10), fence.goes_up()).await;
    assert!(up.is_ok(), "nobody was told");
    assert!(handle.is_write_fenced());
    while events.recv().await.is_some() {}
}
