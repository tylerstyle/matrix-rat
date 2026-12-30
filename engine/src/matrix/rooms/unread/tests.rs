use std::time::Duration;

use matrix_sdk::config::SyncSettings;

use crate::matrix::rooms::tests::{
    fake_client_with_cache, live_timelines_of, said, wait_for_timeline,
};
use crate::matrix::{MatrixCmd, MatrixEvent, spawn};
use crate::paths::Paths;

/// The "marked as unread" requests go out one after the other; one that a
/// server answers with "slow down, for ten minutes" ends after its budget, says so,
/// and the next goes out. Before, the SDK waited the ten minutes (and then again), and
/// every mark behind it with it.
#[tokio::test(flavor = "multi_thread")]
async fn a_mark_the_server_holds_back_does_not_hold_up_the_next() {
    use serde_json::json;

    use super::super::{MatrixEvent, UnreadFlags};
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;

    let rooms = json!({ "join": {
        "!slow:localhost": fake::joined(false, vec![]),
        "!fast:localhost": fake::joined(false, vec![]),
    } });
    let server = fake::Server::answering(
        rooms,
        Box::new(|request| {
            (request.method == "PUT"
                && request.path.contains("account_data")
                && request.path.contains("slow"))
            .then(|| {
                fake::Reply::Status(
                    429,
                    r#"{"errcode":"M_LIMIT_EXCEEDED","error":"slow down","retry_after_ms":600000}"#
                        .to_owned(),
                )
            })
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let room = |id: &str| {
        client
            .get_room(<&matrix_sdk::ruma::RoomId>::try_from(id).unwrap())
            .unwrap()
    };
    let (events, mut told) = crate::matrix::matrix_event_channel();
    let flags = UnreadFlags::start_within(events, LeftRooms::default(), Duration::from_secs(1));
    flags.set(room("!slow:localhost"), true);
    flags.set(room("!fast:localhost"), true);

    let marks = |server: &fake::Server, room: &str| {
        server
            .requests()
            .iter()
            .filter(|request| {
                request.method == "PUT"
                    && request.path.contains("account_data")
                    && request.path.contains(room)
            })
            .count()
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while marks(&server, "fast") == 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the next mark goes out after the budget of the one held back");
    assert_eq!(marks(&server, "slow"), 1, "no second try within the budget");
    match told.try_recv() {
        Ok(MatrixEvent::ActionFailed(text)) => {
            assert_eq!(
                text,
                "Could not mark the room as unread: the server did not answer in time"
            );
        }
        other => panic!("{other:?}"),
    }
    flags.stop();
}

/// Leaving a room (via sync or locally in `LeftRooms`, or while `m.read` is in flight)
/// and invited rooms must never trigger read receipts (`m.read` / `m.fully_read`) or
/// `m.marked_unread` account-data requests (which servers answer with 403 Forbidden).
#[tokio::test(flavor = "multi_thread")]
async fn marking_a_room_not_joined_sends_no_receipts() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::room_id;

    let (left_sync, invited, left_local, mid_flight, still_joined) = (
        "!left:localhost",
        "!invited:localhost",
        "!gone:localhost",
        "!mid:localhost",
        "!joined:localhost",
    );
    let mk_joined = |rid: &str, ev: &str| {
        let mut r = fake::joined(false, vec![]);
        r["timeline"]["events"] = serde_json::json!([said(rid, ev, "@bob:localhost", "hi", None)]);
        r
    };
    let initial_rooms = serde_json::json!({
        "join": {
            left_sync: mk_joined(left_sync, "$ev_left:localhost"),
            left_local: mk_joined(left_local, "$ev_gone:localhost"),
            mid_flight: mk_joined(mid_flight, "$ev_mid:localhost"),
            still_joined: mk_joined(still_joined, "$ev_joined:localhost"),
        },
        "invite": {
            invited: {
                "invite_state": {
                    "events": [
                        {
                            "type": "m.room.member",
                            "state_key": fake::ME,
                            "sender": "@bob:localhost",
                            "content": { "membership": "invite" }
                        }
                    ]
                }
            }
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
                                    "timeline": { "events": [] }
                                }
                            }
                        }
                    })
                    .to_string(),
                ));
            }
            // Simulate leaving `!mid:localhost` while its `m.read` receipt is in flight:
            // `m.fully_read` must not go out after `m.read` returns.
            if req.method == "POST"
                && (req.path.contains(mid_flight) || req.path.contains("%21mid%3Alocalhost"))
                && req.path.contains("/receipt/m.read/")
            {
                left_mid.mark(room_id!("!mid:localhost"));
            }
            None
        }),
    )
    .await;

    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) = live_timelines_of(client.clone(), &left);

    // Open and cache timelines for every joined room before leaving any of them.
    for (gen_id, room) in [
        (1, left_sync),
        (2, left_local),
        (3, mid_flight),
        (4, still_joined),
    ] {
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: room.to_owned(),
                generation: gen_id,
            })
            .await;
        wait_for_timeline(&mut events, room, gen_id, "hi").await;
    }

    // 1. Move `!left:localhost` to `RoomState::Left` via sync.
    leave_now.store(true, Ordering::SeqCst);
    client
        .sync_once(SyncSettings::default().token("s1"))
        .await
        .expect("leave sync");
    assert_eq!(
        client
            .get_room(room_id!("!left:localhost"))
            .expect("left room known")
            .state(),
        matrix_sdk::RoomState::Left
    );

    // 2. Mark `!gone:localhost` left locally while its SDK state is still Joined.
    left.mark(room_id!("!gone:localhost"));

    // Send MarkRead + SetUnread for all non-joined / left / mid-flight / joined rooms.
    for room in [left_sync, invited, left_local, mid_flight, still_joined] {
        timelines
            .handle(MatrixCmd::MarkRead {
                room_id: room.to_owned(),
                public: true,
            })
            .await;
    }
    timelines
        .handle(MatrixCmd::SetUnread {
            room_id: left_sync.to_owned(),
            unread: true,
        })
        .await;

    // Wait for all spawned receipt actions to finish.
    tokio::time::timeout(Duration::from_secs(10), async {
        while timelines.actions.join_next().await.is_some() {}
    })
    .await
    .expect("actions drained");
    // Give the UnreadFlags queue task a turn if anything had been queued.
    tokio::time::sleep(Duration::from_millis(50)).await;
    // Drain any accidental ActionFailed from SetUnread on left room.
    while let Ok(ev) = events.try_recv() {
        assert!(
            !matches!(ev, MatrixEvent::ActionFailed(_)),
            "unexpected failure: {ev:?}"
        );
    }

    let requests = server.requests();
    let receipt_paths = |rid: &str, enc: &str| -> Vec<String> {
        requests
            .iter()
            .filter(|r| {
                r.path.contains("/receipt/") && (r.path.contains(rid) || r.path.contains(enc))
            })
            .map(|r| r.path.clone())
            .collect()
    };
    let unread_paths = |rid: &str, enc: &str| -> Vec<String> {
        requests
            .iter()
            .filter(|r| {
                r.path.contains("m.marked_unread") && (r.path.contains(rid) || r.path.contains(enc))
            })
            .map(|r| r.path.clone())
            .collect()
    };

    // Sync-left, invited, and locally-left rooms must send zero receipts or unread marks.
    assert!(
        receipt_paths(left_sync, "%21left%3Alocalhost").is_empty(),
        "left room sent receipts: {:?}",
        receipt_paths(left_sync, "%21left%3Alocalhost")
    );
    assert!(
        unread_paths(left_sync, "%21left%3Alocalhost").is_empty(),
        "left room sent m.marked_unread: {:?}",
        unread_paths(left_sync, "%21left%3Alocalhost")
    );
    assert!(
        receipt_paths(invited, "%21invited%3Alocalhost").is_empty(),
        "invited room sent receipts: {:?}",
        receipt_paths(invited, "%21invited%3Alocalhost")
    );
    assert!(
        receipt_paths(left_local, "%21gone%3Alocalhost").is_empty(),
        "locally left room sent receipts: {:?}",
        receipt_paths(left_local, "%21gone%3Alocalhost")
    );

    // Room left while `m.read` was in flight sent `m.read` only, never `m.fully_read`.
    let mid_receipts = receipt_paths(mid_flight, "%21mid%3Alocalhost");
    assert!(
        mid_receipts.iter().any(|p| p.contains("/receipt/m.read/")),
        "expected initial m.read on mid-flight room: {mid_receipts:?}"
    );
    assert!(
        !mid_receipts
            .iter()
            .any(|p| p.contains("/receipt/m.fully_read/")),
        "must not send m.fully_read once room is left: {mid_receipts:?}"
    );

    // Control: joined room sends both `m.read` and `m.fully_read`.
    let joined_receipts = receipt_paths(still_joined, "%21joined%3Alocalhost");
    assert!(
        joined_receipts
            .iter()
            .any(|p| p.contains("/receipt/m.read/"))
            && joined_receipts
                .iter()
                .any(|p| p.contains("/receipt/m.fully_read/")),
        "joined room must send both m.read and m.fully_read: {joined_receipts:?}"
    );

    timelines.stop().await;
    drop(server);
}

