//! Jumps to a message that may not be loaded. One that is cancelled late, when the app has the new
//! timeline already, puts back what was open before.

use std::time::Duration;

use matrix_sdk::config::SyncSettings;

use super::{fake_client_with_cache, live_timelines_of, opened_with, wait_for_timeline};
use crate::matrix::direct::Door;

/// The browser gives no request up by itself, and the app says "opening" until it hears.
#[tokio::test]
async fn a_message_the_server_does_not_answer_for_is_not_waited_for() {
    use crate::matrix::spaces::fake;

    let server = fake::Server::answering(
        serde_json::json!({ "join": { "!room:localhost": fake::joined(false, vec![]) } }),
        Box::new(|request| {
            let asked = ["/event/", "/context/"];
            let silent = asked.iter().any(|asked| request.path.contains(asked));
            silent.then_some(fake::Reply::Never)
        }),
    )
    .await;
    let client = fake::waiting_client(&server).await;
    let room = client.get_room(matrix_sdk::ruma::room_id!("!room:localhost"));
    let (_, ignored) = tokio::sync::watch::channel(crate::matrix::rooms::IgnoredSet::default());
    let opening = crate::matrix::rooms::around_message(
        Door::default(),
        room.unwrap(),
        matrix_sdk::ruma::owned_event_id!("$there"),
        None,
        ignored,
        Duration::from_millis(300),
    );
    let opened = tokio::time::timeout(Duration::from_secs(20), opening).await;
    let why = opened.expect("not answered").err();
    let late = "Could not open the message: the server did not answer in time";
    assert_eq!(why.as_deref(), Some(late));
}

