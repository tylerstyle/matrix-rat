use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use matrix_sdk::config::SyncSettings;

use super::page_failed;
use crate::matrix::rooms::tests::{
    fake_client_with_cache, live_timelines_of, opened_with, said, wait_for_timeline,
};

/// A page of newer messages of a detached slice that could not be loaded is told as
/// such, and leaves the slice's end as it was; before, it marked the end, and the
/// slice stayed short of the newer messages until it was opened again.
#[test]
fn a_failed_page_of_newer_messages_is_not_the_end_of_the_slice() {
    use crate::matrix::rooms::{MatrixEvent, PageError, forward_answer};

    let (failed, end) = forward_answer(7, Err(PageError::TimedOut));
    assert!(matches!(
        failed,
        MatrixEvent::PaginateFailed {
            generation: 7,
            newer: true
        }
    ));
    assert_eq!(end, None);
    let (loaded, end) = forward_answer(7, Ok(false));
    assert!(matches!(
        loaded,
        MatrixEvent::PaginatedForwards {
            generation: 7,
            reached_end: false
        }
    ));
    assert_eq!(end, Some(false));
}

/// A page of older messages with no answer within its budget fails, where the
/// browser used to wait for good, and is told as a failed page: never as the start
/// of the room (which a failure was: older history stayed out of reach until the
/// room was opened again, and an empty room opened offline said "No messages yet.").
/// No diff of the timeline follows it, so its answer waits for none, and a slice's
/// start stays as it was.
#[tokio::test]
async fn a_page_of_older_messages_with_no_answer_in_its_budget_fails_and_is_not_the_start() {
    use crate::matrix::rooms::{MatrixEvent, PageError, paging};

    let began = crate::time::Instant::now();
    let silent = paging::within(Duration::from_millis(50), std::future::pending()).await;
    assert!(began.elapsed() < Duration::from_secs(2));
    assert!(matches!(silent, Err(PageError::TimedOut)));

    for live in [true, false] {
        let start = Arc::new(AtomicBool::new(true));
        let began = crate::time::Instant::now();
        let (answer, fence) = crate::matrix::rooms::paginate_back_with_fence(
            live,
            || true,
            || async { Some("$e1".to_owned()) },
            || paging::within(Duration::from_millis(50), std::future::pending()),
            (!live).then(|| Arc::clone(&start)),
            7,
        )
        .await;
        assert!(began.elapsed() < Duration::from_secs(2));
        assert!(
            matches!(
                answer,
                MatrixEvent::PaginateFailed {
                    generation: 7,
                    newer: false
                }
            ),
            "{answer:?}"
        );
        assert_eq!(fence, None, "no diff follows a failed page");
        assert!(start.load(Ordering::Acquire), "the slice's start as it was");
    }
}