/// The server leaves out what is hidden where a timeline pages back, so that has nothing.
/// Marked as read with others, the room is remembered as read up to there all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_room_without_a_visible_message_is_remembered_as_read_here() {
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, left::LeftRooms};

    let room = "!quiet:localhost";
    let hidden = serde_json::json!({
        "type": "x.hidden",
        "event_id": "$hidden",
        "room_id": room,
        "sender": "@bob:localhost",
        "origin_server_ts": 1_000,
        "content": {},
    });
    let page = |chunk| serde_json::json!({ "start": "s", "chunk": chunk }).to_string();
    let pages = [
        page(serde_json::json!([])),
        page(serde_json::json!([hidden])),
    ];
    let asked = std::sync::atomic::AtomicUsize::new(0);
    let server = fake::Server::answering(
        serde_json::json!({ "join": { room: fake::joined(false, vec![]) } }),
        Box::new(move |request| {
            request.path.ends_with("/messages").then(|| {
                let n = asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                fake::Reply::Json(pages[n.min(1)].clone())
            })
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, _events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    timelines
        .handle(MatrixCmd::MarkRoomsRead {
            room_ids: vec![room.to_owned()],
            public: false,
        })
        .await;
    let sent = async {
        while !server
            .requests()
            .iter()
            .any(|r| r.path.contains("/receipt/"))
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), sent)
        .await
        .expect("no receipt");
    let raw = matrix_sdk::ruma::serde::Raw::new(&hidden).unwrap();
    let events =
        [matrix_sdk::deserialized_responses::TimelineEvent::from_plaintext(raw.cast_unchecked())];
    let hidden = matrix_sdk::ruma::event_id!("$hidden");
    let room = matrix_sdk::ruma::room_id!("!quiet:localhost");
    assert!(timelines.read_here.covers(&events, room, None, hidden));
}

#[test]
fn an_unread_mark_is_only_skipped_when_nothing_speaks_against_it() {
    let needs = crate::matrix::rooms::UnreadFlags::needs_request;
    // Known to be that way: nothing to do.
    assert!(!needs(false, None, false));
    assert!(!needs(true, Some(true), true));
    // Marked here a moment ago, the sync still says otherwise, and now the room
    // is opened: the mark must be taken back.
    assert!(needs(false, Some(true), false));
    // We took the mark back, the sync confirmed it, then another client marked
    // the room: reading it here must take that mark back too.
    assert!(needs(true, Some(false), false));
    // And the other way round.
    assert!(needs(false, Some(true), true));
    assert!(needs(false, None, true));
}

/// Mentions waiting in rooms the app has never seen count, also on a server that
/// sends no membership of our own with a room (Continuwuity 26.11 ignores sliding
/// sync's `$ME`). There the SDK finds no notification rules for what comes with the
/// room in the first answer, and the membership `OwnMembers` fetches comes too late
/// for it: the mention stayed uncounted (in the browser the second of two new rooms
/// showed no badge). Here the rooms are made, and Bob mentions Alice in each, before
/// Alice's app logs in, so its first answer brings both with the mention as the
/// newest message.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn mentions_in_rooms_new_to_the_app_count() {
    use matrix_sdk::ruma::api::client::room::{Visibility, create_room::v3 as create_room};
    use matrix_sdk::ruma::events::Mentions;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let login = |user: &'static str, password: &'static str| {
        let homeserver = homeserver.clone();
        async move {
            let client = matrix_sdk::Client::builder()
                .homeserver_url(&homeserver)
                .build()
                .await
                .unwrap();
            client
                .matrix_auth()
                .login_username(user, password)
                .initial_device_display_name("matrix-rat new rooms mention test")
                .send()
                .await
                .unwrap();
            client
        }
    };
    // Alice on another device makes the rooms; Bob joins and mentions her.
    let maker = login("alice", "alicepass").await;
    let bob = login("bob", "bobpass").await;
    let alice_id = maker.user_id().unwrap().to_owned();
    let bob_id = bob.user_id().unwrap().to_owned();
    let mut room_ids = Vec::new();
    for name in ["New Rooms Mention One", "New Rooms Mention Two"] {
        let mut request = create_room::Request::new();
        request.name = Some(name.to_owned());
        request.preset = Some(create_room::RoomPreset::PublicChat);
        request.visibility = Visibility::Private;
        request.invite = vec![bob_id.clone()];
        let room_id = maker
            .create_room(request)
            .await
            .unwrap()
            .room_id()
            .to_owned();
        let bob_room = bob.join_room_by_id(&room_id).await.unwrap();
        bob_room
            .send(
                RoomMessageEventContent::text_plain(format!("{alice_id} ping {name}"))
                    .add_mentions(Mentions::with_user_ids([alice_id.clone()])),
            )
            .await
            .unwrap();
        room_ids.push(room_id);
    }

    let root = std::env::temp_dir().join(format!("matrix-rat-new-mentions-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver: homeserver.clone(),
        username: "alice".to_owned(),
        password: "alicepass".to_owned().into(),
    });
    let mut seen: Vec<Option<(u64, u64, bool)>> = Vec::new();
    let both = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) => {
                    seen = room_ids
                        .iter()
                        .map(|id| {
                            rooms
                                .iter()
                                .find(|room| room.id == id.as_str())
                                .map(|room| (room.mentions, room.notifications, room.unread))
                        })
                        .collect();
                    if seen.iter().all(|room| room.is_some_and(|(n, _, _)| n > 0)) {
                        break;
                    }
                }
                _ => {}
            }
        }
    })
    .await;

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    for room_id in &room_ids {
        for client in [&maker, &bob] {
            if let Some(room) = client.get_room(room_id) {
                let _ = room.leave().await;
                let _ = room.forget().await;
            }
        }
    }
    let _ = maker.matrix_auth().logout().await;
    let _ = bob.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
    // Each once: one mention, one notification (counted by the SDK on a server that
    // sends our membership along, here on one that does not).
    assert!(
        both.is_ok() && seen.iter().all(|room| *room == Some((1, 1, true))),
        "each mention should count once; (mentions, notifications, unread) per room, \
         None = not listed: {seen:?}"
    );
}

