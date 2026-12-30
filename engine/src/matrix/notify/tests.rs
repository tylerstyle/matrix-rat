use std::time::Duration;

use matrix_sdk::config::SyncSettings;
use matrix_sdk::deserialized_responses::{RawAnySyncOrStrippedTimelineEvent, TimelineEvent};
use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
use matrix_sdk::ruma::push::Action;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{EventId, UserId};
use matrix_sdk::sync::Notification;
use matrix_sdk::{Client, Room};

use super::{Told, Watch, WatchState, is_ignored, watch};
use crate::locks::lock_or_recover;
use crate::matrix::left::LeftRooms;
use crate::matrix::safety::IgnoredSet;
use crate::matrix::{MatrixCmd, MatrixEvent, spawn};
use crate::paths::Paths;
use crate::time::{SystemTime, UNIX_EPOCH};

/// An event of the cache as the SDK keeps it: `rules` says whether notification
/// rules were applied to it on arrival.
pub(super) fn cached(
    id: &str,
    sender: &str,
    content: serde_json::Value,
    rules: bool,
) -> TimelineEvent {
    cached_with(id, sender, content, serde_json::json!({}), rules)
}

pub(super) fn cached_with(
    id: &str,
    sender: &str,
    content: serde_json::Value,
    unsigned: serde_json::Value,
    rules: bool,
) -> TimelineEvent {
    let json = serde_json::json!({
        "type": "m.room.message",
        "event_id": id,
        "sender": sender,
        "origin_server_ts": 1_000,
        "content": content,
        "unsigned": unsigned,
    });
    let mut event = TimelineEvent::from_plaintext(
        matrix_sdk::ruma::serde::Raw::from_json_string(json.to_string()).unwrap(),
    );
    if rules {
        event.set_push_actions(vec![Action::Notify]);
    }
    event
}

/// A panic while the watch's lock was held used to poison it for good: the next
/// notification panicked, and dropping the watch while that panic unwound aborted
/// the whole program.
#[test]
fn a_watch_whose_lock_was_poisoned_still_arms_and_lets_go_of_the_channel() {
    let (events, _answers) = crate::matrix::matrix_event_channel();
    let state = std::sync::Arc::new(std::sync::Mutex::new(WatchState {
        events: Some(events),
        ..WatchState::default()
    }));
    let watch = Watch(state.clone());
    crate::locks::poison(&state);
    watch.arm();
    assert!(lock_or_recover(&state).armed.is_some());
    drop(watch);
    assert!(lock_or_recover(&state).events.is_none());
}

pub(super) fn timeline_message_json(
    event_id: &str,
    sent_ms: u64,
    body: &str,
    thread_root: Option<&str>,
) -> serde_json::Value {
    let mut content = serde_json::json!({ "msgtype": "m.text", "body": body });
    if let Some(root) = thread_root {
        content["m.relates_to"] = serde_json::json!({
            "rel_type": "m.thread",
            "event_id": root,
        });
    }
    serde_json::json!({
        "type": "m.room.message",
        "event_id": event_id,
        "sender": crate::matrix::left::testing::BOB,
        "origin_server_ts": sent_ms,
        "content": content,
    })
}

pub(super) fn notification_for(message: &serde_json::Value) -> Notification {
    Notification {
        actions: vec![Action::Notify],
        event: RawAnySyncOrStrippedTimelineEvent::Sync(
            Raw::from_json_string(message.to_string()).unwrap(),
        ),
    }
}

pub(super) async fn fake_room_with_stream(
    room_id: &str,
    timeline_events: Vec<serde_json::Value>,
    receipt_content: Option<serde_json::Value>,
) -> (super::super::spaces::fake::Server, Client, Room) {
    use super::super::spaces::fake;

    let bob_member = fake::state(
        "m.room.member",
        crate::matrix::left::testing::BOB,
        serde_json::json!({ "membership": "join", "displayname": "Bob" }),
    );
    let mut joined = fake::joined(false, vec![bob_member]);
    joined["timeline"]["events"] = serde_json::Value::Array(timeline_events);
    if let Some(content) = receipt_content {
        joined["ephemeral"] = serde_json::json!({
            "events": [{ "type": "m.receipt", "content": content }]
        });
    }
    let server = fake::Server::start(serde_json::json!({
        "join": { room_id: joined }
    }))
    .await;
    let client = fake::client(&server).await;
    let room = client
        .get_room(<&matrix_sdk::ruma::RoomId>::try_from(room_id).unwrap())
        .unwrap();
    (server, client, room)
}