/// The user can ask for the message again, and is told why it is not there.
#[tokio::test]
async fn a_jump_behind_the_write_fence_says_that_another_tab_is_in_use() {
    use crate::matrix::spaces::fake;

    let event = serde_json::json!({
        "type": "m.room.message",
        "room_id": "!room:localhost",
        "event_id": "$there",
        "sender": fake::ME,
        "origin_server_ts": 1_000,
        "content": { "msgtype": "m.text", "body": "hello" }
    });
    let server = fake::Server::answering(
        serde_json::json!({ "join": { "!room:localhost": fake::joined(false, vec![]) } }),
        Box::new(move |request| {
            let asked = request.path.contains("/event/");
            asked.then(|| fake::Reply::Json(event.to_string()))
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let room = client.get_room(matrix_sdk::ruma::room_id!("!room:localhost"));
    let (_, ignored) = tokio::sync::watch::channel(crate::matrix::rooms::IgnoredSet::default());
    let fence = tokio::sync::watch::Sender::new(true);
    let opening = crate::matrix::rooms::around_message(
        Door::behind(&fence),
        room.unwrap(),
        matrix_sdk::ruma::owned_event_id!("$there"),
        None,
        ignored,
        Duration::from_secs(20),
    );
    let another = "Could not open the message: another tab is in use";
    assert_eq!(opening.await.err().as_deref(), Some(another));
}

/// A jump that finishes on the fast path switches the worker before the UI's
/// `CancelOpenEvent` arrives. Once the cancel arrives, the worker must restore the
/// room the UI still shows (under its original generation and back in `shown`), so
/// subsequent synced messages keep reaching it.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_cancel_after_a_fast_path_jump_restores_the_open_room() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use matrix_sdk::authentication::SessionTokens;
    use matrix_sdk::authentication::matrix::MatrixSession;
    use matrix_sdk::{AuthSession, Client, SessionMeta};
    use serde_json::json;

    let room_a = "!a:localhost";
    let room_b = "!b:localhost";
    let msg = |room: &str, id: &str, ts: u64, body: &str| {
        json!({
            "type": "m.room.message",
            "room_id": room,
            "event_id": id,
            "sender": fake::ME,
            "origin_server_ts": ts,
            "content": { "msgtype": "m.text", "body": body }
        })
    };
    let mut joined_a = fake::joined(false, vec![]);
    joined_a["timeline"]["events"] = json!([msg(room_a, "$a1:localhost", 1_000, "in a")]);
    let mut joined_b = fake::joined(false, vec![]);
    joined_b["timeline"]["events"] = json!([msg(room_b, "$b1:localhost", 1_000, "in b")]);
    let later_a = msg(room_a, "$a2:localhost", 2_000, "later in a");
    let syncs = AtomicUsize::new(0);
    let server = fake::Server::answering(
        json!({ "join": { room_a: joined_a, room_b: joined_b } }),
        Box::new(move |request| {
            if !request.path.ends_with("/sync") || syncs.fetch_add(1, Ordering::SeqCst) == 0 {
                return None;
            }
            let sync = json!({
                "next_batch": "s2",
                "rooms": {
                    "join": {
                        room_a: {
                            "timeline": { "events": [later_a], "limited": false }
                        }
                    }
                }
            });
            Some(fake::Reply::Json(sync.to_string()))
        }),
    )
    .await;
    let client = Client::builder()
        .homeserver_url(&server.url)
        .with_threading_support(crate::matrix::rooms::threads::SUPPORT)
        .build()
        .await
        .unwrap();
    client
        .restore_session(AuthSession::Matrix(MatrixSession {
            meta: SessionMeta {
                user_id: fake::ME.try_into().unwrap(),
                device_id: "FAKE".into(),
            },
            tokens: SessionTokens {
                access_token: "token".into(),
                refresh_token: None,
            },
        }))
        .await
        .unwrap();
    client.sync_once(SyncSettings::default()).await.unwrap();

    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    let wait_body = async |events: &mut crate::matrix::MatrixEventRx,
                           want_room: &str,
                           want_gen: u64,
                           needle: &str| {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match events.recv().await {
                    Some(MatrixEvent::Timeline {
                        room_id,
                        generation,
                        messages,
                        ..
                    }) if room_id == want_room
                        && generation == want_gen
                        && messages.iter().any(|m| m.body == needle) =>
                    {
                        return;
                    }
                    Some(_) => {}
                    None => panic!("the worker stopped"),
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!("timed out waiting for {needle:?} in {want_room} gen {want_gen}")
        });
    };

    // Warm room B in cache, then open room A (gen 2).
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room_b.to_owned(),
            generation: 1,
        })
        .await;
    wait_body(&mut events, room_b, 1, "in b").await;
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room_a.to_owned(),
            generation: 2,
        })
        .await;
    wait_body(&mut events, room_a, 2, "in a").await;

    // Jump to $b1 in warm room B: the fast path switches the worker to gen 3 at once.
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_b.to_owned(),
            event_id: "$b1:localhost".to_owned(),
            thread_root: None,
            generation: 3,
        })
        .await;
    wait_body(&mut events, room_b, 3, "in b").await;
    assert_eq!(timelines.shown, [room_b]);

    // Cancel arrives late, after the worker already switched to room B.
    timelines
        .handle(MatrixCmd::CancelOpenEvent { generation: 3 })
        .await;
    assert_eq!(
        timelines.shown,
        [room_a],
        "late cancel must put the old room back in shown"
    );

    // Expect TimelineReset then Timeline for room A under gen 2.
    let mut saw_reset = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Some(MatrixEvent::TimelineReset {
                    room_id,
                    generation,
                }) if room_id == room_a && generation == 2 => {
                    saw_reset = true;
                }
                Some(MatrixEvent::Timeline {
                    room_id,
                    generation,
                    messages,
                    ..
                }) if room_id == room_a
                    && generation == 2
                    && messages.iter().any(|m| m.body == "in a") =>
                {
                    assert!(saw_reset, "restored timeline must follow TimelineReset");
                    return;
                }
                Some(_) => {}
                None => panic!("the worker stopped"),
            }
        }
    })
    .await
    .expect("late cancel must restore room A under gen 2");

    // Live sync updates in room A must keep arriving under gen 2.
    client.sync_once(SyncSettings::default()).await.unwrap();
    wait_body(&mut events, room_a, 2, "later in a").await;

    // `drop_idle` drops unshown room B while keeping restored room A.
    timelines.drop_idle(
        crate::time::Instant::now() + crate::matrix::rooms::IDLE_TIMELINE + Duration::from_secs(1),
    );
    let cached: Vec<&str> = timelines.cache.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(cached, [room_a]);
    drop(server);
}

