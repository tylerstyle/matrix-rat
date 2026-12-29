//! For whom something is encrypted: who came and who logged in on a new device while the sync was
//! down is asked for right before it goes out.

use std::sync::atomic::Ordering;
use std::time::Duration;

use super::stage::*;
use crate::matrix::agent::AgentCmd;
use crate::matrix::spaces::fake;
use crate::matrix::verify::tests::wait_for;
use crate::matrix::{MatrixCmd, MatrixEvent, SyncStatus, WorkerOptions};

/// After an outage, forwarding into an encrypted room asks for new devices first.
#[tokio::test(flavor = "multi_thread")]
async fn forward_asks_for_new_devices_after_an_outage() {
    let stage = Stage::new("forward-devices", true, true).await;
    stage.turns.late_lists.store(true, Ordering::SeqCst);
    let (handle, mut events) = stage.log_in(true).await;
    stage.settle_device_queries(&handle).await;
    let from = stage.outage_and_return(&mut events).await;

    handle.send(MatrixCmd::Forward {
        from_room_id: SRC.to_owned(),
        event_id: SRC_TEXT.to_owned(),
        to_room_id: ROOM.to_owned(),
        number: None,
    });
    stage
        .until("forwarded event", || {
            stage.server.requests()[from..]
                .iter()
                .any(is_encrypted_send)
        })
        .await;
    let asked = stage.server.requests();
    let send_pos = asked[from..].iter().position(is_encrypted_send).unwrap();
    let asked_bob = asked[from..from + send_pos].iter().any(is_for_bobs_devices);
    stop(handle, events).await;
    assert!(
        asked_bob,
        "forward sent after an outage without asking for Bob's devices"
    );
}

/// After an outage, ending a poll in an encrypted room asks for new devices first.
#[tokio::test(flavor = "multi_thread")]
async fn end_of_poll_asks_for_new_devices_after_an_outage() {
    let stage = Stage::new("poll-devices", true, true).await;
    stage.turns.late_lists.store(true, Ordering::SeqCst);
    let (handle, mut events) = stage.log_in(true).await;
    stage.settle_device_queries(&handle).await;
    let from = stage.outage_and_return(&mut events).await;

    handle.send(MatrixCmd::EndPoll {
        room_id: ROOM.to_owned(),
        poll_event_id: POLL.to_owned(),
        number: None,
    });
    stage
        .until("poll end event", || {
            stage.server.requests()[from..]
                .iter()
                .any(is_encrypted_send)
        })
        .await;
    let asked = stage.server.requests();
    let send_pos = asked[from..].iter().position(is_encrypted_send).unwrap();
    let asked_bob = asked[from..from + send_pos].iter().any(is_for_bobs_devices);
    stop(handle, events).await;
    assert!(
        asked_bob,
        "end of poll sent after an outage without asking for Bob's devices"
    );
}

/// After an outage, an agent send into an encrypted room asks for new devices first.
#[tokio::test(flavor = "multi_thread")]
async fn agent_send_asks_for_new_devices_after_an_outage() {
    let stage = Stage::new("agent-devices", true, true).await;
    stage.turns.late_lists.store(true, Ordering::SeqCst);
    let (handle, mut events) = stage.log_in(true).await;
    stage.settle_device_queries(&handle).await;
    let from = stage.outage_and_return(&mut events).await;

    handle.send(MatrixCmd::Agent(AgentCmd::Send {
        request: 1,
        room_id: ROOM.to_owned(),
        text: "hello after outage".to_owned(),
        key: None,
    }));
    stage
        .until("agent encrypted event", || {
            stage.server.requests()[from..]
                .iter()
                .any(is_encrypted_send)
        })
        .await;
    let asked = stage.server.requests();
    let send_pos = asked[from..].iter().position(is_encrypted_send).unwrap();
    let asked_bob = asked[from..from + send_pos].iter().any(is_for_bobs_devices);
    stop(handle, events).await;
    assert!(
        asked_bob,
        "agent send went out after an outage without asking for Bob's devices"
    );
}