/// A client in the room `!late:localhost`, whose server leaves our own membership out
/// until it is asked for the members. Each sync brings the next of `answers`, the room as
/// the sync has it; `muted` if the account's rules keep the room quiet.
pub(super) async fn late_room(
    answers: Vec<serde_json::Value>,
    muted: bool,
) -> (super::super::spaces::fake::Server, Client, Room) {
    use super::super::spaces::fake;
    use serde_json::json;

    const ROOM: &str = "!late:localhost";
    let member = |who: &str| {
        let mut event = fake::state("m.room.member", who, json!({ "membership": "join" }));
        event["room_id"] = json!(ROOM);
        event
    };
    let bob = crate::matrix::left::testing::BOB;
    let members = json!({ "chunk": [member(bob), member(fake::ME)] }).to_string();
    let quiet = json!({ "global": { "override": [{
        "rule_id": ROOM,
        "default": false,
        "enabled": true,
        "conditions": [{ "kind": "event_match", "key": "room_id", "pattern": ROOM }],
        "actions": [],
    }] } });
    let syncs = std::sync::atomic::AtomicUsize::new(0);
    let server = fake::Server::answering(
        json!({}),
        Box::new(move |request| {
            if request.path.ends_with("/members") {
                return Some(fake::Reply::Json(members.clone()));
            }
            if !request.path.ends_with("/sync") {
                return None;
            }
            let at = syncs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut answer = json!({ "next_batch": format!("s{}", at + 1) });
            if let Some(room) = answers.get(at) {
                answer["rooms"] = json!({ "join": { ROOM: room } });
            }
            if muted && at == 0 {
                answer["account_data"] =
                    json!({ "events": [{ "type": "m.push_rules", "content": quiet }] });
            }
            Some(fake::Reply::Json(answer.to_string()))
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let room = client.rooms().pop().expect("the room");
    let own = room.get_member_no_sync(room.own_user_id()).await.unwrap();
    assert!(own.is_none(), "our membership is not known yet");
    (server, client, room)
}

pub(super) fn now_ms() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    u64::try_from(now.as_millis()).unwrap()
}

/// The list of who is ignored comes in the same answer, and the tracker has not taken it in.
#[tokio::test]
async fn a_message_that_comes_with_the_word_that_its_sender_is_ignored_is_kept_quiet() {
    use super::super::spaces::fake;
    use serde_json::json;

    let bob = crate::matrix::left::testing::BOB;
    for ignores in [false, true] {
        let mut message = timeline_message_json("$1", now_ms(), "hello", None);
        message["content"]["m.mentions"] = json!({ "user_ids": [fake::ME] });
        let mut room = fake::joined(false, vec![]);
        room["timeline"]["events"] = json!([message]);
        let mut news = json!({
            "next_batch": "s2",
            "rooms": { "join": { "!r:localhost": room } },
        });
        if ignores {
            let content = json!({ "ignored_users": { bob: {} } });
            news["account_data"] =
                json!({ "events": [{ "type": "m.ignored_user_list", "content": content }] });
        }
        let news = news.to_string();
        let syncs = std::sync::atomic::AtomicUsize::new(0);
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                let second = request.path.ends_with("/sync")
                    && syncs.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1;
                second.then(|| fake::Reply::Json(news.clone()))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let (events, mut said) = crate::matrix::matrix_event_channel();
        let (_nobody, ignored) = watch::channel(IgnoredSet::default());
        let _watch = watch(&client, events, ignored, LeftRooms::default()).await;
        client.sync_once(SyncSettings::default()).await.unwrap();
        match said.try_recv() {
            Ok(MatrixEvent::Notice(notice)) if !ignores => assert_eq!(notice.body, "hello"),
            Ok(MatrixEvent::SuppressedNotice { .. }) if ignores => {}
            other => panic!("ignores: {ignores}, {other:?}"),
        }
        assert!(said.try_recv().is_err());
    }
}

/// Whoever was ignored before is so from the start, without the server saying it again.
#[tokio::test]
async fn who_is_ignored_is_known_from_the_store_after_a_restart() {
    use super::super::spaces::fake;
    use serde_json::json;

    let bob = crate::matrix::left::testing::BOB;
    let content = json!({ "ignored_users": { bob: {} } });
    let first = json!({
        "next_batch": "s1",
        "account_data": { "events": [{ "type": "m.ignored_user_list", "content": content }] },
    });
    let first = std::sync::Mutex::new(Some(first.to_string()));
    let server = fake::Server::answering(
        json!({}),
        Box::new(move |request| {
            let sync = request.path.ends_with("/sync");
            let first = sync.then(|| first.lock().unwrap().take()).flatten();
            first.map(fake::Reply::Json)
        }),
    )
    .await;
    let stores = std::env::temp_dir().join(format!("matrix-rat-ignored-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&stores);
    let (_nobody, ignored) = watch::channel(IgnoredSet::default());
    for start in ["first", "second"] {
        let client = fake::client_with_databases(&server, &stores).await;
        let bob = UserId::parse(bob).unwrap();
        assert!(is_ignored(&client, &ignored, &bob), "{start} start");
    }
    let _ = std::fs::remove_dir_all(&stores);
}

/// What was told is told once, whoever tells it, and no more is remembered than may be.
#[test]
fn a_message_is_told_for_the_first_time_once() {
    let id = |id: &str| EventId::parse(id).unwrap();
    let told = Told::default();
    let elsewhere = told.clone();
    assert!(told.first(&id("$1")));
    assert!(!elsewhere.first(&id("$1")));
    assert!(elsewhere.first(&id("$2")));
    for n in 0..2 * Told::MOST {
        told.first(&id(&format!("$more{n}")));
    }
    assert!(lock_or_recover(&told.0).len() <= Told::MOST);
    // The oldest went, one for each that came.
    for n in Told::MOST..2 * Told::MOST {
        assert!(!told.first(&id(&format!("$more{n}"))), "{n}");
    }
    assert!(told.first(&id("$1")));
}

/// A message from someone else in a joined room produces one notice with the
/// sender's name and the text; our own messages produce none.
/// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_message_from_someone_else_is_announced() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
        .with_test_writer()
        .try_init();
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

    let root = std::env::temp_dir().join(format!("matrix-rat-notify-{}", std::process::id()));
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
        username,
        password: password.into(),
    });
    // Wait until the room list is there, so the sync is running.
    let synced = async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                // The list arrives in batches; wait for a room we have joined.
                // (The test server collects private rooms of other tests, which
                // Bob cannot join: wait for the room both are in.)
                MatrixEvent::Rooms(rooms)
                    if rooms
                        .iter()
                        .any(|room| !room.is_pending() && room.name == "Test Lounge") =>
                {
                    return rooms;
                }
                _ => {}
            }
        }
    };
    let listed = tokio::time::timeout(Duration::from_secs(60), synced)
        .await
        .expect("timed out waiting for rooms");
    let shared_counts: std::collections::HashMap<String, u64> = listed
        .iter()
        .map(|room| (room.id.clone(), room.notifications))
        .collect();
    // Not the invitations: nothing arrives in a room we have not joined.
    let shared: Vec<String> = listed
        .into_iter()
        .filter(|room| !room.is_pending())
        .filter(|room| room.name == "Test Lounge")
        .map(|room| room.id)
        .collect();

    // Bob writes into a room both are in.
    let bob = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    bob.matrix_auth()
        .login_username("bob", "bobpass")
        .initial_device_display_name("matrix-rat notify test")
        .send()
        .await
        .unwrap();
    bob.sync_once(SyncSettings::default()).await.unwrap();
    // A room both are in: Bob joins (or is already in) the first one that lets him.
    let mut room = None;
    for id in &shared {
        let id = <&matrix_sdk::ruma::RoomId>::try_from(id.as_str()).unwrap();
        if let Ok(joined) = bob.join_room_by_id(id).await {
            room = Some(joined);
            break;
        }
    }
    let room = room.expect("bob can join a room of the test user");
    // Give the worker a moment to learn its own membership where the server did
    // not send it.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let text = format!("ping {}", std::process::id());
    room.send(RoomMessageEventContent::text_plain(&text))
        .await
        .unwrap();

    // Either the SDK announces the message itself (it can when it knows our own
    // membership of the room), or the server's notification count for the room
    // goes up, which the UI turns into a notification.
    let before = shared_counts
        .get(room.room_id().as_str())
        .copied()
        .unwrap_or(0);
    let wait = async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Notice(notice) if notice.body == text => {
                    assert_eq!(notice.room_id, room.room_id().as_str());
                    assert!(!format!("{notice:?}").contains("ping"));
                    return "detailed";
                }
                MatrixEvent::Rooms(rooms) => {
                    let now = rooms
                        .iter()
                        .find(|listed| listed.id == room.room_id().as_str())
                        .map_or(0, |listed| listed.notifications);
                    if now > before {
                        return "count";
                    }
                }
                _ => {}
            }
        }
    };
    let how = tokio::time::timeout(Duration::from_secs(30), wait)
        .await
        .expect("timed out waiting for any sign of the new message");
    eprintln!("announced by: {how}");
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = bob.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}