async fn wait_for_restored_timeline(
    events: &mut crate::matrix::MatrixEventRx,
    want_room: &str,
    want_gen: u64,
    needle: &str,
) -> (bool, Option<crate::matrix::DetachedTimeline>) {
    use crate::matrix::MatrixEvent;

    let mut saw_reset = false;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await {
                Some(MatrixEvent::TimelineReset {
                    room_id,
                    generation,
                }) if room_id == want_room && generation == want_gen => {
                    saw_reset = true;
                }
                Some(MatrixEvent::Timeline {
                    room_id,
                    generation,
                    messages,
                    reached_start,
                    detached,
                }) if room_id == want_room
                    && generation == want_gen
                    && messages.iter().any(|m| m.body == needle) =>
                {
                    assert!(saw_reset, "restored timeline must follow TimelineReset");
                    return (reached_start, detached);
                }
                Some(_) => {}
                None => panic!("the worker stopped"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("timed out waiting for restored {needle:?} in {want_room} gen {want_gen}")
    })
}

/// A `/context` jump that finishes (`on_opened`) before a late `CancelOpenEvent`
/// arrives must restore the open thread (back in `shown`, with `TimelineReset` ahead
/// of its timeline) so newly synced replies keep arriving in the thread.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_cancel_after_context_switch_restores_a_thread() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::matrix::MatrixCmd;
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use serde_json::json;

    let room_a = "!a:localhost";
    let room_b = "!b:localhost";
    let root_a = "$roota:localhost";
    let event_b = "$targetb:localhost";
    let root_ev = json!({
        "type": "m.room.message",
        "room_id": room_a,
        "event_id": root_a,
        "sender": fake::ME,
        "origin_server_ts": 1_000,
        "content": { "msgtype": "m.text", "body": "thread root" }
    });
    let target_ev = json!({
        "type": "m.room.message",
        "room_id": room_b,
        "event_id": event_b,
        "sender": fake::ME,
        "origin_server_ts": 1_000,
        "content": { "msgtype": "m.text", "body": "in b via context" }
    });
    let thread_reply = json!({
        "type": "m.room.message",
        "room_id": room_a,
        "event_id": "$reply1:localhost",
        "sender": fake::ME,
        "origin_server_ts": 2_000,
        "content": {
            "msgtype": "m.text",
            "body": "reply after restore",
            "m.relates_to": {
                "rel_type": "m.thread",
                "event_id": root_a,
                "is_falling_back": true,
                "m.in_reply_to": { "event_id": root_a }
            }
        }
    });
    let mut joined_a = fake::joined(false, vec![]);
    joined_a["timeline"]["events"] = json!([root_ev.clone()]);
    let joined_b = fake::joined(false, vec![]);
    let root_json = root_ev.to_string();
    let target_json = target_ev.to_string();
    let context_b = json!({
        "event": target_ev,
        "events_before": [],
        "events_after": [],
        "start": "prev_b",
        "end": "next_b",
        "state": []
    })
    .to_string();
    let syncs = AtomicUsize::new(0);
    let server = fake::Server::answering(
        json!({ "join": { room_a: joined_a, room_b: joined_b } }),
        Box::new(move |request| {
            if request.path.ends_with("/sync") {
                if syncs.fetch_add(1, Ordering::SeqCst) == 0 {
                    return None;
                }
                let sync = json!({
                    "next_batch": "s2",
                    "rooms": {
                        "join": {
                            room_a: {
                                "timeline": { "events": [thread_reply], "limited": false }
                            }
                        }
                    }
                });
                return Some(fake::Reply::Json(sync.to_string()));
            }
            if request.path.contains("/relations/") {
                return Some(fake::Reply::Json(r#"{"chunk":[]}"#.to_owned()));
            }
            if request.path.contains("/context/") && request.path.contains("targetb") {
                return Some(fake::Reply::Json(context_b.clone()));
            }
            if request.path.contains("/event/") {
                if request.path.contains("roota") {
                    return Some(fake::Reply::Json(root_json.clone()));
                }
                if request.path.contains("targetb") {
                    return Some(fake::Reply::Json(target_json.clone()));
                }
            }
            None
        }),
    )
    .await;

    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());

    // Open the thread in room A under gen 1.
    timelines
        .handle(MatrixCmd::OpenThread {
            room_id: room_a.to_owned(),
            root: root_a.to_owned(),
            generation: 1,
        })
        .await;
    wait_for_timeline(&mut events, room_a, 1, "thread root").await;
    assert_eq!(
        timelines.shown,
        [
            room_a.to_owned(),
            crate::matrix::rooms::threads::key(room_a, Some(root_a))
        ]
    );

    // Start a `/context` jump to room B (not in cache) and let `on_opened` switch.
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_b.to_owned(),
            event_id: event_b.to_owned(),
            thread_root: None,
            generation: 2,
        })
        .await;
    let opened = tokio::time::timeout(Duration::from_secs(10), timelines.next_opened())
        .await
        .expect("context jump finished")
        .expect("open channel stayed open");
    timelines.on_opened(opened).await;
    wait_for_timeline(&mut events, room_b, 2, "in b via context").await;
    assert_eq!(timelines.shown, [room_b]);

    // Cancel arrives late: worker restores thread A under gen 1 and puts it back in shown.
    timelines
        .handle(MatrixCmd::CancelOpenEvent { generation: 2 })
        .await;
    assert_eq!(
        timelines.shown,
        [
            room_a.to_owned(),
            crate::matrix::rooms::threads::key(room_a, Some(root_a))
        ]
    );
    wait_for_restored_timeline(&mut events, room_a, 1, "thread root").await;

    // A reply synced into the thread reaches gen 1.
    client.sync_once(SyncSettings::default()).await.unwrap();
    wait_for_timeline(&mut events, room_a, 1, "reply after restore").await;
    drop(server);
}