/// The first sync after a login brings only the newest messages of a room. A mention
/// further up was made before the login and is still counted: the app fetches back to
/// what was read last.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn mentions_from_before_a_fresh_login_are_counted() {
    use matrix_sdk::ruma::api::client::receipt::create_receipt::v3::ReceiptType;
    use matrix_sdk::ruma::api::client::room::create_room::v3 as create_room;
    use matrix_sdk::ruma::events::Mentions;
    use matrix_sdk::ruma::events::receipt::ReceiptThread;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent as Text;

    /// More than the first sync brings (20).
    const LATER: u64 = 30;

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let login = |user: &'static str, password: &'static str| {
        let homeserver = homeserver.clone();
        async move {
            let client = matrix_sdk::Client::builder()
                .homeserver_url(&homeserver)
                .build()
                .await
                .unwrap();
            client
                .matrix_auth()
                .login_username(user, password)
                .initial_device_display_name("matrix-rat early mentions")
                .send()
                .await
                .unwrap();
            client
        }
    };
    let maker = login("alice", "alicepass").await;
    let bob = login("bob", "bobpass").await;
    let alice_id = maker.user_id().unwrap().to_owned();
    let bob_id = bob.user_id().unwrap().to_owned();
    let mut rooms = Vec::new();
    for (name, mentions) in [
        ("@room", Mentions::with_room_mention()),
        ("her name", Mentions::with_user_ids([alice_id])),
    ] {
        let mut request = create_room::Request::new();
        request.name = Some(format!("early mention: {name}"));
        request.preset = Some(create_room::RoomPreset::PublicChat);
        request.invite = vec![bob_id.clone()];
        // Whoever mentions everyone needs the power for it.
        request.power_level_content_override = Some(
            matrix_sdk::ruma::serde::Raw::new(&serde_json::json!({
                "users": { bob_id.as_str(): 100 }
            }))
            .unwrap()
            .cast_unchecked(),
        );
        let id = maker
            .create_room(request)
            .await
            .unwrap()
            .room_id()
            .to_owned();
        let room = bob.join_room_by_id(&id).await.unwrap();
        let first = room.send(Text::text_plain("first")).await.unwrap();
        let _ = maker.sync_once(SyncSettings::default()).await.unwrap();
        maker
            .get_room(&id)
            .unwrap()
            .send_single_receipt(
                ReceiptType::Read,
                ReceiptThread::Unthreaded,
                first.response.event_id,
            )
            .await
            .unwrap();
        room.send(Text::text_plain("look here").add_mentions(mentions))
            .await
            .unwrap();
        for n in 0..LATER {
            room.send(Text::text_plain(format!("later {n}")))
                .await
                .unwrap();
        }
        rooms.push(id);
    }

    let root = std::env::temp_dir().join(format!("matrix-rat-early-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    // As the app starts it: `serve` has no room list to count for.
    let (handle, mut events) = crate::matrix::spawn_app(paths, false);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username: "alice".to_owned(),
        password: "alicepass".to_owned().into(),
    });
    // One mention, and every message after the one that was read.
    let mut counted = vec![None; rooms.len()];
    let all = tokio::time::timeout(Duration::from_secs(60), async {
        while counted.iter().any(|counts| *counts != Some((1, LATER + 1))) {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::Rooms(list) => {
                    for (id, counts) in rooms.iter().zip(&mut counted) {
                        *counts = list
                            .iter()
                            .find(|room| room.id == id.as_str())
                            .map(|room| (room.mentions, room.notifications));
                    }
                }
                _ => {}
            }
        }
    })
    .await;

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    for id in &rooms {
        for client in [&maker, &bob] {
            if let Some(room) = client.get_room(id) {
                let _ = room.leave().await;
                let _ = room.forget().await;
            }
        }
    }
    let _ = maker.matrix_auth().logout().await;
    let _ = bob.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
    assert!(
        all.is_ok(),
        "(mentions, messages) of the rooms: {counted:?}"
    );
}

