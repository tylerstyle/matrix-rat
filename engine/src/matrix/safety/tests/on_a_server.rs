//! Against a homeserver, through the worker (`--ignored`): ignoring somebody on one device as
//! another one sees it, reporting a message, and the lists that two devices change at the same
//! time.

use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::RoomId;
use matrix_sdk::ruma::events::GlobalAccountDataEventType;
use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
use serde_json::json;

use crate::matrix::{ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, spawn};
use crate::paths::Paths;

async fn login_worker(
    prefix: &str,
    homeserver: &str,
    username: &str,
    password: &str,
) -> (
    std::path::PathBuf,
    crate::matrix::MatrixHandle,
    crate::matrix::MatrixEventRx,
    String,
) {
    let nanos = crate::time::SystemTime::now()
        .duration_since(crate::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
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
        homeserver: homeserver.to_owned(),
        username: username.to_owned(),
        password: password.to_owned().into(),
    });
    let user_id = loop {
        match tokio::time::timeout(Duration::from_secs(60), events.recv())
            .await
            .expect("timed out logging in")
            .expect("worker stopped")
        {
            MatrixEvent::LoggedIn { user_id } => break user_id,
            MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
            _ => {}
        }
    };
    (root, handle, events, user_id)
}

async fn wait_for_ignored(events: &mut crate::matrix::MatrixEventRx, target: &str, present: bool) {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::IgnoredUsers(list) if list.iter().any(|u| u == target) == present => {
                    return;
                }
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for IgnoredUsers sync");
}

async fn wait_for_room_joined(events: &mut crate::matrix::MatrixEventRx, room_id: &str) {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Rooms(rooms)
                    if rooms.iter().any(|r| r.id == room_id && !r.is_pending()) =>
                {
                    return;
                }
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for room in Rooms list");
}