/// A late cancel while viewing a detached `/context` slice restores that slice under
/// its original generation, resets its `reached_start`/`reached_end` flags (so
/// pagination works again), and keeps `PaginateForwards` wired to it. When a jump is
/// accepted instead of cancelled, `drop_idle` and matching `Paginate` clear the
/// stashed slice so it is never leaked.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_cancel_from_a_detached_slice_restores_the_slice_and_forgets_its_bounds() {
    use std::sync::atomic::Ordering;

    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use serde_json::json;

    let room_a = "!a:localhost";
    let room_b = "!b:localhost";
    let a_old = "$aold:localhost";
    let b_old = "$bold:localhost";
    let ev = |room: &str, id: &str, ts: u64, body: &str| {
        json!({
            "type": "m.room.message",
            "room_id": room,
            "event_id": id,
            "sender": fake::ME,
            "origin_server_ts": ts,
            "content": { "msgtype": "m.text", "body": body }
        })
    };
    let a_old_ev = ev(room_a, a_old, 1_000, "old in a");
    let a_newer_ev = ev(room_a, "$anewer:localhost", 1_500, "newer in a");
    let b_old_ev = ev(room_b, b_old, 1_000, "old in b");
    let a_old_json = a_old_ev.to_string();
    let b_old_json = b_old_ev.to_string();
    let ctx_a = json!({
        "event": a_old_ev,
        "events_before": [],
        "events_after": [],
        "start": "prev_a",
        "end": "next_a",
        "state": []
    })
    .to_string();
    let ctx_b = json!({
        "event": b_old_ev,
        "events_before": [],
        "events_after": [],
        "start": "prev_b",
        "end": "next_b",
        "state": []
    })
    .to_string();
    let fwd_a = json!({ "chunk": [a_newer_ev], "start": "next_a" }).to_string();
    let empty_page = json!({ "chunk": [], "start": "prev_a" }).to_string();
    let server = fake::Server::answering(
        json!({
            "join": {
                room_a: fake::joined(false, vec![]),
                room_b: fake::joined(false, vec![]),
            }
        }),
        Box::new(move |request| {
            if request.path.contains("/context/") {
                if request.path.contains("aold") {
                    return Some(fake::Reply::Json(ctx_a.clone()));
                }
                if request.path.contains("bold") {
                    return Some(fake::Reply::Json(ctx_b.clone()));
                }
            }
            if request.path.contains("/event/") {
                if request.path.contains("aold") {
                    return Some(fake::Reply::Json(a_old_json.clone()));
                }
                if request.path.contains("bold") {
                    return Some(fake::Reply::Json(b_old_json.clone()));
                }
            }
            if request.path.contains("/messages") {
                if request.query.contains("dir=f") {
                    return Some(fake::Reply::Json(fwd_a.clone()));
                }
                return Some(fake::Reply::Json(empty_page.clone()));
            }
            None
        }),
    )
    .await;

    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) = live_timelines_of(client, &LeftRooms::default());

    // Jump 1: open detached slice `$aold` in room A (gen 1).
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_a.to_owned(),
            event_id: a_old.to_owned(),
            thread_root: None,
            generation: 1,
        })
        .await;
    let opened = tokio::time::timeout(Duration::from_secs(10), timelines.next_opened())
        .await
        .unwrap()
        .unwrap();
    timelines.on_opened(opened).await;
    let (_, detached) = wait_for_timeline(&mut events, room_a, 1, "old in a").await;
    assert_eq!(
        detached.as_ref().map(|d| d.target_event.as_str()),
        Some(a_old)
    );
    // Simulate that both bounds had been marked reached before the next jump.
    if let Some(crate::matrix::rooms::ActiveStream {
        kind:
            crate::matrix::rooms::StreamKind::Detached {
                reached_start,
                reached_end,
                ..
            },
        ..
    }) = &timelines.active
    {
        reached_start.store(true, Ordering::Release);
        reached_end.store(true, Ordering::Release);
    } else {
        panic!("expected active detached slice");
    }

    // Jump 2: switch to detached slice `$bold` in room B (gen 2), stashing slice 1.
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_b.to_owned(),
            event_id: b_old.to_owned(),
            thread_root: None,
            generation: 2,
        })
        .await;
    let opened = tokio::time::timeout(Duration::from_secs(10), timelines.next_opened())
        .await
        .unwrap()
        .unwrap();
    timelines.on_opened(opened).await;
    wait_for_timeline(&mut events, room_b, 2, "old in b").await;
    assert!(timelines.before_jump.is_some());
    assert!(timelines.next_idle().is_some());

    // Late cancel of gen 2 restores slice 1 with fresh bounds and `shown == [room_a]`.
    timelines
        .handle(MatrixCmd::CancelOpenEvent { generation: 2 })
        .await;
    assert_eq!(timelines.shown, [room_a]);
    let (reached_start, detached) =
        wait_for_restored_timeline(&mut events, room_a, 1, "old in a").await;
    assert!(!reached_start);
    let detached = detached.expect("restored view stays detached");
    assert_eq!(detached.target_event, a_old);
    assert!(!detached.reached_end);

    // Forward pagination still works on the restored slice.
    timelines
        .handle(MatrixCmd::PaginateForwards {
            room_id: room_a.to_owned(),
            generation: 1,
        })
        .await;
    let mut saw_newer = false;
    let mut saw_done = false;
    tokio::time::timeout(Duration::from_secs(10), async {
        while !(saw_newer && saw_done) {
            match events.recv().await {
                Some(MatrixEvent::Timeline {
                    room_id,
                    generation: 1,
                    messages,
                    ..
                }) if room_id == room_a && messages.iter().any(|m| m.body == "newer in a") => {
                    saw_newer = true;
                }
                Some(MatrixEvent::PaginatedForwards {
                    generation: 1,
                    reached_end: true,
                }) => {
                    saw_done = true;
                }
                Some(_) => {}
                None => panic!("the worker stopped"),
            }
        }
    })
    .await
    .expect("forward pagination worked on the restored detached slice");

    // An accepted jump drops `before_jump` on `drop_idle`...
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_b.to_owned(),
            event_id: b_old.to_owned(),
            thread_root: None,
            generation: 3,
        })
        .await;
    let opened = tokio::time::timeout(Duration::from_secs(10), timelines.next_opened())
        .await
        .unwrap()
        .unwrap();
    timelines.on_opened(opened).await;
    assert!(timelines.before_jump.is_some());
    timelines.drop_idle(
        crate::time::Instant::now() + crate::matrix::rooms::IDLE_TIMELINE + Duration::from_secs(1),
    );
    assert!(timelines.before_jump.is_none());

    // ...and drops it immediately when the UI paginates the jump's generation.
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_a.to_owned(),
            event_id: a_old.to_owned(),
            thread_root: None,
            generation: 4,
        })
        .await;
    let opened = tokio::time::timeout(Duration::from_secs(10), timelines.next_opened())
        .await
        .unwrap()
        .unwrap();
    timelines.on_opened(opened).await;
    assert!(timelines.before_jump.is_some());
    timelines
        .handle(MatrixCmd::Paginate {
            room_id: room_a.to_owned(),
            generation: 4,
        })
        .await;
    assert!(timelines.before_jump.is_none());
    drop(server);
}