/// "Marked as unread" is shared between the clients of an account: a mark set by
/// another client of the test user shows in the worker's room list and one set
/// through the worker shows in the other client, and likewise when taken back.
/// Marking a room as read takes the mark back too, and moves the read marker
/// (`m.fully_read`), which is where the "new" line of the next visit comes from.
/// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn a_room_marked_unread_shows_in_the_users_other_clients() {
    use std::time::Duration;

    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::RoomId;
    use matrix_sdk::ruma::events::fully_read::FullyReadEventContent;
    use matrix_sdk::{Client, Room};

    use crate::matrix::MatrixEvent;
    use crate::model::ItemRef;
    use crate::paths::Paths;

    let var = |name: &str| std::env::var(name).ok();
    let homeserver =
        var("MATRIX_RAT_TEST_HOMESERVER").unwrap_or_else(|| "http://127.0.0.1:6167".into());
    let username = var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

    // The same user in another client.
    let other = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .expect("client");
    other
        .matrix_auth()
        .login_username(&username, &password)
        .initial_device_display_name("matrix-rat unread test")
        .send()
        .await
        .expect("login of the second client");
    let quick = || SyncSettings::default().timeout(Duration::from_secs(1));
    other.sync_once(quick()).await.expect("sync");

    let root = std::env::temp_dir().join(format!("matrix-rat-unread-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    // With the app's options: the read-receipt backfill runs, as for users.
    let (handle, mut events) = crate::matrix::spawn_app(paths, false);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });

    // Waits for a room list in which the room is marked or not, as wanted.
    // `None` for the room: any joined room that both clients know.
    async fn listed(
        events: &mut crate::matrix::MatrixEventRx,
        other: &Client,
        room_id: Option<&str>,
        marked: bool,
    ) -> String {
        let wait = async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms) => {
                        let found = rooms.iter().find(|summary| match room_id {
                            Some(id) => summary.id == id,
                            None => {
                                !summary.is_pending()
                                    && RoomId::parse(&summary.id)
                                        .ok()
                                        .and_then(|id| other.get_room(&id))
                                        .is_some_and(|room| {
                                            room.state() == matrix_sdk::RoomState::Joined
                                        })
                            }
                        });
                        if let Some(summary) = found
                            && (room_id.is_none() || summary.marked_unread == marked)
                        {
                            return summary.id.clone();
                        }
                    }
                    _ => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(30), wait)
            .await
            .unwrap_or_else(|_| panic!("the room list never said marked: {marked}"))
    }

    // Syncs the other client until it sees the room marked or not, as wanted.
    async fn seen(other: &Client, room: &Room, marked: bool) {
        let quick = SyncSettings::default().timeout(Duration::from_secs(1));
        for _ in 0..30 {
            other.sync_once(quick.clone()).await.expect("sync");
            if room.is_marked_unread() == marked {
                return;
            }
        }
        panic!("the other client never saw marked: {marked}");
    }

    let room_id = listed(&mut events, &other, None, false).await;
    let other_room = other.get_room(&RoomId::parse(&room_id).unwrap()).unwrap();
    // Start from a room that is not marked, whatever an earlier run left.
    other_room.set_unread_flag(false).await.expect("unmark");
    seen(&other, &other_room, false).await;
    listed(&mut events, &other, Some(&room_id), false).await;

    // Marked in the other client: the worker's room list says so.
    other_room.set_unread_flag(true).await.expect("mark");
    listed(&mut events, &other, Some(&room_id), true).await;
    // Taken back through the worker: the other client sees it gone.
    handle.send(MatrixCmd::SetUnread {
        room_id: room_id.clone(),
        unread: false,
    });
    seen(&other, &other_room, false).await;
    listed(&mut events, &other, Some(&room_id), false).await;

    // Marked through the worker: the other client sees it, and so does the list.
    handle.send(MatrixCmd::SetUnread {
        room_id: room_id.clone(),
        unread: true,
    });
    seen(&other, &other_room, true).await;
    listed(&mut events, &other, Some(&room_id), true).await;
    // Taken back there. (The other client goes by what its last sync said, so
    // it syncs before it is asked for the next change.)
    other_room.set_unread_flag(false).await.expect("unmark");
    listed(&mut events, &other, Some(&room_id), false).await;
    seen(&other, &other_room, false).await;

    // Marking many rooms as read takes the mark back as well, without the room
    // being open; a room that is not known is passed over.
    other_room.set_unread_flag(true).await.expect("mark");
    listed(&mut events, &other, Some(&room_id), true).await;
    handle.send(MatrixCmd::MarkRoomsRead {
        room_ids: vec!["!nowhere:example.org".into(), room_id.clone()],
        public: false,
    });
    seen(&other, &other_room, false).await;
    listed(&mut events, &other, Some(&room_id), false).await;

    // Marked once more, and then read here: a message is sent first, so that
    // there is a newest message that is known for certain.
    other_room.set_unread_flag(true).await.expect("mark");
    listed(&mut events, &other, Some(&room_id), true).await;
    let text = format!("unread test {}", std::process::id());
    handle.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 1,
    });
    handle.send(MatrixCmd::Send {
        send: 0,
        room_id: room_id.clone(),
        message: crate::format::parse(&text),
        reply_to: None,
    });
    let sent = async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Timeline { messages, .. } => {
                    let ours = messages.iter().find(|m| m.body == text);
                    if let Some(ItemRef::Event(id)) = ours.and_then(|m| m.item.as_ref()) {
                        return id.clone();
                    }
                }
                MatrixEvent::ActionFailed(err) => panic!("{err}"),
                _ => {}
            }
        }
    };
    let newest = tokio::time::timeout(Duration::from_secs(30), sent)
        .await
        .expect("our message was not sent");
    handle.send(MatrixCmd::MarkRead {
        room_id: room_id.clone(),
        public: false,
    });
    seen(&other, &other_room, false).await;
    listed(&mut events, &other, Some(&room_id), false).await;
    // The read marker is on the newest message, for all clients of the user.
    // (Our message counts as the room's newest once the server has sent it
    // back; marking again until then is what reading on does in the app.)
    let mut marker = None;
    for _ in 0..30 {
        handle.send(MatrixCmd::MarkRead {
            room_id: room_id.clone(),
            public: false,
        });
        other.sync_once(quick()).await.expect("sync");
        marker = other_room
            .account_data_static::<FullyReadEventContent>()
            .await
            .expect("account data")
            .and_then(|raw| raw.deserialize().ok())
            .map(|event| event.content.event_id.to_string());
        if marker.as_deref() == Some(newest.as_str()) {
            break;
        }
    }
    assert_eq!(marker.as_deref(), Some(newest.as_str()));

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = other.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}