async fn wait_for_timeline_contains(
    events: &mut crate::matrix::MatrixEventRx,
    room_id: &str,
    needle: &str,
    present: bool,
) -> Option<String> {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Timeline {
                    room_id: rid,
                    messages,
                    ..
                } if rid == room_id => {
                    let found = messages
                        .iter()
                        .find(|m| m.body.contains(needle))
                        .map(|m| match &m.item {
                            Some(crate::model::ItemRef::Event(id)) => id.clone(),
                            _ => String::new(),
                        });
                    if found.is_some() == present {
                        return found;
                    }
                }
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for timeline snapshot state")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn ignore_syncs_across_clients_hides_and_restores_timeline_search_and_report() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
        .with_test_writer()
        .try_init();
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

    let (_root1, h1, mut ev1, _alice_id) =
        login_worker("matrix-rat-safety1", &homeserver, &username, &password).await;
    let (_root2, h2, mut ev2, _) =
        login_worker("matrix-rat-safety2", &homeserver, &username, &password).await;
    h2.send(MatrixCmd::Previews(true));

    let bob = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    bob.matrix_auth()
        .login_username("bob", "bobpass")
        .initial_device_display_name("matrix-rat safety test")
        .send()
        .await
        .unwrap();
    let bob_id = bob.user_id().unwrap().to_string();

    // Ensure clean baseline in case a previous run aborted mid-test.
    h1.send(MatrixCmd::UnignoreUser {
        request: 1,
        user_id: bob_id.clone(),
    });
    wait_for_ignored(&mut ev1, &bob_id, false).await;
    wait_for_ignored(&mut ev2, &bob_id, false).await;

    // Clear any leftover ignore state cleanly even if the test panics mid-run.
    let h1_guard = h1.clone();
    let bob_guard = bob_id.clone();
    let outcome = tokio::spawn(async move {
    // Create a public room (so continuwuity indexes members in `/user_directory/search`)
    // and invite bob.
    let tag = crate::time::SystemTime::now()
        .duration_since(crate::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    h1.send(MatrixCmd::Manage(ManageCmd::Create {
        request: 42,
        name: format!("Safety Test {tag}"),
        topic: None,
        encrypted: false,
        alias: Some(format!("safety-test-{tag}")),
    }));
    let room_id = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match ev1.recv().await.expect("worker stopped") {
                MatrixEvent::Manage(ManageEvent::Opened {
                    request: 42,
                    result,
                }) => break result.expect("create room"),
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out creating room");

    wait_for_room_joined(&mut ev1, &room_id).await;
    wait_for_room_joined(&mut ev2, &room_id).await;

    h1.send(MatrixCmd::Manage(ManageCmd::Invite {
        request: 1,
        room_id: room_id.clone(),
        user_id: bob_id.clone(),
        share: true,
        despite: None,
    }));
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match ev1.recv().await.expect("worker stopped") {
                MatrixEvent::Manage(ManageEvent::Invited {
                    change: crate::matrix::Change::Invite,
                    result,
                    ..
                }) => {
                    result.expect("invite bob");
                    break;
                }
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out inviting bob");

    let parsed_room = RoomId::parse(&room_id).unwrap();
    let bob_room = bob.join_room_by_id(&parsed_room).await.unwrap();

    // Second room never opened on h1: set up before ignoring bob so the invite/join
    // succeeds on homeservers with MSC4406 ignore rules; used later for `/context`
    // OpenEvent rejection, SuppressedNotice, and MarkRoomsRead.
    h1.send(MatrixCmd::Manage(ManageCmd::Create {
        request: 43,
        name: format!("Safety Unread {tag}"),
        topic: None,
        encrypted: false,
        alias: None,
    }));
    let room2_id = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match ev1.recv().await.expect("worker stopped") {
                MatrixEvent::Manage(ManageEvent::Opened {
                    request: 43,
                    result,
                }) => break result.expect("create room2"),
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out creating room2");
    wait_for_room_joined(&mut ev1, &room2_id).await;
    h1.send(MatrixCmd::Manage(ManageCmd::Invite {
        request: 1,
        room_id: room2_id.clone(),
        user_id: bob_id.clone(),
        share: true,
        despite: None,
    }));
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match ev1.recv().await.expect("worker stopped") {
                MatrixEvent::Manage(ManageEvent::Invited {
                    change: crate::matrix::Change::Invite,
                    result,
                    ..
                }) => {
                    result.expect("invite bob to room2");
                    break;
                }
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out inviting bob to room2");
    let parsed_room2 = RoomId::parse(&room2_id).unwrap();
    let bob_room2 = bob.join_room_by_id(&parsed_room2).await.unwrap();
    bob.sync_once(SyncSettings::default()).await.unwrap();

    // Verify UserDirectory search finds bob once both users share a room.
    h1.send(MatrixCmd::SearchUsers {
        generation: 1,
        query: "bob".into(),
    });
    let found_bob = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match ev1.recv().await.expect("worker stopped") {
                MatrixEvent::UserSearchResults {
                    generation: 1,
                    results,
                    ..
                } => break results.iter().any(|u| u.user_id == bob_id),
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for UserSearchResults");
    assert!(found_bob, "expected {bob_id} in directory search");

    h1.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 1,
    });
    h2.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 1,
    });

    let msg_text = format!("safety ping {}", std::process::id());
    bob_room
        .send(RoomMessageEventContent::text_plain(&msg_text))
        .await
        .unwrap();

    let event_id = wait_for_timeline_contains(&mut ev1, &room_id, &msg_text, true)
        .await
        .expect("expected bob event id");
    wait_for_timeline_contains(&mut ev2, &room_id, &msg_text, true).await;

    // Report bob's message to the homeserver.
    h1.send(MatrixCmd::ReportContent {
        room_id: room_id.clone(),
        event_id: event_id.clone(),
        reason: Some("safety integration test".into()),
    });
    let report_res = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match ev1.recv().await.expect("worker stopped") {
                MatrixEvent::ReportResult(res) => break res,
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for ReportResult");
    report_res.expect("homeserver should accept content report");

    // Ignoring bob on client 1 syncs to client 2, hides bob's message on both
    // timelines, hides bob from room previews, and omits bob from user search.
    h1.send(MatrixCmd::IgnoreUser {
        request: 1,
        user_id: bob_id.clone(),
    });
    wait_for_ignored(&mut ev1, &bob_id, true).await;
    wait_for_ignored(&mut ev2, &bob_id, true).await;
    wait_for_timeline_contains(&mut ev1, &room_id, &msg_text, false).await;
    wait_for_timeline_contains(&mut ev2, &room_id, &msg_text, false).await;

    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match ev2.recv().await.expect("worker stopped") {
                MatrixEvent::Rooms(rooms)
                    if rooms.iter().find(|r| r.id == room_id).is_some_and(|r| {
                        !r.preview.as_deref().is_some_and(|p| p.contains(&msg_text))
                    }) =>
                {
                    break;
                }
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for preview suppression");

    h1.send(MatrixCmd::SearchUsers {
        generation: 2,
        query: "bob".into(),
    });
    let still_shown = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match ev1.recv().await.expect("worker stopped") {
                MatrixEvent::UserSearchResults {
                    generation: 2,
                    results,
                    ..
                } => break results.iter().any(|u| u.user_id == bob_id),
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for filtered UserSearchResults");
    assert!(
        !still_shown,
        "ignored user should be omitted from directory search"
    );

    // Jumping to an ignored user's message rejects cleanly via JumpFailed (warm cache).
    h1.send(MatrixCmd::OpenEvent {
        room_id: room_id.clone(),
        event_id: event_id.clone(),
        thread_root: None,
        generation: 99,
    });
    let jump_reason = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match ev1.recv().await.expect("worker stopped") {
                MatrixEvent::JumpFailed {
                    generation: 99,
                    reason,
                } => break reason,
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for warm-cache JumpFailed");
    assert!(jump_reason.contains("ignored"), "{jump_reason}");

    // Ignored bob speaks in unopened room2: Continuwuity's MSC4406 may withhold the
    // event or notification from sync altogether, or emit `SuppressedNotice` — in
    // either case no `MatrixEvent::Notice` may be emitted for room2.
    let bob_sent = bob_room2
        .send(RoomMessageEventContent::text_plain("unread while ignored"))
        .await
        .unwrap();
    let bob_ev2 = bob_sent.response.event_id.to_string();

    let _ = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(ev) = ev1.recv().await {
            match ev {
                MatrixEvent::Notice(n) if n.room_id == room2_id => {
                    panic!("must not emit Notice for ignored sender: {n:?}");
                }
                MatrixEvent::SuppressedNotice { room_id: rid } if rid == room2_id => {
                    break;
                }
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await;

    // `/context` OpenEvent on unopened room2 rejects with "ignored" without opening.
    h1.send(MatrixCmd::OpenEvent {
        room_id: room2_id.clone(),
        event_id: bob_ev2,
        thread_root: None,
        generation: 100,
    });
    let ctx_reason = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match ev1.recv().await.expect("worker stopped") {
                MatrixEvent::Notice(n) if n.room_id == room2_id => {
                    panic!("must not emit Notice for ignored sender: {n:?}");
                }
                MatrixEvent::JumpFailed {
                    generation: 100,
                    reason,
                } => break reason,
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for /context JumpFailed");
    assert!(ctx_reason.contains("ignored"), "{ctx_reason}");

    // Mark room2 unread then run MarkRoomsRead: exercises fallback read marking even
    // when room2 holds no visible non-ignored messages in its timeline.
    h1.send(MatrixCmd::SetUnread {
        room_id: room2_id.clone(),
        unread: true,
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match ev1.recv().await.expect("worker stopped") {
                MatrixEvent::Rooms(list)
                    if list
                        .iter()
                        .find(|r| r.id == room2_id)
                        .is_some_and(|r| r.marked_unread) =>
                {
                    break;
                }
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for room2 marked_unread");
    h1.send(MatrixCmd::MarkRoomsRead {
        room_ids: vec![room2_id.clone()],
        public: false,
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match ev1.recv().await.expect("worker stopped") {
                MatrixEvent::ActionFailed(err) => panic!("MarkRoomsRead failed: {err}"),
                MatrixEvent::Rooms(list)
                    if list
                        .iter()
                        .find(|r| r.id == room2_id)
                        .is_some_and(|r| !r.marked_unread && !r.unread && r.notifications == 0) =>
                {
                    break;
                }
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for room2 unread count to clear");

    let _ = bob_room2.leave().await;
    h1.send(MatrixCmd::Manage(ManageCmd::Leave {
        room_id: room2_id.clone(),
    }));
    let _ = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(ev) = ev1.recv().await {
            if matches!(ev, MatrixEvent::Manage(ManageEvent::Left { room_id: rid, .. }) if rid == room2_id) {
                break;
            }
        }
    })
    .await;

    // Unignoring bob syncs and restores bob's message in the live timeline.
    h1.send(MatrixCmd::UnignoreUser {
        request: 1,
        user_id: bob_id.clone(),
    });
    wait_for_ignored(&mut ev1, &bob_id, false).await;
    wait_for_ignored(&mut ev2, &bob_id, false).await;
    wait_for_timeline_contains(&mut ev1, &room_id, &msg_text, true).await;

    // Clean up test room and workers so alice's account remains clean.
    let _ = bob_room.leave().await;
    let _ = bob.matrix_auth().logout().await;
    h1.send(MatrixCmd::Manage(ManageCmd::Leave {
        room_id: room_id.clone(),
    }));
    let _ = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(ev) = ev1.recv().await {
            if matches!(ev, MatrixEvent::Manage(ManageEvent::Left { room_id: rid, .. }) if rid == room_id) {
                break;
            }
        }
    })
    .await;
    h1.send(MatrixCmd::Shutdown);
    h2.send(MatrixCmd::Shutdown);
    drop(h1);
    drop(h2);
    tokio::time::timeout(Duration::from_secs(15), async {
        while ev1.recv().await.is_some() {}
    })
    .await
    .expect("timed out shutting down worker 1");
    tokio::time::timeout(Duration::from_secs(15), async {
        while ev2.recv().await.is_some() {}
    })
    .await
    .expect("timed out shutting down worker 2");
    let _ = std::fs::remove_dir_all(_root1);
    let _ = std::fs::remove_dir_all(_root2);
    })
    .await;
    if let Err(err) = outcome {
        h1_guard.send(MatrixCmd::UnignoreUser {
            request: 1,
            user_id: bob_guard,
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        h1_guard.send(MatrixCmd::Shutdown);
        std::panic::resume_unwind(err.into_panic());
    }
}

/// A client beside the worker's, without a sync.
async fn client_of(homeserver: &str, username: &str, password: &str) -> Client {
    let client = Client::builder().homeserver_url(homeserver).build();
    let client = client.await.unwrap();
    client
        .matrix_auth()
        .login_username(username, password)
        .initial_device_display_name("matrix-rat safety test")
        .send()
        .await
        .unwrap();
    client
}

/// Alice's lists as the server has them: who is ignored, and the direct chats.
async fn lists_of(alice: &Client) -> [serde_json::Value; 2] {
    let mut lists = [json!({}), json!({})];
    for (list, kind) in lists.iter_mut().zip(LISTS) {
        let there = alice.account().fetch_account_data(kind).await.unwrap();
        if let Some(there) = there {
            *list = serde_json::from_str(there.json().get()).unwrap();
        }
    }
    lists
}

async fn put_lists(alice: &Client, lists: &[serde_json::Value; 2]) {
    for (list, kind) in lists.iter().zip(LISTS) {
        let list = matrix_sdk::ruma::serde::Raw::new(list).unwrap();
        let list = list.cast_unchecked();
        alice
            .account()
            .set_account_data_raw(kind, list)
            .await
            .unwrap();
    }
}

const LISTS: [GlobalAccountDataEventType; 2] = [
    GlobalAccountDataEventType::IgnoredUserList,
    GlobalAccountDataEventType::Direct,
];

/// Alice ignores somebody here and marks a chat, while the sync gets no answer: from the
/// login on, or only later. What another device of hers has put on the lists, of which
/// nothing has come here, stays on them.
async fn lists_keep_what_another_device_added(folder: &str, from_the_login: bool) {
    use matrix_sdk::ruma::api::client::membership::{invite_user, leave_room};

    use crate::matrix::Change;
    use crate::matrix::chaos::{Fault, Proxy, Rule};

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let other = client_of(&homeserver, &username, &password).await;
    let before = lists_of(&other).await;
    let server = other.user_id().unwrap().server_name().to_owned();
    let user = |name: &str| format!("@{name}-{}:{server}", std::process::id());
    let (there, here, bob) = (user("there"), user("here"), format!("@bob:{server}"));
    let add = async || {
        let [mut ignored, mut direct] = before.clone();
        ignored["ignored_users"][&there] = json!({});
        direct[&there] = json!(["!there:localhost"]);
        put_lists(&other, &[ignored, direct]).await;
    };

    let proxy = Proxy::start(&homeserver).await;
    proxy.short_polls(Duration::from_secs(1));
    if from_the_login {
        proxy.add(Rule::on("/sync", Fault::Stall { after_head: false }).method("POST"));
        add().await;
    }
    let (root, handle, mut events, _) =
        login_worker(folder, &proxy.url, &username, &password).await;
    if !from_the_login {
        proxy.hold_sync().await;
        add().await;
    }

    handle.send(MatrixCmd::Manage(ManageCmd::Create {
        request: 1,
        name: "Safety chat".to_owned(),
        topic: None,
        encrypted: false,
        alias: None,
    }));
    let room_id = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let event = events.recv().await.expect("worker stopped");
            if let MatrixEvent::Manage(ManageEvent::Opened { result, .. }) = event {
                break result.expect("create room");
            }
        }
    })
    .await
    .expect("timed out creating the room");
    let room = RoomId::parse(&room_id).unwrap();
    let bobs = invite_user::v3::InviteUserId::new(bob.as_str().try_into().unwrap());
    other
        .send(invite_user::v3::Request::new(room.clone(), bobs.into()))
        .await
        .unwrap();

    handle.send(MatrixCmd::IgnoreUser {
        request: 1,
        user_id: here.clone(),
    });
    handle.send(MatrixCmd::Manage(ManageCmd::SetDirect {
        room_id: room_id.clone(),
        direct: true,
    }));
    let mut told = Vec::new();
    let answers = tokio::time::timeout(Duration::from_secs(60), async {
        while told.len() < 2 {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::IgnoreResult { result, .. }
                | MatrixEvent::Manage(ManageEvent::Done {
                    change: Change::Direct(true),
                    result,
                    ..
                }) => told.push(result),
                _ => {}
            }
        }
    })
    .await;

    // As it was, before anything can fail.
    let [ignored, direct] = lists_of(&other).await;
    put_lists(&other, &before).await;
    let _ = other.send(leave_room::v3::Request::new(room)).await;
    handle.send(MatrixCmd::Shutdown);
    let _ = tokio::time::timeout(Duration::from_secs(15), async {
        while events.recv().await.is_some() {}
    })
    .await;
    let _ = other.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);

    answers.expect("timed out waiting for the answers");
    assert_eq!(told, [Ok(()), Ok(())]);
    let ignored = ignored["ignored_users"].as_object().unwrap();
    let chats = |user: &str| direct[user].as_array().cloned().unwrap_or_default();
    assert_eq!(
        (ignored.contains_key(&here), ignored.contains_key(&there)),
        (true, true),
        "ignored here and there, chats there: {}",
        chats(&there).len()
    );
    assert_eq!(chats(&there), [json!("!there:localhost")]);
    assert!(chats(&bob).contains(&json!(room_id)), "marked here");
}

/// Bob invites Alice to a direct chat, and with the sync hanging she accepts, and then leaves
/// another one. Both times another device of hers has just put a chat on the list. The SDK
/// makes both changes, in the list that the store has.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn server_direct_chats_accepted_and_left_while_the_sync_hangs_keep_the_others() {
    use matrix_sdk::ruma::api::client::membership::{forget_room, leave_room};
    use matrix_sdk::ruma::api::client::room::create_room;

    use crate::matrix::RoomSummary;

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let other = client_of(&homeserver, &username, &password).await;
    let bob = client_of(&homeserver, "bob", "bobpass").await;
    let alice_id = other.user_id().unwrap().to_owned();
    let bob_id = bob.user_id().unwrap().to_string();
    let before = lists_of(&other).await;

    // One that Alice is in and that is on her list, and one that she is invited to.
    let mut request = create_room::v3::Request::new();
    request.name = Some("Safety old chat".to_owned());
    let old = other.send(request).await.unwrap().room_id;
    let [ignored, mut direct] = before.clone();
    let mut add = |user: &str, room: &str| {
        let chats = direct[user].as_array().cloned().unwrap_or_default();
        direct[user] = chats.into_iter().chain([json!(room)]).collect();
        direct.clone()
    };
    let list = add(&bob_id, old.as_str());
    put_lists(&other, &[ignored.clone(), list]).await;
    let mut request = create_room::v3::Request::new();
    request.is_direct = true;
    request.invite = vec![alice_id];
    let new = bob.send(request).await.unwrap().room_id;

    let proxy = crate::matrix::chaos::Proxy::start(&homeserver).await;
    proxy.short_polls(Duration::from_secs(1));
    let (root, handle, mut events, _) =
        login_worker("safety-chats", &proxy.url, &username, &password).await;
    let known = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let MatrixEvent::Rooms(rooms) = events.recv().await.expect("worker stopped") {
                let on_the_list = |r: &RoomSummary| r.id == old.as_str() && r.direct;
                let invited = |r: &RoomSummary| r.id == new.as_str() && r.is_pending();
                if rooms.iter().any(on_the_list) && rooms.iter().any(invited) {
                    return;
                }
            }
        }
    })
    .await;
    proxy.hold_sync().await;

    let there = format!("@there-{}:localhost", std::process::id());
    let list = add(&there, "!first:localhost");
    put_lists(&other, &[ignored.clone(), list.clone()]).await;
    handle.send(MatrixCmd::Join {
        room_id: new.to_string(),
    });
    // Nothing tells of it but the list itself.
    let accepted = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let [_, now] = lists_of(&other).await;
            if now != list {
                return now;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;

    // The next one, on what is to be there by now.
    let list = add(&there, "!second:localhost");
    let mut list = [ignored, list];
    let bobs = list[1][&bob_id].as_array_mut().unwrap();
    bobs.push(json!(new));
    put_lists(&other, &list).await;
    handle.send(MatrixCmd::Manage(ManageCmd::Leave {
        room_id: old.to_string(),
    }));
    let left = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let event = events.recv().await.expect("worker stopped");
            if let MatrixEvent::Manage(ManageEvent::Left { result, .. }) = event {
                return result;
            }
        }
    })
    .await;
    let [_, last] = lists_of(&other).await;

    // As it was, before anything can fail.
    put_lists(&other, &before).await;
    for (client, room) in [(&other, &old), (&other, &new), (&bob, &new)] {
        let _ = client
            .send(leave_room::v3::Request::new(room.clone()))
            .await;
        let _ = client
            .send(forget_room::v3::Request::new(room.clone()))
            .await;
    }
    handle.send(MatrixCmd::Shutdown);
    let _ = tokio::time::timeout(Duration::from_secs(15), async {
        while events.recv().await.is_some() {}
    })
    .await;
    for client in [&other, &bob] {
        let _ = client.matrix_auth().logout().await;
    }
    let _ = std::fs::remove_dir_all(root);

    known.expect("both rooms are known here");
    left.expect("the room was left").unwrap();
    let has = |list: &serde_json::Value, user: &str, room: &str| {
        let chats = list[user].as_array();
        chats.is_some_and(|chats| chats.contains(&json!(room)))
    };
    let accepted = accepted.expect("the list changed after the invitation was accepted");
    let of_both = [&accepted, &last].map(|list| {
        let there = has(list, &there, "!first:localhost");
        [
            there,
            has(list, &bob_id, new.as_str()),
            has(list, &bob_id, old.as_str()),
        ]
    });
    assert_eq!(
        (of_both, has(&last, &there, "!second:localhost")),
        ([[true, true, true], [true, true, false]], true),
        "chats of the other device, the one accepted, and the one left"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn server_lists_changed_before_the_first_sync_answer_lose_nothing() {
    lists_keep_what_another_device_added("safety-first", true).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn server_lists_changed_while_the_sync_hangs_lose_nothing() {
    lists_keep_what_another_device_added("safety-behind", false).await;
}