/// A late cancel when no room was open stops the jump's forwarder and empties `shown`.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_cancel_with_no_room_open_stops_the_jumps_forwarder() {
    use crate::matrix::MatrixCmd;
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use serde_json::json;

    let room_a = "!a:localhost";
    let mut joined_a = fake::joined(false, vec![]);
    joined_a["timeline"]["events"] = json!([{
        "type": "m.room.message",
        "room_id": room_a,
        "event_id": "$a1:localhost",
        "sender": fake::ME,
        "origin_server_ts": 1_000,
        "content": { "msgtype": "m.text", "body": "in a" }
    }]);
    let server = fake::Server::start(json!({ "join": { room_a: joined_a } })).await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) = live_timelines_of(client, &LeftRooms::default());

    // Warm room A, then close the chat so no room is open.
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room_a.to_owned(),
            generation: 1,
        })
        .await;
    wait_for_timeline(&mut events, room_a, 1, "in a").await;
    timelines.handle(MatrixCmd::CloseRoom).await;
    assert!(timelines.active.is_none() && timelines.shown.is_empty());

    // Fast-path jump switches to room A under gen 2, then cancel arrives late.
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_a.to_owned(),
            event_id: "$a1:localhost".to_owned(),
            thread_root: None,
            generation: 2,
        })
        .await;
    wait_for_timeline(&mut events, room_a, 2, "in a").await;
    let jump_forwarder = timelines
        .forwarder
        .as_ref()
        .expect("jump forwarder running")
        .abort_handle();

    timelines
        .handle(MatrixCmd::CancelOpenEvent { generation: 2 })
        .await;
    assert!(timelines.forwarder.is_none());
    assert!(timelines.active.is_none());
    assert!(timelines.before_jump.is_none());
    assert!(timelines.shown.is_empty());
    tokio::time::timeout(Duration::from_secs(5), async {
        while !jump_forwarder.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("jump forwarder stopped");
    drop(server);
}

/// A cancel that arrives while the jump is still pending (or after a jump failed)
/// leaves the open room's forwarder running without restarting or resetting it.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_in_time_and_a_cancel_after_failure_leave_the_open_room_alone() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use serde_json::json;

    let room_a = "!a:localhost";
    let room_b = "!b:localhost";
    let msg = |room: &str, id: &str, ts: u64, body: &str| {
        json!({
            "type": "m.room.message",
            "room_id": room,
            "event_id": id,
            "sender": fake::ME,
            "origin_server_ts": ts,
            "content": { "msgtype": "m.text", "body": body }
        })
    };
    let mut joined_a = fake::joined(false, vec![]);
    joined_a["timeline"]["events"] = json!([msg(room_a, "$a1:localhost", 1_000, "in a")]);
    let later_a = msg(room_a, "$a2:localhost", 2_000, "later in a");
    let syncs = AtomicUsize::new(0);
    let server = fake::Server::answering(
        json!({
            "join": {
                room_a: joined_a,
                room_b: fake::joined(false, vec![]),
            }
        }),
        Box::new(move |request| {
            if request.path.ends_with("/sync") {
                if syncs.fetch_add(1, Ordering::SeqCst) == 0 {
                    return None;
                }
                let sync = json!({
                    "next_batch": "s2",
                    "rooms": {
                        "join": {
                            room_a: {
                                "timeline": { "events": [later_a], "limited": false }
                            }
                        }
                    }
                });
                return Some(fake::Reply::Json(sync.to_string()));
            }
            if request.path.contains("/event/") {
                // Hold `/event/` indefinitely so the jump stays pending.
                return Some(fake::Reply::Never);
            }
            None
        }),
    )
    .await;

    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());

    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room_a.to_owned(),
            generation: 1,
        })
        .await;
    wait_for_timeline(&mut events, room_a, 1, "in a").await;
    let original = timelines
        .forwarder
        .as_ref()
        .expect("room A forwarder running")
        .abort_handle();

    // 1. Cancel arrives in time while `/event/` is still in flight.
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_b.to_owned(),
            event_id: "$b1:localhost".to_owned(),
            thread_root: None,
            generation: 2,
        })
        .await;
    assert_eq!(timelines.pending_open_event_gen, Some(2));
    timelines
        .handle(MatrixCmd::CancelOpenEvent { generation: 2 })
        .await;
    assert!(timelines.pending_open_event_gen.is_none());
    assert!(!original.is_finished(), "original forwarder stayed running");
    assert_eq!(timelines.shown, [room_a]);

    // 2. Jump fails (`JumpFailed`), then a late cancel arrives for it.
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: "!missing:localhost".to_owned(),
            event_id: "$x:localhost".to_owned(),
            thread_root: None,
            generation: 3,
        })
        .await;
    timelines
        .handle(MatrixCmd::CancelOpenEvent { generation: 3 })
        .await;
    assert!(!original.is_finished(), "original forwarder stayed running");
    assert_eq!(timelines.shown, [room_a]);

    // Drain queued events: we saw JumpFailed(3), and no TimelineReset was emitted.
    let mut saw_failed = false;
    while let Ok(event) = events.try_recv() {
        match event {
            MatrixEvent::JumpFailed { generation: 3, .. } => saw_failed = true,
            MatrixEvent::TimelineReset { .. } => {
                panic!("in-time / post-failure cancel must not reset the open room")
            }
            _ => {}
        }
    }
    assert!(saw_failed);

    // Live updates keep flowing on the original forwarder.
    client.sync_once(SyncSettings::default()).await.unwrap();
    wait_for_timeline(&mut events, room_a, 1, "later in a").await;
    drop(server);
}