/// Where the "new" line comes from: the timeline carries a read marker in front
/// of what someone else wrote since the room was last marked as read, also when
/// the room is opened afresh; marking the room as read takes it away.
/// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn the_read_marker_stands_before_what_was_not_read() {
    use matrix_sdk::Client;
    use matrix_sdk::ruma::RoomId;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    use crate::model::{Message, MsgKind};

    let var = |name: &str| std::env::var(name).ok();
    let homeserver =
        var("MATRIX_RAT_TEST_HOMESERVER").unwrap_or_else(|| "http://127.0.0.1:6167".into());
    let username = var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let other_name = var("MATRIX_RAT_TEST_USER2").unwrap_or_else(|| "bob".into());
    let other_password = var("MATRIX_RAT_TEST_PASSWORD2").unwrap_or_else(|| "bobpass".into());

    let other = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .expect("client");
    other
        .matrix_auth()
        .login_username(&other_name, &other_password)
        .initial_device_display_name("matrix-rat marker test")
        .send()
        .await
        .expect("login of the second user");
    other
        .sync_once(SyncSettings::default())
        .await
        .expect("sync");

    let root = std::env::temp_dir().join(format!("matrix-rat-marker-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    // With the app's options: the read-receipt backfill runs, as for users.
    let (handle, mut events) = crate::matrix::spawn_app(paths, false);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });

    // A room both have joined, without encryption (the other client is a plain
    // one and could not write there). By then the worker has also said that the
    // first sync is through.
    let find_room = async {
        let mut caught_up = false;
        let mut found = None;
        loop {
            if let (true, Some(room_id)) = (caught_up, &found) {
                return String::clone(room_id);
            }
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::CaughtUp => {
                    assert!(!caught_up, "reported twice");
                    caught_up = true;
                }
                MatrixEvent::Rooms(rooms) => {
                    let shared = rooms.iter().find(|summary| {
                        !summary.is_pending()
                            && RoomId::parse(&summary.id)
                                .ok()
                                .and_then(|id| other.get_room(&id))
                                .is_some_and(|room| {
                                    room.state() == matrix_sdk::RoomState::Joined
                                        && !room.encryption_state().is_encrypted()
                                })
                    });
                    if let Some(summary) = shared {
                        found = Some(summary.id.clone());
                    }
                }
                _ => {}
            }
        }
    };
    let room_id = tokio::time::timeout(Duration::from_secs(30), find_room)
        .await
        .expect("no unencrypted room that both users have joined, or no word of the first sync");
    let other_room = other.get_room(&RoomId::parse(&room_id).unwrap()).unwrap();

    // Waits for messages of the room, as asked for with `generation`, that
    // `check` accepts.
    async fn until<T>(
        events: &mut crate::matrix::MatrixEventRx,
        generation: u64,
        what: &str,
        check: impl Fn(&[Message]) -> Option<T>,
    ) -> T {
        let wait = async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Timeline {
                        messages,
                        generation: of,
                        ..
                    } if of == generation => {
                        if let Some(found) = check(&messages) {
                            return found;
                        }
                    }
                    MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    _ => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(30), wait)
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
    }
    let markers = |messages: &[Message]| {
        messages
            .iter()
            .filter(|m| m.kind == MsgKind::ReadMarker)
            .count()
    };

    // We write and have read everything.
    let run = std::process::id();
    let ours = format!("marker test {run}: ours");
    handle.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 1,
    });
    handle.send(MatrixCmd::Send {
        send: 0,
        room_id: room_id.clone(),
        message: crate::format::parse(&ours),
        reply_to: None,
    });
    until(&mut events, 1, "our message to be sent", |messages| {
        let sent = messages.iter().find(|m| m.body == ours)?;
        matches!(sent.item, Some(crate::model::ItemRef::Event(_))).then_some(())
    })
    .await;
    handle.send(MatrixCmd::MarkRead {
        room_id: room_id.clone(),
        public: false,
    });

    // Reading is not answered: give it the time to reach the server, or what
    // comes next would be read along with the rest.
    tokio::time::sleep(Duration::from_secs(2)).await;

    // The other user writes twice: the marker stands right before the first.
    let first = format!("marker test {run}: first");
    let second = format!("marker test {run}: second");
    for text in [&first, &second] {
        other_room
            .send(RoomMessageEventContent::text_plain(text.as_str()))
            .await
            .expect("message of the second user");
    }
    let before_first = |messages: &[Message]| {
        let at = messages.iter().position(|m| m.body == first)?;
        messages.iter().find(|m| m.body == second)?;
        (at > 0 && messages[at - 1].kind == MsgKind::ReadMarker && markers(messages) == 1)
            .then_some(())
    };
    until(&mut events, 1, "the marker before the news", before_first).await;

    // Opened afresh (as after going to another room and back), the first thing
    // the worker sends has it there as well: that is what the app places its
    // "new" line by.
    handle.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 2,
    });
    let at_once = until(&mut events, 2, "the room's messages", |messages| {
        Some(before_first(messages).is_some())
    })
    .await;
    assert!(at_once, "the first update after opening had no marker");

    // Read: the marker goes (to the end, where it is not shown).
    handle.send(MatrixCmd::MarkRead {
        room_id: room_id.clone(),
        public: false,
    });
    until(&mut events, 2, "the marker to go", |messages| {
        (markers(messages) == 0).then_some(())
    })
    .await;
    handle.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 3,
    });
    let gone = until(&mut events, 3, "the room's messages", |messages| {
        Some(markers(messages) == 0)
    })
    .await;
    assert!(gone, "a marker though everything was read");

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = other.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}