/// `paginate_back_with_fence` captures the earliest real event BEFORE `page_back` runs
/// and attaches a `PageEffectFence` if and only if `page_back` succeeds on a joined
/// live timeline (skipping detached, threaded, left, and error cases).
#[tokio::test]
async fn paginate_back_with_fence_captures_first_event_before_paging_and_scopes_fence_to_joined_live_rooms()
 {
    use std::sync::Mutex;

    // 1. Live + joined + Ok(false): captures BEFORE page_back mutates state.
    let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let order_cap = Arc::clone(&order);
    let order_page = Arc::clone(&order);
    let (ev, fence) = crate::matrix::rooms::paginate_back_with_fence(
        true,
        || true,
        move || async move {
            order_cap.lock().unwrap().push("capture");
            Some("$e5".to_owned())
        },
        move || async move {
            order_page.lock().unwrap().push("page_back");
            Ok(false)
        },
        None,
        11,
    )
    .await;
    assert_eq!(*order.lock().unwrap(), vec!["capture", "page_back"]);
    assert!(matches!(
        ev,
        crate::matrix::MatrixEvent::Paginated {
            generation: 11,
            reached_start: false,
        }
    ));
    assert_eq!(
        fence,
        Some(crate::matrix::rooms::PageEffectFence {
            before_first_event: Some("$e5".to_owned()),
        })
    );

    // 2. Live + joined + Ok(true) (final page) STILL attaches fence for async events.
    let (ev, fence) = crate::matrix::rooms::paginate_back_with_fence(
        true,
        || true,
        || async { Some("$e3".to_owned()) },
        || async { Ok(true) },
        None,
        12,
    )
    .await;
    assert!(matches!(
        ev,
        crate::matrix::MatrixEvent::Paginated {
            generation: 12,
            reached_start: true,
        }
    ));
    assert_eq!(
        fence,
        Some(crate::matrix::rooms::PageEffectFence {
            before_first_event: Some("$e3".to_owned()),
        })
    );

    // 3. Live + left (`joined_after() == false`) omits the fence.
    let (_, fence) = crate::matrix::rooms::paginate_back_with_fence(
        true,
        || false,
        || async { Some("$e3".to_owned()) },
        || async { Ok(true) },
        None,
        13,
    )
    .await;
    assert_eq!(fence, None);

    // 4. Non-live (detached/threaded) skips capture, omits fence, and updates flag.
    let detached_flag = Arc::new(AtomicBool::new(false));
    let captured = Arc::new(AtomicBool::new(false));
    let captured_check = Arc::clone(&captured);
    let (ev, fence) = crate::matrix::rooms::paginate_back_with_fence(
        false,
        || true,
        move || async move {
            captured_check.store(true, Ordering::SeqCst);
            Some("$e1".to_owned())
        },
        || async { Ok(true) },
        Some(Arc::clone(&detached_flag)),
        14,
    )
    .await;
    assert!(!captured.load(Ordering::SeqCst));
    assert_eq!(fence, None);
    assert!(detached_flag.load(Ordering::Acquire));
    assert!(matches!(
        ev,
        crate::matrix::MatrixEvent::Paginated {
            generation: 14,
            reached_start: true,
        }
    ));

    // 5. Panic-cleared error reports `reached_start: false` with no fence.
    let (ev, fence) = crate::matrix::rooms::paginate_back_with_fence(
        true,
        || true,
        || async { Some("$e1".to_owned()) },
        || async { Err(crate::matrix::rooms::PageError::Panicked { cleared: true }) },
        None,
        15,
    )
    .await;
    assert_eq!(fence, None);
    assert!(matches!(
        ev,
        crate::matrix::MatrixEvent::Paginated {
            generation: 15,
            reached_start: false,
        }
    ));

    // 6. Non-panic timeline error reports `PaginateFailed` without setting `detached_start`.
    let err_detached = Arc::new(AtomicBool::new(false));
    let (ev, fence) = crate::matrix::rooms::paginate_back_with_fence(
        false,
        || true,
        || async { Some("$e1".to_owned()) },
        || async {
            Err(crate::matrix::rooms::PageError::Timeline(
                matrix_sdk_ui::timeline::Error::PaginationError(
                    matrix_sdk_ui::timeline::PaginationError::NotSupported,
                ),
            ))
        },
        Some(Arc::clone(&err_detached)),
        16,
    )
    .await;
    assert_eq!(fence, None);
    assert!(!err_detached.load(Ordering::Acquire));
    assert!(matches!(
        ev,
        crate::matrix::MatrixEvent::PaginateFailed {
            generation: 16,
            newer: false
        }
    ));

    // 7. Uncleared panic also reports `PaginateFailed` without setting `detached_start`.
    let (ev, fence) = crate::matrix::rooms::paginate_back_with_fence(
        false,
        || true,
        || async { Some("$e1".to_owned()) },
        || async { Err(crate::matrix::rooms::PageError::Panicked { cleared: false }) },
        Some(Arc::clone(&err_detached)),
        17,
    )
    .await;
    assert_eq!(fence, None);
    assert!(!err_detached.load(Ordering::Acquire));
    assert!(matches!(
        ev,
        crate::matrix::MatrixEvent::PaginateFailed {
            generation: 17,
            newer: false
        }
    ));

    // Privacy check: PageEffectFence Debug never prints event or transaction IDs.
    let secret_fence = crate::matrix::rooms::PageEffectFence {
        before_first_event: Some("$secret-event-id:example.org".to_owned()),
    };
    let dbg = format!("{secret_fence:?}");
    assert!(
        !dbg.contains("secret-event-id"),
        "PageEffectFence Debug must never leak event IDs: {dbg}"
    );
}