/// Two jumps in a row that both switch before the UI cancels them still restore the
/// original room the UI never left.
#[tokio::test(flavor = "multi_thread")]
async fn chained_jumps_cancelled_late_restore_the_original_room() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::matrix::MatrixCmd;
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use serde_json::json;

    let (room_a, room_b, room_c) = ("!a:localhost", "!b:localhost", "!c:localhost");
    let msg = |room: &str, id: &str, ts: u64, body: &str| {
        json!({
            "type": "m.room.message",
            "room_id": room,
            "event_id": id,
            "sender": fake::ME,
            "origin_server_ts": ts,
            "content": { "msgtype": "m.text", "body": body }
        })
    };
    let joined = |room: &str, id: &str, body: &str| {
        let mut j = fake::joined(false, vec![]);
        j["timeline"]["events"] = json!([msg(room, id, 1_000, body)]);
        j
    };
    let later_a = msg(room_a, "$a2:localhost", 2_000, "later in a");
    let syncs = AtomicUsize::new(0);
    let server = fake::Server::answering(
        json!({
            "join": {
                room_a: joined(room_a, "$a1:localhost", "in a"),
                room_b: joined(room_b, "$b1:localhost", "in b"),
                room_c: joined(room_c, "$c1:localhost", "in c"),
            }
        }),
        Box::new(move |request| {
            if !request.path.ends_with("/sync") || syncs.fetch_add(1, Ordering::SeqCst) == 0 {
                return None;
            }
            let sync = json!({
                "next_batch": "s2",
                "rooms": {
                    "join": {
                        room_a: {
                            "timeline": { "events": [later_a], "limited": false }
                        }
                    }
                }
            });
            Some(fake::Reply::Json(sync.to_string()))
        }),
    )
    .await;

    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());

    // Warm B and C, then open A (gen 3).
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room_b.to_owned(),
            generation: 1,
        })
        .await;
    wait_for_timeline(&mut events, room_b, 1, "in b").await;
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room_c.to_owned(),
            generation: 2,
        })
        .await;
    wait_for_timeline(&mut events, room_c, 2, "in c").await;
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room_a.to_owned(),
            generation: 3,
        })
        .await;
    wait_for_timeline(&mut events, room_a, 3, "in a").await;

    // Jump 1 (gen 4) switches to B; before the UI hears it, jump 2 cancels gen 4 and
    // asks for C (gen 5), which also switches fast; then the UI cancels gen 5 late.
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_b.to_owned(),
            event_id: "$b1:localhost".to_owned(),
            thread_root: None,
            generation: 4,
        })
        .await;
    wait_for_timeline(&mut events, room_b, 4, "in b").await;
    timelines
        .handle(MatrixCmd::CancelOpenEvent { generation: 4 })
        .await;
    let mid_forwarder = timelines
        .forwarder
        .as_ref()
        .expect("mid-restore forwarder running")
        .abort_handle();
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_c.to_owned(),
            event_id: "$c1:localhost".to_owned(),
            thread_root: None,
            generation: 5,
        })
        .await;
    wait_for_timeline(&mut events, room_c, 5, "in c").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !mid_forwarder.is_finished() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("superseded forwarder finished");
    while events.try_recv().is_ok() {}
    timelines
        .handle(MatrixCmd::CancelOpenEvent { generation: 5 })
        .await;

    assert_eq!(timelines.shown, [room_a]);
    wait_for_restored_timeline(&mut events, room_a, 3, "in a").await;
    client.sync_once(SyncSettings::default()).await.unwrap();
    wait_for_timeline(&mut events, room_a, 3, "later in a").await;
    drop(server);
}