/// Forwarding a file from a room that is not encrypted into one that is must check members
/// after the download finishes, not only before.
#[tokio::test(flavor = "multi_thread")]
async fn forward_looks_at_members_after_media_download() {
    let stage = Stage::new("forward-after-dl", true, false).await;
    let (handle, mut events) = stage.log_in(true).await;
    stage
        .until("initial member list", || {
            stage.server.requests().iter().any(is_for_room_members)
        })
        .await;
    // Wait past the follow-up sync turn (`Reply::Late`, 300 ms) so the room list is `Running`.
    tokio::time::sleep(Duration::from_millis(600)).await;
    // Verify the room list is live and members are synced before starting the forward.
    let warm_from = stage.server.requests().len();
    handle.send(MatrixCmd::Send {
        send: 1,
        room_id: ROOM.to_owned(),
        message: crate::format::parse("warm"),
        reply_to: None,
    });
    stage
        .until("warm encrypted message", || {
            stage.server.requests()[warm_from..]
                .iter()
                .any(is_encrypted_send)
        })
        .await;
    assert!(
        !stage.server.requests()[warm_from..]
            .iter()
            .any(is_for_room_members),
        "room list was not ready before forward started",
    );

    stage.turns.hold_download.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::Forward {
        from_room_id: SRC.to_owned(),
        event_id: SRC_MEDIA.to_owned(),
        to_room_id: ROOM.to_owned(),
        number: None,
    });
    stage
        .until("media download started", || {
            stage.server.requests().iter().any(is_media_download)
        })
        .await;

    // While the download is held, sync drops and Bob joins on the server unseen by the room list.
    stage.turns.down.store(true, Ordering::SeqCst);
    wait_for(&mut events, "sync failure during download", |e| {
        matches!(e, MatrixEvent::SyncTrouble(_))
    })
    .await;
    stage.turns.came.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(150)).await;

    let from = stage.server.requests().len();
    stage.turns.download_way.add_permits(1);
    stage
        .until("forwarded media event", || {
            stage.server.requests()[from..]
                .iter()
                .any(is_encrypted_send)
        })
        .await;
    let asked = stage.server.requests();
    let send_pos = asked[from..].iter().position(is_encrypted_send).unwrap();
    let looked = asked[from..from + send_pos].iter().any(is_for_room_members);
    stop(handle, events).await;
    assert!(
        looked,
        "forward media did not check room members after download"
    );
}

/// A sync that has no answers any more is as good as one that failed: nobody hears who has a new
/// device. That holds from the moment on in which the app says so, also if the owner of the send queues
/// comes to it later.
#[tokio::test(flavor = "multi_thread")]
async fn agent_send_asks_for_new_devices_while_the_sync_has_no_answers() {
    let stage = Stage::new("agent-silence", true, true).await;
    let options = WorkerOptions {
        sync_patience: Duration::from_secs(1),
        // (Three times as much, and the news of this server alone would keep the owner busy all the time.)
        owner_takes: Duration::from_millis(30),
        ..options()
    };
    let (handle, mut events) = stage.log_in_with(options, true).await;
    stage.settle_device_queries(&handle).await;
    let asks_for_bob = async |request: u64| {
        let from = stage.server.requests().len();
        handle.send(MatrixCmd::Agent(AgentCmd::Send {
            request,
            room_id: ROOM.to_owned(),
            text: "hello".to_owned(),
            key: None,
        }));
        let sent = || {
            let asked = stage.server.requests();
            asked[from..].iter().any(is_encrypted_send)
        };
        stage.until("agent encrypted event", sent).await;
        let asked = stage.server.requests();
        asked[from..].iter().any(is_for_bobs_devices)
    };
    asks_for_bob(1).await;
    assert!(!asks_for_bob(2).await, "asked before each message");
    stage.turns.hold_sync.store(true, Ordering::SeqCst);
    wait_for(&mut events, "no answer", |event| {
        matches!(event, MatrixEvent::Sync(SyncStatus::NoAnswer))
    })
    .await;
    let asked = asks_for_bob(3).await;
    stop(handle, events).await;
    assert!(asked, "sent in a silence without asking for Bob's devices");
}

/// The played server tells once that Bob came, and not while it is down.
#[tokio::test(flavor = "multi_thread")]
async fn the_played_server_keeps_its_news_until_an_outage_is_over() {
    let stage = Stage::new("news", true, false).await;
    let (handle, mut events) = stage.log_in(false).await;
    stage.turns.down.store(true, Ordering::SeqCst);
    wait_for(&mut events, "sync failure", |event| {
        matches!(event, MatrixEvent::SyncTrouble(_))
    })
    .await;
    stage.turns.came.store(true, Ordering::SeqCst);
    let syncs = || {
        let asked = stage.server.requests();
        let sync = |request: &&fake::Request| request.path.ends_with("simplified_msc3575/sync");
        asked.iter().filter(sync).count()
    };
    // (Two loops ask, one of them for the rooms.)
    let from = syncs();
    stage.until("tries in vain", || syncs() >= from + 4).await;
    assert!(
        !stage.turns.told_bob.load(Ordering::SeqCst),
        "told to nobody"
    );
    stage.turns.down.store(false, Ordering::SeqCst);
    let told = || stage.turns.told_bob.load(Ordering::SeqCst);
    stage.until("told", told).await;
    stop(handle, events).await;
}