#[test]
fn thread_page_needed_decides_when_an_opened_thread_needs_a_first_page() {
    // Empty or only unsent local echoes: still needs the first page (and root).
    assert!(crate::matrix::rooms::thread_page_needed([], "$root", 40));
    assert!(crate::matrix::rooms::thread_page_needed(
        [None, None],
        "$root",
        40
    ));
    // Fewer than a page of replies, without the root: still needs the root loaded.
    assert!(crate::matrix::rooms::thread_page_needed(
        [Some("$r1"), Some("$r2")],
        "$root",
        40
    ));
    // The root is already in the thread timeline: nothing more to ask for.
    assert!(!crate::matrix::rooms::thread_page_needed(
        [Some("$root")],
        "$root",
        40
    ));
    assert!(!crate::matrix::rooms::thread_page_needed(
        [Some("$root"), Some("$r1")],
        "$root",
        40
    ));
    // A full page of cached replies already loaded: wait for the user to scroll.
    let full = std::iter::repeat_n(Some("$reply"), 40);
    assert!(!crate::matrix::rooms::thread_page_needed(full, "$root", 40));
}

#[tokio::test(flavor = "multi_thread")]
async fn opening_a_thread_without_replies_loads_its_root_even_after_sync_delivered_it() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use crate::model::ItemRef;
    use matrix_sdk::authentication::SessionTokens;
    use matrix_sdk::authentication::matrix::MatrixSession;
    use matrix_sdk::{AuthSession, Client, SessionMeta};
    use serde_json::json;

    let room = "!thread:localhost";
    let root = "$root:localhost";
    let root_event = json!({
        "type": "m.room.message",
        "room_id": room,
        "event_id": root,
        "sender": fake::ME,
        "origin_server_ts": 1_000,
        "content": { "msgtype": "m.text", "body": "start of the thread" }
    });
    let mut joined = fake::joined(false, vec![]);
    joined["timeline"]["events"] = json!([root_event.clone()]);

    let relations_hits = Arc::new(AtomicUsize::new(0));
    let hits = relations_hits.clone();
    let event_json = root_event.to_string();
    let server = fake::Server::answering(
        json!({ "join": { room: joined } }),
        Box::new(move |request| {
            if request.path.contains("/relations/") {
                hits.fetch_add(1, Ordering::SeqCst);
                Some(fake::Reply::Json(r#"{"chunk":[]}"#.to_owned()))
            } else if request.path.contains("/event/") {
                Some(fake::Reply::Json(event_json.clone()))
            } else {
                None
            }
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

    let left = LeftRooms::default();
    let (event_tx, mut events) = crate::matrix::matrix_event_channel();
    // Keep the watch senders alive so `forward` stays in its select loop.
    let (_ignored_tx, ignored) =
        tokio::sync::watch::channel(crate::matrix::rooms::IgnoredSet::default());
    let (_own_refresh_tx, own_refresh) = tokio::sync::watch::channel(0);
    let mut timelines = crate::matrix::rooms::Timelines::new(
        client,
        event_tx,
        ignored,
        own_refresh,
        crate::matrix::people::OwnRoomNames::default(),
        left,
    );

    timelines
        .handle(MatrixCmd::OpenThread {
            room_id: room.to_owned(),
            root: root.to_owned(),
            generation: 1,
        })
        .await;
    assert!(
        timelines.paginator.is_some(),
        "opening an empty thread starts its first page"
    );
    // A follow-up `Paginate` from the UI coalesces into the running initial page
    // rather than issuing a second `/relations` request.
    timelines
        .handle(MatrixCmd::InThread {
            root: root.to_owned(),
            command: Box::new(MatrixCmd::Paginate {
                room_id: room.to_owned(),
                generation: 1,
            }),
        })
        .await;

    let mut saw_root = false;
    let mut saw_paginated = false;
    let mut seen_events = Vec::new();
    let waited = tokio::time::timeout(Duration::from_secs(15), async {
        while !(saw_root && saw_paginated) {
            let event = events.recv().await.expect("worker channel open");
            match &event {
                MatrixEvent::Timeline {
                    generation: 1,
                    messages,
                    reached_start,
                    ..
                } => {
                    let summary: Vec<_> = messages
                        .iter()
                        .map(|m| (m.body.clone(), m.item.clone(), m.state))
                        .collect();
                    seen_events.push(format!(
                        "Timeline(gen=1, reached_start={reached_start}, msgs={summary:?})"
                    ));
                    if messages.len() == 1
                        && messages[0].body == "start of the thread"
                        && messages[0].item == Some(ItemRef::Event(root.to_owned()))
                        && *reached_start
                    {
                        saw_root = true;
                    }
                }
                MatrixEvent::Paginated {
                    generation: 1,
                    reached_start,
                } => {
                    seen_events.push(format!("Paginated(gen=1, reached_start={reached_start})"));
                    if *reached_start {
                        saw_paginated = true;
                    }
                }
                other => seen_events.push(format!("{other:?}")),
            }
        }
    })
    .await;
    if waited.is_err() {
        let paths: Vec<_> = server
            .requests()
            .into_iter()
            .map(|r| format!("{} {}?{}", r.method, r.path, r.query))
            .collect();
        panic!(
            "opening an empty thread timed out: saw_root={saw_root} saw_paginated={saw_paginated} \
             relations_hits={} events={seen_events:?} requests={paths:?}",
            relations_hits.load(Ordering::SeqCst)
        );
    }
    assert_eq!(relations_hits.load(Ordering::SeqCst), 1);

    // Reopening the cached thread that already holds its root does not paginate again.
    timelines.handle(MatrixCmd::CloseRoom).await;
    timelines
        .handle(MatrixCmd::OpenThread {
            room_id: room.to_owned(),
            root: root.to_owned(),
            generation: 2,
        })
        .await;
    assert!(timelines.paginator.is_none());
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await.expect("worker channel open") {
                MatrixEvent::Timeline {
                    generation: 2,
                    messages,
                    reached_start: true,
                    ..
                } if messages.len() == 1 && messages[0].body == "start of the thread" => {
                    return;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("reopening the cached thread shows the root immediately");
    assert_eq!(relations_hits.load(Ordering::SeqCst), 1);
}

/// A page asked for under a generation that is not shown any more (the UI asked
/// before it heard of the switch) loads nothing and is answered at once. Paged, it
/// would hold the paginator, and the shown view's own request, coming next, would
/// never be answered: the UI would wait for older messages for good.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_asked_for_a_view_no_longer_shown_is_answered_at_once() {
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};

    let (a, b) = ("!pagea:localhost", "!pageb:localhost");
    let mut joined_a = fake::joined(false, vec![]);
    joined_a["timeline"]["events"] =
        serde_json::json!([said(a, "$a:localhost", fake::ME, "in a", None)]);
    let mut joined_b = fake::joined(false, vec![]);
    joined_b["timeline"]["events"] =
        serde_json::json!([said(b, "$b:localhost", fake::ME, "in b", None)]);
    let (server, _client, mut timelines, mut events, _watches) =
        opened_with(serde_json::json!({ a: joined_a, b: joined_b })).await;
    for (room, generation, body) in [(a, 1, "in a"), (b, 2, "in b")] {
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: room.to_owned(),
                generation,
            })
            .await;
        wait_for_timeline(&mut events, room, generation, body).await;
    }
    // Room A's page, asked for while it was shown, arrives after the switch to B.
    timelines
        .handle(MatrixCmd::Paginate {
            room_id: a.to_owned(),
            generation: 1,
        })
        .await;
    assert!(timelines.paginator.is_none(), "nothing is paged for it");
    let answered = std::iter::from_fn(|| events.try_recv().ok())
        .any(|event| matches!(event, MatrixEvent::Paginated { generation: 1, .. }));
    assert!(answered, "answered at once, with nothing loaded");

    // A page for the view shown before, still on its way when the switch came, is
    // given up for one of the view shown now: that one is answered.
    let earlier = crate::matrix::rooms::Paging::spawn(
        timelines.events.clone(),
        page_failed(1),
        std::future::pending::<MatrixEvent>(),
    );
    let earlier_ended = earlier.task.abort_handle();
    timelines.paginator = Some((1, earlier));
    timelines
        .handle(MatrixCmd::Paginate {
            room_id: b.to_owned(),
            generation: 2,
        })
        .await;
    assert!(matches!(timelines.paginator, Some((2, _))));
    tokio::time::timeout(Duration::from_secs(10), async {
        while !earlier_ended.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        loop {
            match events.recv().await {
                Some(MatrixEvent::Paginated { generation: 2, .. }) => return,
                Some(_) => {}
                None => panic!("the worker stopped"),
            }
        }
    })
    .await
    .expect("the earlier page was given up, and this one answered");
    drop(server);
}

/// Once a room is no longer joined (left via sync — including a `limited` leave update
/// carrying a new `prev_batch`, as Tuwunel sends — or marked left locally in
/// `LeftRooms`), forwarding stops without emitting a `TimelineReset`, `Paginate` and
/// `paging::backwards` send no `/messages` requests, and a room left mid-flight during
/// an empty-timeline first page does not retry `/messages`. A joined control room still
/// paginates normally.
#[tokio::test(flavor = "multi_thread")]
async fn paginating_or_syncing_a_left_room_sends_no_messages_request() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::room_id;

    let (left_sync, left_local, mid_flight, still_joined) = (
        "!pleft:localhost",
        "!pgone:localhost",
        "!pmid:localhost",
        "!pjoin:localhost",
    );
    let mk_joined = |rid: &str, ev: &str, prev_batch: &str| {
        let mut r = fake::joined(false, vec![]);
        r["timeline"]["limited"] = serde_json::json!(true);
        r["timeline"]["prev_batch"] = serde_json::json!(prev_batch);
        r["timeline"]["events"] = serde_json::json!([said(rid, ev, "@bob:localhost", "hi", None)]);
        r
    };
    let mut mid_room = fake::joined(false, vec![]);
    mid_room["timeline"]["limited"] = serde_json::json!(true);
    mid_room["timeline"]["prev_batch"] = serde_json::json!("pb_mid");
    mid_room["timeline"]["events"] = serde_json::json!([]);

    let initial_rooms = serde_json::json!({
        "join": {
            left_sync: mk_joined(left_sync, "$ev_pleft:localhost", "pb_left"),
            left_local: mk_joined(left_local, "$ev_pgone:localhost", "pb_gone"),
            mid_flight: mid_room,
            still_joined: mk_joined(still_joined, "$ev_pjoin:localhost", "pb_join"),
        }
    });
    let leave_now = Arc::new(AtomicBool::new(false));
    let leave_flag = leave_now.clone();
    let left = LeftRooms::default();
    let left_mid = left.clone();
    let server = fake::Server::answering(
        initial_rooms,
        Box::new(move |req| {
            if req.path.starts_with("/_matrix/client/v3/sync") && leave_flag.load(Ordering::SeqCst)
            {
                return Some(fake::Reply::Json(
                    serde_json::json!({
                        "next_batch": "s2",
                        "rooms": {
                            "leave": {
                                left_sync: {
                                    "state": { "events": [] },
                                    "timeline": {
                                        "limited": true,
                                        "prev_batch": "pb_after_leave",
                                        "events": [
                                            {
                                                "type": "m.room.member",
                                                "state_key": fake::ME,
                                                "sender": fake::ME,
                                                "event_id": "$ev_leave:localhost",
                                                "origin_server_ts": 2000,
                                                "content": { "membership": "leave" }
                                            }
                                        ]
                                    }
                                }
                            }
                        }
                    })
                    .to_string(),
                ));
            }
            if req.path.ends_with("/messages") {
                if req.path.contains(mid_flight) || req.path.contains("%21pmid%3Alocalhost") {
                    // Room becomes locally left while the first empty-timeline page fails:
                    // `page_back` must not send the `was_empty` retry.
                    left_mid.mark(room_id!("!pmid:localhost"));
                    return Some(fake::Reply::Status(
                        403,
                        serde_json::json!({
                            "errcode": "M_FORBIDDEN",
                            "error": "You don't have permission to view this room."
                        })
                        .to_string(),
                    ));
                }
                return Some(fake::Reply::Json(
                    serde_json::json!({ "chunk": [] }).to_string(),
                ));
            }
            None
        }),
    )
    .await;

    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) = live_timelines_of(client.clone(), &left);

    // 1. Open `!pleft:localhost` (forwarder active + timeline cached), then leave via a
    //    `limited` sync update carrying a fresh `prev_batch`.
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: left_sync.to_owned(),
            generation: 1,
        })
        .await;
    wait_for_timeline(&mut events, left_sync, 1, "hi").await;
    let left_timeline = timelines
        .timeline(left_sync)
        .await
        .expect("cached timeline");
    let left_forwarder = timelines
        .forwarder
        .as_ref()
        .expect("forwarder running")
        .abort_handle();
    while events.try_recv().is_ok() {}

    leave_now.store(true, Ordering::SeqCst);
    client
        .sync_once(SyncSettings::default().token("s1"))
        .await
        .expect("leave sync");
    assert_eq!(
        client
            .get_room(room_id!("!pleft:localhost"))
            .expect("left room known")
            .state(),
        matrix_sdk::RoomState::Left
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while !left_forwarder.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("forwarder stopped on leave");

    // The forwarder must not have emitted `TimelineReset` for the left room.
    while let Ok(ev) = events.try_recv() {
        assert!(
            !matches!(ev, MatrixEvent::TimelineReset { ref room_id, .. } if room_id == left_sync),
            "left room must not emit TimelineReset: {ev:?}"
        );
    }

    // `MatrixCmd::Paginate` and `paging::backwards` both return `reached_start = true`
    // without hitting `/messages`.
    timelines
        .handle(MatrixCmd::Paginate {
            room_id: left_sync.to_owned(),
            generation: 1,
        })
        .await;
    assert!(timelines.paginator.is_none());
    let left_answered = std::iter::from_fn(|| events.try_recv().ok()).any(|ev| {
        matches!(
            ev,
            MatrixEvent::Paginated {
                generation: 1,
                reached_start: true
            }
        )
    });
    assert!(left_answered, "left room Paginate must answer immediately");
    assert!(
        crate::matrix::rooms::paging::backwards(&left_timeline, crate::matrix::rooms::PAGE)
            .await
            .unwrap(),
        "paging::backwards must report reached_start on a left room"
    );

    // 2. Locally-left (`LeftRooms`) open room while SDK state is still Joined.
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: left_local.to_owned(),
            generation: 2,
        })
        .await;
    wait_for_timeline(&mut events, left_local, 2, "hi").await;
    while events.try_recv().is_ok() {}
    left.mark(room_id!("!pgone:localhost"));
    timelines
        .handle(MatrixCmd::Paginate {
            room_id: left_local.to_owned(),
            generation: 2,
        })
        .await;
    assert!(timelines.paginator.is_none());
    let gone_answered = std::iter::from_fn(|| events.try_recv().ok()).any(|ev| {
        matches!(
            ev,
            MatrixEvent::Paginated {
                generation: 2,
                reached_start: true
            }
        )
    });
    assert!(gone_answered, "locally left room Paginate must answer");

    // 3. Mid-flight leave during an empty-timeline first page: exactly one `/messages`
    //    attempt, no `was_empty` retry.
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: mid_flight.to_owned(),
            generation: 3,
        })
        .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                events.recv().await,
                Some(MatrixEvent::Timeline {
                    ref room_id,
                    generation: 3,
                    ..
                }) if room_id == mid_flight
            ) {
                return;
            }
        }
    })
    .await
    .expect("mid room opened");
    timelines
        .handle(MatrixCmd::Paginate {
            room_id: mid_flight.to_owned(),
            generation: 3,
        })
        .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                events.recv().await,
                Some(MatrixEvent::Paginated { generation: 3, .. })
            ) {
                return;
            }
        }
    })
    .await
    .expect("mid room paginated");

    // 4. Control: still-joined room sends `/messages`.
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: still_joined.to_owned(),
            generation: 4,
        })
        .await;
    wait_for_timeline(&mut events, still_joined, 4, "hi").await;
    timelines
        .handle(MatrixCmd::Paginate {
            room_id: still_joined.to_owned(),
            generation: 4,
        })
        .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            // The fake server answers `/messages` with `{"chunk":[]}` (missing Ruma's
            // required `start`), so `spawn_paginate` reports `PaginateFailed` without
            // falsely claiming `reached_start`.
            if matches!(
                events.recv().await,
                Some(MatrixEvent::PaginateFailed {
                    generation: 4,
                    newer: false
                })
            ) {
                return;
            }
        }
    })
    .await
    .expect("joined control room paginated");

    let requests = server.requests();
    let message_reqs = |rid: &str, enc: &str| -> Vec<String> {
        requests
            .iter()
            .filter(|r| {
                r.path.ends_with("/messages") && (r.path.contains(rid) || r.path.contains(enc))
            })
            .map(|r| format!("{}?{}", r.path, r.query))
            .collect()
    };
    assert!(
        message_reqs(left_sync, "%21pleft%3Alocalhost").is_empty(),
        "sync-left room must send no /messages: {:?}",
        message_reqs(left_sync, "%21pleft%3Alocalhost")
    );
    assert!(
        message_reqs(left_local, "%21pgone%3Alocalhost").is_empty(),
        "locally-left room must send no /messages: {:?}",
        message_reqs(left_local, "%21pgone%3Alocalhost")
    );
    assert_eq!(
        message_reqs(mid_flight, "%21pmid%3Alocalhost").len(),
        1,
        "mid-flight left room must not retry /messages: {:?}",
        message_reqs(mid_flight, "%21pmid%3Alocalhost")
    );
    assert!(
        !message_reqs(still_joined, "%21pjoin%3Alocalhost").is_empty(),
        "joined control room must paginate via /messages"
    );

    timelines.stop().await;
    drop(server);
}

/// A request for newer messages for a view that is not the one shown is answered at
/// once, as done, even while a page of newer messages is loading: it is not taken
/// for one that page answers.
#[tokio::test(flavor = "multi_thread")]
async fn newer_messages_asked_for_a_view_no_longer_shown_are_answered_at_once() {
    use crate::matrix::{MatrixCmd, MatrixEvent};

    let (server, _client, mut timelines, mut events, _watches) =
        opened_with(serde_json::json!({})).await;
    timelines.forward_paginator = Some(crate::matrix::rooms::Paging::spawn(
        timelines.events.clone(),
        page_failed(1),
        std::future::pending::<MatrixEvent>(),
    ));
    timelines
        .handle(MatrixCmd::PaginateForwards {
            room_id: "!gone:localhost".to_owned(),
            generation: 1,
        })
        .await;
    let answered = std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
        matches!(
            event,
            MatrixEvent::PaginatedForwards {
                generation: 1,
                reached_end: true
            }
        )
    });
    assert!(answered, "answered at once, with nothing loaded");
    drop(server);
}