/// A jump cancelled after it took over goes back to the view before it, unless that
/// cannot be opened again (here: its room is gone). Then the UI is told of a reset
/// all the same: a page it asked for may have been the one stopped for the jump, and
/// it would wait for that page's answer for good.
#[tokio::test(flavor = "multi_thread")]
async fn a_view_that_cannot_come_back_after_a_jump_is_told_of_a_reset() {
    use crate::matrix::{MatrixCmd, MatrixEvent};

    let (server, _client, mut timelines, mut events, _watches) =
        opened_with(serde_json::json!({})).await;
    let gone = "!gone:localhost";
    let earlier = crate::matrix::rooms::Paging::spawn(
        timelines.events.clone(),
        crate::matrix::rooms::page_failed(1),
        std::future::pending::<MatrixEvent>(),
    );
    let earlier_ended = earlier.task.abort_handle();
    timelines.paginator = Some((1, earlier));
    timelines.before_jump = Some(crate::matrix::rooms::BeforeJump {
        jump_generation: 2,
        previous: Some(crate::matrix::rooms::ActiveStream {
            room_id: gone.to_owned(),
            thread: None,
            generation: 1,
            kind: crate::matrix::rooms::StreamKind::Live,
        }),
        at: crate::time::Instant::now(),
    });
    timelines
        .handle(MatrixCmd::CancelOpenEvent { generation: 2 })
        .await;
    assert!(timelines.paginator.is_none());
    let told = std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
        matches!(
            event,
            MatrixEvent::TimelineReset { room_id, generation: 1 } if room_id == gone
        )
    });
    assert!(told, "the view before the jump is told of a reset");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !earlier_ended.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the page of the view before the jump was stopped");
    drop(server);
}

