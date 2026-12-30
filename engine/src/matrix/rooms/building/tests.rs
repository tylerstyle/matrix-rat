use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::matrix::rooms::tests::{fake_client_with_cache, timelines_of};

/// A panic in one of several actions that wait for a room to open is told, and the others go
/// on.
#[tokio::test]
async fn an_action_that_waited_for_a_room_and_panics_is_told_and_stops_no_other() {
    use crate::matrix::left::{LeftRooms, testing::Server};
    use crate::matrix::{MatrixCmd, MatrixEvent};

    let server = Server {
        joined: vec!["!parked:localhost"],
        ..Server::default()
    };
    let (mut timelines, mut events) = timelines_of(server.client().await, &LeftRooms::default());
    let opens = MatrixCmd::OpenRoom {
        room_id: "!parked:localhost".to_owned(),
        generation: 1,
    };
    timelines.handle_in_session(opens).await;
    timelines
        .with_timeline("!parked:localhost", "Could not vote", |_| async {
            panic!("synthetic parked action panic")
        })
        .await;
    let second_ran = Arc::new(AtomicBool::new(false));
    let ran = Arc::clone(&second_ran);
    timelines
        .with_timeline("!parked:localhost", "Could not vote", |_| async move {
            ran.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await;
    timelines.settle_open().await;
    while timelines.actions.join_next().await.is_some() {}

    assert!(second_ran.load(Ordering::SeqCst));
    let mut told = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let MatrixEvent::ActionFailed(why) = event {
            told.push(why);
        }
    }
    assert_eq!(told, ["Could not vote: unexpected error"]);
}

/// A message whose room's timeline cannot be built is answered as not sent, once,
/// with the reason the build gave, so that the toast says why. Before, a toast said
/// why, and then the dropped work answered that the connection stopped.
#[tokio::test]
async fn a_message_whose_timeline_cannot_be_built_is_not_sent_for_the_real_reason() {
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};

    let server = fake::Server::answering(
        serde_json::json!({ "join": { "!a:localhost": fake::joined(false, vec![]) } }),
        Box::new(|_| None),
    )
    .await;
    let client = fake::client(&server).await;
    let (mut timelines, mut events) =
        timelines_of(client, &crate::matrix::left::LeftRooms::default());
    timelines
        .handle(MatrixCmd::Send {
            send: 4,
            room_id: "!a:localhost".to_owned(),
            message: crate::format::parse("hello"),
            reply_to: None,
        })
        .await;
    // Its timeline is being built: the build fails.
    assert!(timelines.pending_builds.contains_key("!a:localhost"));
    timelines
        .on_opened(crate::matrix::rooms::OpenedTimeline::CachedFailed {
            key: "!a:localhost".to_owned(),
            error: anyhow::anyhow!("the stand-in build failed"),
        })
        .await;

    timelines.lanes.empty().await;
    let mut answers = Vec::new();
    while let Ok(answer) = events.try_recv() {
        answers.push(answer);
    }
    match answers.as_slice() {
        [MatrixEvent::TextNotSent { send: 4, reason }] => {
            assert_eq!(reason, "Could not send: the stand-in build failed");
        }
        other => panic!("{other:?}"),
    }
}

