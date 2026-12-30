//! Against a homeserver (`--ignored`): a mention that arrives, a jump far back, and who reacted.

use std::time::Duration;

use matrix_sdk::config::SyncSettings;

use super::asks_for_older;
use crate::complete::MentionMark;
use crate::format::parse_with_mentions;
use crate::matrix::{MatrixCmd, MatrixEvent, spawn};
use crate::paths::Paths;

/// Alice logs in, fetches room members, mentions Bob, and Bob receives the event with
/// `m.mentions` containing Bob's user id.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn alice_mentioning_bob_delivers_m_mentions() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
        .with_test_writer()
        .try_init();
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());

    let root = std::env::temp_dir().join(format!("matrix-rat-mention-{}", std::process::id()));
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

    let bob = matrix_sdk::Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    bob.matrix_auth()
        .login_username("bob", "bobpass")
        .initial_device_display_name("matrix-rat mention test")
        .send()
        .await
        .unwrap();
    bob.sync_once(SyncSettings::default()).await.unwrap();
    let bob_id = bob.user_id().unwrap().to_owned();
    let bob_sync = tokio::spawn({
        let bob = bob.clone();
        async move {
            let _ = bob.sync(SyncSettings::default()).await;
        }
    });

    // Wait until Alice's worker reports a joined room that Bob is already in (preferring
    // unencrypted so history queries avoid undecryptable old events; falls back if needed).
    let bob_room = tokio::time::timeout(Duration::from_secs(60), async {
        let mut fallback = None;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) => {
                    for listed in rooms.into_iter().filter(|r| !r.is_pending()) {
                        let Ok(room_id) = <&matrix_sdk::ruma::RoomId>::try_from(listed.id.as_str())
                        else {
                            continue;
                        };
                        let joined = if let Some(room) = bob.get_room(room_id)
                            && room.state() == matrix_sdk::RoomState::Joined
                        {
                            Some(room)
                        } else {
                            bob.join_room_by_id(room_id).await.ok()
                        };
                        if let Some(room) = joined {
                            if !room.encryption_state().is_encrypted() {
                                return room;
                            }
                            fallback.get_or_insert(room);
                        }
                    }
                }
                _ => {}
            }
            if let Some(room) = fallback.take()
                && events.is_empty()
            {
                return room;
            }
        }
    })
    .await
    .expect("timed out finding a shared room between alice and bob");
    let room_id = bob_room.room_id().to_string();

    // Alice asks for the members and opens the room, in the order the UI does it
    // when switching rooms: opening must not stop the list from being loaded.
    handle.send(MatrixCmd::FetchMembers {
        room_id: room_id.clone(),
    });
    handle.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 1,
    });
    // A list can come without Bob: his join may not have reached Alice's store yet
    // when her members already count as synced (since 1.7 the background own-member
    // fetches of a fresh login run after the first room list, while Bob joins). Then
    // she asks again, as opening the room again would; never on a timer, so a first
    // request that brings no list at all (what this test guards) still fails.
    let mut lists_without_bob = 0_u32;
    let bob_member = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::ActionFailed(err) | MatrixEvent::Error(err) => {
                    panic!("worker error: {err}")
                }
                MatrixEvent::RoomMembers {
                    room_id: ev_room,
                    members,
                    ..
                } if ev_room == room_id => {
                    if let Some(found) = members.into_iter().find(|m| m.user_id == bob_id.as_str())
                    {
                        return found;
                    }
                    lists_without_bob += 1;
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    handle.send(MatrixCmd::FetchMembers {
                        room_id: room_id.clone(),
                    });
                }
                _ => {}
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("timed out waiting for Bob in RoomMembers ({lists_without_bob} lists without him)")
    });

    // Send a message using the mention completion mark and verify Bob receives m.mentions.
    let needle = format!("mention-check-{}", std::process::id());
    let text = format!("{needle} {}", bob_member.display_name);
    let expected_uid = bob_member.user_id.clone();
    let outgoing = parse_with_mentions(
        &text,
        &[MentionMark::user(
            bob_member.display_name,
            bob_member.user_id,
        )],
        false,
    );
    handle.send(MatrixCmd::Send {
        send: 0,
        room_id: room_id.clone(),
        message: outgoing,
        reply_to: None,
    });

    // Confirm Alice's worker sees the sent event on the timeline before polling Bob.
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::ActionFailed(err) | MatrixEvent::Error(err) => {
                    panic!("send failed: {err}")
                }
                MatrixEvent::Timeline {
                    room_id: ev_room,
                    messages,
                    ..
                } if ev_room == room_id
                    && messages.iter().any(|m| {
                        m.body.contains(&needle)
                            && matches!(m.item, Some(crate::model::ItemRef::Event(_)))
                    }) =>
                {
                    break;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for Alice send confirmation");

    let received = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let page = bob_room
                .messages(matrix_sdk::room::MessagesOptions::backward())
                .await
                .unwrap();
            for event in page.chunk {
                let Ok(matrix_sdk::ruma::events::AnySyncTimelineEvent::MessageLike(
                    matrix_sdk::ruma::events::AnySyncMessageLikeEvent::RoomMessage(
                        matrix_sdk::ruma::events::SyncMessageLikeEvent::Original(ev),
                    ),
                )) = event.raw().deserialize()
                else {
                    continue;
                };
                if let matrix_sdk::ruma::events::room::message::MessageType::Text(t) =
                    &ev.content.msgtype
                    && t.body.contains(&needle)
                {
                    let formatted = t.formatted.as_ref().map(|f| f.body.as_str()).unwrap_or("");
                    assert!(formatted.contains(&expected_uid), "formatted: {formatted}");
                    return ev.content.mentions;
                }
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .expect("timed out waiting for Bob to receive mention");
    let mentions = received.expect("message should carry m.mentions");
    assert!(mentions.user_ids.contains(&bob_id));

    bob_sync.abort();
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = bob.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn alice_jumps_to_unloaded_message_across_more_than_60_events() {
    use matrix_sdk::Client;
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    use std::time::Duration;

    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
        .with_test_writer()
        .try_init();
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let user = std::env::var("MATRIX_RAT_TEST_USER").unwrap_or_else(|_| "alice".to_owned());
    let password =
        std::env::var("MATRIX_RAT_TEST_PASSWORD").unwrap_or_else(|_| "alicepass".to_owned());

    let setup = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .expect("build temp client");
    setup
        .matrix_auth()
        .login_username(&user, &password)
        .await
        .expect("login temp client");
    let created = setup
        .create_room(CreateRoom::new())
        .await
        .expect("create room");
    let room_id = created.room_id().to_string();

    let mut first_event_id = None;
    for i in 0..65 {
        let sent = created
            .send(RoomMessageEventContent::text_plain(format!("msg-{i:03}")))
            .await
            .expect("send message");
        if i == 0 {
            first_event_id = Some(sent.response.event_id.to_string());
        }
    }
    let first_event_id = first_event_id.expect("recorded msg-000 event id");
    let _ = setup.matrix_auth().logout().await;

    let root = std::env::temp_dir().join(format!("matrix-rat-jump-{}", std::process::id()));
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
        homeserver,
        username: user,
        password: password.into(),
    });

    tokio::time::timeout(Duration::from_secs(30), async {
        let mut synced = false;
        let mut saw_room = false;
        while !(synced && saw_room) {
            match events.recv().await.expect("worker event") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::Sync(crate::matrix::SyncStatus::Synced) => synced = true,
                MatrixEvent::Rooms(list) if list.iter().any(|r| r.id == room_id) => {
                    saw_room = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for sync and room list");

    // Open the room normally: initial live slice contains msg-064 and omits msg-000.
    handle.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 1,
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        // (One page: a second one would bring msg-000, too.)
        let mut has_asked = false;
        loop {
            let event = events.recv().await.expect("worker event");
            if !has_asked && let Some(ask) = asks_for_older(&event) {
                handle.send(ask);
                has_asked = true;
            }
            match event {
                MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Timeline {
                    room_id: ev_room,
                    generation: 1,
                    messages,
                    detached: None,
                    ..
                } if ev_room == room_id && messages.iter().any(|m| m.body == "msg-064") => {
                    assert!(
                        !messages.iter().any(|m| m.body == "msg-000"),
                        "initial live slice should not already hold msg-000"
                    );
                    return;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for initial live timeline");

    // Jump to msg-000 across >60 events via /context detached timeline.
    handle.send(MatrixCmd::OpenEvent {
        room_id: room_id.clone(),
        event_id: first_event_id.clone(),
        thread_root: None,
        generation: 2,
    });
    let initial_slice_len = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match events.recv().await.expect("worker event") {
                MatrixEvent::JumpFailed { reason, .. } => panic!("jump failed: {reason}"),
                MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Timeline {
                    room_id: ev_room,
                    generation: 2,
                    messages,
                    detached: Some(detached),
                    ..
                } if ev_room == room_id => {
                    assert_eq!(detached.target_event, first_event_id);
                    assert!(!detached.reached_end);
                    assert!(
                        messages.iter().any(|m| m.body == "msg-000"),
                        "detached slice should load target msg-000"
                    );
                    return messages.len();
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for detached event timeline");

    // Paginate forwards from the detached slice and observe growth.
    handle.send(MatrixCmd::PaginateForwards {
        room_id: room_id.clone(),
        generation: 2,
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut saw_forward_ack = false;
        let mut latest_len = initial_slice_len;
        loop {
            match events.recv().await.expect("worker event") {
                MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::PaginatedForwards { generation: 2, .. } => {
                    saw_forward_ack = true;
                }
                MatrixEvent::Timeline {
                    room_id: ev_room,
                    generation: 2,
                    messages,
                    ..
                } if ev_room == room_id => {
                    latest_len = messages.len();
                }
                _ => {}
            }
            if saw_forward_ack && latest_len > initial_slice_len {
                return;
            }
        }
    })
    .await
    .expect("timed out waiting for forward growth in detached timeline");

    // Return to the live timeline for the room.
    handle.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 3,
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match events.recv().await.expect("worker event") {
                MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Timeline {
                    room_id: ev_room,
                    generation: 3,
                    messages,
                    detached: None,
                    ..
                } if ev_room == room_id && messages.iter().any(|m| m.body == "msg-064") => {
                    return;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out returning to live timeline");

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn reaction_senders_and_event_by_timestamp_against_server() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    use crate::matrix::manage::tests::{ServerWorker, test_server_and_accounts};
    use crate::matrix::manage::{ManageCmd, ManageEvent};
    use crate::model::ItemRef;

    let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
    let mut alice = ServerWorker::login("extras-alice", &hs, &alice_user, &alice_pass).await;
    let mut bob = ServerWorker::login("extras-bob", &hs, &bob_user, &bob_pass).await;
    let mut cleanup_rooms = Vec::new();
    let mut bob_cleanup_rooms = Vec::new();

    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        alice.manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat extras {tag}"),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let room_id = loop {
            if let MatrixEvent::Manage(ManageEvent::Opened { result, .. }) =
                tokio::time::timeout(Duration::from_secs(30), alice.events.recv())
                    .await
                    .expect("timed out waiting for room creation")
                    .expect("alice worker stopped")
            {
                break result.expect("room creation failed");
            }
        };
        cleanup_rooms.push(room_id.clone());

        alice.manage(ManageCmd::Invite {
            request: 1,
            room_id: room_id.clone(),
            user_id: bob.user_id.clone(),
            share: true,
            despite: None,
        });
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Manage(ManageEvent::Invited { .. })) =
                    alice.events.recv().await
                {
                    break;
                }
            }
        })
        .await
        .expect("timed out waiting for invite");

        // Bob waits for the invite, joins, and opens the room.
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Rooms(rooms)) = bob.events.recv().await
                    && rooms.iter().any(|r| r.id == room_id)
                {
                    break;
                }
            }
        })
        .await
        .expect("timed out waiting for invite on bob");

        bob.handle.send(MatrixCmd::Join {
            room_id: room_id.clone(),
        });
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Rooms(rooms)) = bob.events.recv().await
                    && rooms
                        .iter()
                        .any(|r| r.id == room_id && r.category == crate::matrix::RoomCategory::Room)
                {
                    break;
                }
            }
        })
        .await
        .expect("timed out waiting for bob to join");
        bob_cleanup_rooms.push(room_id.clone());

        alice.handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });
        bob.handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });

        // Alice sends a message.
        let body = format!("extras test message {tag}");
        alice.handle.send(MatrixCmd::Send {
            send: 0,
            room_id: room_id.clone(),
            message: crate::format::Outgoing::Text {
                plain: body.clone(),
                html: None,
                mentions: Default::default(),
            },
            reply_to: None,
        });

        let target_item = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Timeline {
                    room_id: rid,
                    messages,
                    ..
                }) = alice.events.recv().await
                    && rid == room_id
                    && let Some(msg) = messages.iter().find(|m| m.body == body)
                    && let Some(ItemRef::Event(id)) = &msg.item
                {
                    break ItemRef::Event(id.clone());
                }
            }
        })
        .await
        .expect("timed out waiting for alice message");

        // Wait for Bob to see the message too, then both react with 👍.
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Timeline {
                    room_id: rid,
                    messages,
                    ..
                }) = bob.events.recv().await
                    && rid == room_id
                    && messages
                        .iter()
                        .any(|m| m.body == body && matches!(m.item, Some(ItemRef::Event(_))))
                {
                    break;
                }
            }
        })
        .await
        .expect("timed out waiting for bob to see message");

        alice.handle.send(MatrixCmd::ToggleReaction {
            room_id: room_id.clone(),
            item: target_item.clone(),
            key: "👍".into(),
            shortcode: None,
        });
        bob.handle.send(MatrixCmd::ToggleReaction {
            room_id: room_id.clone(),
            item: target_item.clone(),
            key: "👍".into(),
            shortcode: None,
        });

        // Wait until Alice's timeline shows count == 2 for 👍.
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Timeline {
                    room_id: rid,
                    messages,
                    ..
                }) = alice.events.recv().await
                    && rid == room_id
                    && messages.iter().any(|m| {
                        m.item.as_ref() == Some(&target_item)
                            && m.reactions.iter().any(|r| r.key == "👍" && r.count == 2)
                    })
                {
                    break;
                }
            }
        })
        .await
        .expect("timed out waiting for both reactions");

        // FetchSource must return EventSource.reactions naming both Alice and Bob.
        alice.handle.send(MatrixCmd::FetchSource {
            request: 77,
            room_id: room_id.clone(),
            item: target_item.clone(),
        });
        let src = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(MatrixEvent::Source {
                    request: 77,
                    result,
                }) = alice.events.recv().await
                {
                    break result.expect("FetchSource failed");
                }
            }
        })
        .await
        .expect("timed out waiting for FetchSource");
        let thumbs = src
            .reactions
            .iter()
            .find(|r| r.key == "👍")
            .expect("expected 👍 reaction senders");
        assert_eq!(thumbs.more, 0);
        assert_eq!(thumbs.senders.len(), 2, "{:?}", thumbs.senders);
        assert!(
            thumbs.senders.iter().any(|s| s
                .to_ascii_lowercase()
                .contains(&alice_user.to_ascii_lowercase())),
            "alice missing from {:?}",
            thumbs.senders
        );
        assert!(
            thumbs.senders.iter().any(|s| s
                .to_ascii_lowercase()
                .contains(&bob_user.to_ascii_lowercase())),
            "bob missing from {:?}",
            thumbs.senders
        );

        // EventByTimestamp for today's local midnight returns an event ID in the room
        // (or Err(Failed) on servers like Continuwuity 26.9.4 that omit Matrix 1.6 v1.6
        // `timestamp_to_event` and answer 404 M_UNRECOGNIZED).
        let today = crate::time::Zone::Local.now().date();
        let today_ms = crate::time::Zone::Local
            .earliest(today.to_datetime(jiff::civil::Time::midnight()))
            .unwrap()
            .as_millisecond() as u64;
        alice.handle.send(MatrixCmd::EventByTimestamp {
            request: 88,
            room_id: room_id.clone(),
            ts_ms: today_ms,
        });
        let today_res = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(MatrixEvent::DateEvent {
                    request: 88,
                    room_id: rid,
                    result,
                }) = alice.events.recv().await
                    && rid == room_id
                {
                    break result;
                }
            }
        })
        .await
        .expect("timed out waiting for EventByTimestamp today");

        // Far-future timestamp (year 2099) returns Err(NotFound) when supported,
        // or Err(Failed) when the server does not implement the endpoint.
        let future_ms = 4_070_908_800_000u64; // 2099-01-01T00:00:00Z
        alice.handle.send(MatrixCmd::EventByTimestamp {
            request: 89,
            room_id: room_id.clone(),
            ts_ms: future_ms,
        });
        let future_res = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(MatrixEvent::DateEvent {
                    request: 89,
                    room_id: rid,
                    result,
                }) = alice.events.recv().await
                    && rid == room_id
                {
                    break result;
                }
            }
        })
        .await
        .expect("timed out waiting for EventByTimestamp future");

        let found_event = today_res
            .expect("EventByTimestamp for today must succeed (via endpoint or /messages fallback)");
        assert!(found_event.starts_with('$'), "{found_event}");
        assert_eq!(future_res, Err(crate::matrix::DateJumpError::NotFound));
    })
    .catch_unwind()
    .await;

    alice.cleanup(&cleanup_rooms).await;
    bob.cleanup(&bob_cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}