/// The browser gives no request up by itself: a room the server says nothing of kept all behind it
/// from being marked, and the user from hearing of it.
#[tokio::test]
async fn a_room_the_server_does_not_answer_for_does_not_keep_the_others_unread() {
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;

    let mut open = fake::joined(false, vec![]);
    open["timeline"]["events"] = serde_json::json!([said(
        "!open:localhost",
        "$new",
        "@bob:localhost",
        "hello",
        None
    )]);
    let rooms = serde_json::json!({ "join": {
        "!silent:localhost": fake::joined(false, vec![]),
        "!open:localhost": open,
    } });
    let server = fake::Server::answering(
        rooms,
        Box::new(|request| {
            let silent = request.path.contains("silent");
            silent.then_some(fake::Reply::Never)
        }),
    )
    .await;
    let client = fake::waiting_client(&server).await;
    let [silent, open] = ["!silent:localhost", "!open:localhost"].map(|id| {
        let id = <&matrix_sdk::ruma::RoomId>::try_from(id).unwrap();
        client.get_room(id).unwrap()
    });
    // Opened before, with its message: opening it takes the SDK a while.
    let shown = std::sync::Arc::new(
        super::room_timeline(&crate::matrix::direct::Door::default(), &open)
            .await
            .unwrap(),
    );
    let came = async {
        while shown.latest_event_id().await.is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), came)
        .await
        .expect("no message");
    let rooms = vec![(silent, None), (open, Some(shown))];
    let (events, _told) = crate::matrix::matrix_event_channel();
    let left = LeftRooms::default();
    let (flags, read_here) = (
        super::UnreadFlags::start(events, left.clone()),
        Default::default(),
    );
    let door = crate::matrix::direct::Door::default();
    let marking = super::mark_rooms_read(
        &door,
        rooms,
        super::receipt_type(false),
        &flags,
        &left,
        &read_here,
        Duration::from_secs(2),
    );
    let failed = tokio::time::timeout(Duration::from_secs(20), marking).await;
    let asked: Vec<_> = server.requests().iter().map(|r| r.path.clone()).collect();
    let receipt = |path: &String| path.contains("open") && path.contains("/receipt/");
    assert!(asked.iter().any(receipt), "not marked: {asked:?}");
    assert_eq!(failed.expect("held up"), 1);
}

/// None can be opened there, and with many of them it would take minutes to say so.
#[tokio::test]
async fn whoever_marks_all_rooms_as_read_waits_for_none_of_them_behind_the_write_fence() {
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;

    let rooms = serde_json::json!({ "join": {
        "!one:localhost": fake::joined(false, vec![]),
        "!two:localhost": fake::joined(false, vec![]),
    } });
    let server = fake::Server::start(rooms).await;
    let client = fake::waiting_client(&server).await;
    let rooms = client.joined_rooms().into_iter();
    let rooms: Vec<_> = rooms.map(|room| (room, None)).collect();
    let (events, _told) = crate::matrix::matrix_event_channel();
    let (left, read_here) = (LeftRooms::default(), Default::default());
    let flags = super::UnreadFlags::start(events, left.clone());
    let fence = tokio::sync::watch::Sender::new(true);
    let door = crate::matrix::direct::Door::behind(&fence);
    let marking = super::mark_rooms_read(
        &door,
        rooms,
        super::receipt_type(false),
        &flags,
        &left,
        &read_here,
        Duration::from_secs(60),
    );
    let failed = tokio::time::timeout(Duration::from_secs(20), marking).await;
    assert_eq!(failed.expect("it waits for the fence"), 2);
}