/// What is sent while its room opens waits for the one build under way, goes out in the
/// order it was sent in, and all of it through the timeline that was built.
#[tokio::test]
async fn what_is_sent_while_a_room_opens_waits_for_that_one_timeline_in_order() {
    use std::sync::{Arc, Mutex};

    use crate::matrix::lanes::{Answer, Turn};
    use crate::matrix::left::{LeftRooms, testing::Server};
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use crate::rt;
    use matrix_sdk::ruma::room_id;

    let room = room_id!("!fifo:localhost");
    let client = Server {
        joined: vec![room.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let left = LeftRooms::default();
    let (mut timelines, _events) = timelines_of(client, &left);

    // Start a cache-miss OpenRoom so `room_opener` is in flight.
    timelines
        .handle_in_session(MatrixCmd::OpenRoom {
            room_id: room.to_string(),
            generation: 1,
        })
        .await;
    assert!(timelines.room_opener.is_some());

    // The first takes a while, the second none.
    let went = Arc::new(Mutex::new(Vec::<(u8, usize)>::new()));
    for (n, takes) in [(1, 20), (2, 0)] {
        let answer = Answer::new(timelines.events.clone(), move |_| {
            MatrixEvent::TextUnsure(n.into())
        });
        let went = Arc::clone(&went);
        let work = move |mut turn: Turn, timeline, answer: Answer| async move {
            turn.ready(rt::sleep(Duration::from_millis(takes))).await;
            went.lock()
                .unwrap()
                .push((n, Arc::as_ptr(&timeline) as usize));
            answer.give(MatrixEvent::TextQueued(n.into()));
        };
        timelines.in_lane(room.as_str(), answer, work);
    }

    let pending = timelines
        .pending_builds
        .get(room.as_str())
        .expect("they wait for the room that opens");
    assert_eq!(pending.actions.len(), 2);
    assert!(
        pending.standalone_task.is_none(),
        "must reuse PendingOpenRoom build instead of spawning a second build"
    );

    timelines.settle_open().await;
    timelines.lanes.empty().await;

    let went = went.lock().unwrap();
    let order: Vec<u8> = went.iter().map(|(n, _)| *n).collect();
    assert_eq!(order, [1, 2]);
    assert_eq!(went[0].1, went[1].1, "both through the timeline built");
}

/// Every timeline built for a room gets its own internal id prefix, so item ids from
/// two timelines (such as a live timeline and a jump slice) never collide.
#[tokio::test(flavor = "multi_thread")]
async fn each_built_timeline_gets_its_own_item_id_prefix() {
    use std::collections::HashSet;

    use crate::matrix::spaces::fake;
    use serde_json::json;

    let room_id = "!r:localhost";
    let mut joined = fake::joined(false, vec![]);
    joined["timeline"]["events"] = json!([{
        "type": "m.room.message",
        "room_id": room_id,
        "event_id": "$m1:localhost",
        "sender": fake::ME,
        "origin_server_ts": 1_000,
        "content": { "msgtype": "m.text", "body": "hello" }
    }]);
    let server = fake::Server::start(json!({ "join": { room_id: joined } })).await;
    let client = fake_client_with_cache(&server.url).await;
    let parsed = <&matrix_sdk::ruma::RoomId>::try_from(room_id).unwrap();
    let room = client.get_room(parsed).expect("synced room");

    let first = crate::matrix::rooms::room_timeline(&crate::matrix::direct::Door::default(), &room)
        .await
        .unwrap();
    let second =
        crate::matrix::rooms::room_timeline(&crate::matrix::direct::Door::default(), &room)
            .await
            .unwrap();
    let first_ids: HashSet<String> = first
        .items()
        .await
        .iter()
        .map(|item| item.unique_id().0.clone())
        .collect();
    let second_ids: HashSet<String> = second
        .items()
        .await
        .iter()
        .map(|item| item.unique_id().0.clone())
        .collect();

    assert!(!first_ids.is_empty());
    assert!(!second_ids.is_empty());
    assert!(first_ids.iter().all(|id| id.starts_with('t')));
    assert!(second_ids.iter().all(|id| id.starts_with('t')));
    assert!(
        first_ids.is_disjoint(&second_ids),
        "ids collided across timelines: {first_ids:?} vs {second_ids:?}"
    );
    drop(server);
}

#[tokio::test]
async fn a_big_file_behind_the_write_fence_says_that_another_tab_is_in_use() {
    use crate::files::PickedFile;
    use crate::matrix::direct::Door;
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{BigUploadCmd, BigUploadState, MatrixCmd, MatrixEvent};

    let rooms = serde_json::json!({ "join": { "!r:localhost": fake::joined(false, vec![]) } });
    let server = fake::Server::start(rooms).await;
    let client = fake_client_with_cache(&server.url).await;
    let (timelines, mut events) = timelines_of(client, &LeftRooms::default());
    let fence = tokio::sync::watch::Sender::new(true);
    let mut timelines = timelines.with_door(Door::behind(&fence));
    let start = MatrixCmd::BigUpload(BigUploadCmd::Start {
        metadata: crate::picture_metadata::Metadata::Keep,
        upload: 1,
        attempt: 1,
        room_id: "!r:localhost".to_owned(),
        file: PickedFile::from_bytes("one.pdf", "application/pdf", vec![7; 1000]),
        caption: None,
        reply_to: None,
    });
    timelines.handle_in_session(start).await;
    let why = async {
        loop {
            if let Some(MatrixEvent::BigUpload(update)) = events.recv().await
                && let BigUploadState::Failed(why) = update.state
            {
                return why;
            }
        }
    };
    let why = tokio::time::timeout(Duration::from_secs(20), why).await;
    let another = "could not open the room's messages: another tab is in use";
    assert_eq!(why.expect("nothing is said"), another);
}

/// Every timeline waits for the end of the write fence, of a room whose encryption is known as of one
/// that is not. The worker's loop does not: the end of the session, say, has to get through to it. A
/// room that is opened waits beside it, and opens by itself if this page goes on after all.
#[tokio::test]
async fn the_loop_of_the_worker_waits_for_no_timeline_behind_the_write_fence() {
    use crate::matrix::MatrixCmd;
    use crate::matrix::direct::Door;
    use crate::matrix::left::LeftRooms;
    use crate::matrix::rooms::tests::timeline_where;
    use crate::matrix::spaces::fake;

    const LIMIT: Duration = Duration::from_secs(20);
    for is_known in [false, true] {
        let algorithm = serde_json::json!({ "algorithm": "m.megolm.v1.aes-sha2" });
        let encryption = is_known.then(|| fake::state("m.room.encryption", "", algorithm));
        let room = fake::joined(false, Vec::from_iter(encryption));
        let rooms = serde_json::json!({ "join": { "!r:localhost": room } });
        let server = fake::Server::start(rooms).await;
        let client = fake_client_with_cache(&server.url).await;
        let room = client.get_room(matrix_sdk::ruma::room_id!("!r:localhost"));
        assert_eq!(room.unwrap().encryption_state().is_unknown(), !is_known);
        let (timelines, mut events) = timelines_of(client, &LeftRooms::default());
        let fence = tokio::sync::watch::Sender::new(true);
        let mut timelines = timelines.with_door(Door::behind(&fence));

        let opened = tokio::time::timeout(LIMIT, timelines.timeline("!r:localhost")).await;
        let why = opened.expect("it waits for the fence").err().unwrap();
        let another = "could not open the room's messages: another tab is in use";
        assert_eq!(why.to_string(), another);

        let opens = MatrixCmd::OpenRoom {
            room_id: "!r:localhost".to_owned(),
            generation: 1,
        };
        let opens = tokio::time::timeout(LIMIT, timelines.handle_in_session(opens)).await;
        opens.expect("the loop is held up");
        let waits = tokio::time::timeout(Duration::from_millis(300), timelines.settle_open());
        assert!(waits.await.is_err(), "it is open behind the fence");
        fence.send_replace(false);
        let opened = tokio::time::timeout(LIMIT, timelines.settle_open()).await;
        opened.expect("it is not opened after the fence");
        timeline_where(&mut events, "!r:localhost", 1, |_| true).await;
    }
}