#[test]
fn why_a_message_cannot_be_shown_is_told_by_the_answer_and_not_by_the_text_of_an_error() {
    use crate::logsafe::tests::refused;
    use crate::matrix::rooms::friendly_jump_error;
    use matrix_sdk::reqwest::StatusCode;
    use matrix_sdk::ruma::api::error::ErrorKind;

    let (missing, no) = (StatusCode::NOT_FOUND, StatusCode::FORBIDDEN);
    for (status, kind, said, told) in [
        // Tuwunel, Continuwuity 26.9, and 26.11, where only the words say it.
        (
            missing,
            ErrorKind::Unknown,
            "M_SENDER_IGNORED: You have ignored the user that sent this event",
            "That message is from an ignored user.",
        ),
        (
            no,
            ErrorKind::Unknown,
            "You have ignored this sender",
            "That message is from an ignored user.",
        ),
        (
            missing,
            ErrorKind::NotFound,
            "You have ignored the sender of this event.",
            "That message is from an ignored user.",
        ),
        (
            missing,
            ErrorKind::NotFound,
            "Event not found",
            "Message could not be found.",
        ),
        (
            no,
            ErrorKind::Forbidden,
            "No",
            "You do not have permission to view that message.",
        ),
        // Whatever the server's words hold.
        (
            StatusCode::BAD_GATEWAY,
            ErrorKind::Unknown,
            "nobody at 404",
            "Could not open the message: nobody at 404",
        ),
    ] {
        assert_eq!(friendly_jump_error(&refused(status, kind, said)), told);
    }
    // No answer of a Matrix server: only the status is known.
    for (status, told) in [
        (404, "Message could not be found."),
        (403, "You do not have permission to view that message."),
        (
            502,
            "Could not open the message: the server has a problem; try again later",
        ),
    ] {
        let answer = matrix_sdk::ruma::exports::http::Response::builder().status(status);
        let answer = matrix_sdk::reqwest::Response::from(answer.body("404 403").unwrap());
        let err = matrix_sdk::HttpError::from(answer.error_for_status().unwrap_err());
        assert_eq!(friendly_jump_error(&err), told);
    }
    let not_there = matrix_sdk::paginators::PaginatorError::EventNotFound(
        matrix_sdk::ruma::owned_event_id!("$secret"),
    );
    let not_there = matrix_sdk_ui::timeline::Error::PaginationError(not_there.into());
    assert_eq!(
        friendly_jump_error(&not_there),
        "Message could not be found."
    );
}
