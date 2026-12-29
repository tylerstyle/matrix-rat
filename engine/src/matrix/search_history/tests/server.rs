//! Against the dev homeserver (`--ignored`, one at a time). Each test registers two
//! accounts of its own, so the worker's account holds only the test's rooms.

use std::path::{Path, PathBuf};
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::api::client::receipt::create_receipt::v3::ReceiptType;
use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
use matrix_sdk::ruma::events::receipt::ReceiptThread;
use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
use matrix_sdk::ruma::events::room::topic::RoomTopicEventContent;
use matrix_sdk::ruma::{OwnedEventId, OwnedRoomId};

use super::super::HistoryRun;
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, spawn_app};
use crate::paths::Paths;

pub(super) fn homeserver() -> String {
    std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned())
}

/// A new account on the dev server, logged in with a plain SDK client.
pub(super) async fn account(homeserver: &str, name: &str) -> Client {
    use matrix_sdk::ruma::api::client::account::register::v3::Request as RegisterRequest;
    use matrix_sdk::ruma::api::client::uiaa::{AuthData, RegistrationToken};
    let token = std::env::var("MATRIX_RAT_TEST_REGISTRATION_TOKEN")
        .unwrap_or_else(|_| "devtoken".to_owned());
    let client = Client::builder()
        .homeserver_url(homeserver)
        .build()
        .await
        .expect("client");
    let mut request = RegisterRequest::new();
    request.username = Some(name.to_owned());
    request.password = Some(password(name));
    request.inhibit_login = true;
    if let Err(err) = client.matrix_auth().register(request.clone()).await {
        let mut auth = RegistrationToken::new(token);
        auth.session = err
            .as_uiaa_response()
            .unwrap_or_else(|| panic!("registration failed: {err}"))
            .session
            .clone();
        request.auth = Some(AuthData::RegistrationToken(auth));
        client
            .matrix_auth()
            .register(request)
            .await
            .expect("registration with the token");
    }
    client
        .matrix_auth()
        .login_username(name, &password(name))
        .send()
        .await
        .expect("login");
    client
}

pub(super) fn password(name: &str) -> String {
    format!("pw-{name}")
}

pub(super) fn stamp() -> u128 {
    crate::time::SystemTime::now()
        .duration_since(crate::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

/// A room of `a`'s that `b` has joined.
pub(super) async fn shared_room(a: &Client, b: &Client) -> OwnedRoomId {
    let mut create = CreateRoom::new();
    create.invite = vec![b.user_id().unwrap().to_owned()];
    let room = a.create_room(create).await.expect("room");
    let room_id = room.room_id().to_owned();
    b.join_room_by_id(&room_id).await.expect("join");
    room_id
}

/// Sends `text`, waiting out the server's rate limit; the event's id.
pub(super) async fn say(room: &matrix_sdk::Room, text: String) -> OwnedEventId {
    for _ in 0..30 {
        match room
            .send(RoomMessageEventContent::text_plain(text.as_str()))
            .await
        {
            Ok(sent) => return sent.response.event_id,
            Err(_) => tokio::time::sleep(Duration::from_millis(500)).await,
        }
    }
    panic!("could not send");
}

pub(super) async fn set_topic(room: &matrix_sdk::Room, n: usize) -> OwnedEventId {
    for _ in 0..30 {
        match room
            .send_state_event(RoomTopicEventContent::new(format!("topic {n}")))
            .await
        {
            Ok(sent) => return sent.event_id,
            Err(_) => tokio::time::sleep(Duration::from_millis(500)).await,
        }
    }
    panic!("could not set the topic");
}

/// `b` has read the room up to `event`, as a user who keeps up does.
pub(super) async fn read_up_to(b: &Client, room_id: &OwnedRoomId, event: OwnedEventId) {
    b.sync_once(SyncSettings::default()).await.expect("sync");
    b.get_room(room_id)
        .expect("joined")
        .send_single_receipt(ReceiptType::Read, ReceiptThread::Unthreaded, event)
        .await
        .expect("receipt");
}

/// A profile in a temp folder.
pub(super) fn profile(tag: &str) -> (PathBuf, Paths) {
    let root = crate::matrix::test_folder(tag);
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: tag.into(),
    };
    paths.create_dirs().unwrap();
    (root, paths)
}

/// The worker's events until `found` picks one, within `secs`.
pub(super) async fn until<T>(
    events: &mut crate::matrix::MatrixEventRx,
    secs: u64,
    what: &str,
    mut found: impl FnMut(MatrixEvent) -> Option<T>,
) -> T {
    let wait = async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err) => panic!("login failed: {err}"),
                event => {
                    if let Some(it) = found(event) {
                        return it;
                    }
                }
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(secs), wait)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// How many messages a search for `query` finds.
pub(super) async fn found(
    handle: &MatrixHandle,
    events: &mut crate::matrix::MatrixEventRx,
    generation: u64,
    query: &str,
) -> usize {
    handle.send(MatrixCmd::SearchMessages {
        generation,
        query: query.to_owned(),
    });
    let mut count = 0;
    until(events, 60, "the search", |event| match event {
        MatrixEvent::SearchResults {
            generation: g,
            hits,
            done,
            ..
        } if g == generation => {
            count += hits.len();
            done.then_some(count)
        }
        _ => None,
    })
    .await
}

pub(super) async fn shut_down(handle: MatrixHandle, mut events: crate::matrix::MatrixEventRx) {
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
}

/// The size of what is in `dir`, in bytes.
pub(super) fn size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.metadata() {
            Ok(meta) if meta.is_dir() => size(&entry.path()),
            Ok(meta) => meta.len(),
            Err(_) => 0,
        })
        .sum()
}

/// Messages older than the first sync are found once the run is done; the room,
/// open meanwhile, gets them at its top in order.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn search_finds_messages_older_than_the_first_sync() {
    let homeserver = homeserver();
    let stamp = stamp();
    let a = account(&homeserver, &format!("histfinda{stamp}")).await;
    let b_name = format!("histfindb{stamp}");
    let b = account(&homeserver, &b_name).await;
    let room_id = shared_room(&a, &b).await;
    let room = a.get_room(&room_id).expect("A's room");
    let word = format!("oldestword{stamp}");
    say(&room, format!("{word} is the first of them")).await;
    let mut last = None;
    for i in 1..60 {
        last = Some(say(&room, format!("message {i:02} of the test")).await);
    }
    // B keeps up: its receipt is at the end, so the read-receipt backfill has
    // nothing to fetch and the old messages can come only from the run.
    read_up_to(&b, &room_id, last.unwrap()).await;

    let (root, paths) = profile("history-find");
    let (handle, mut events) = spawn_app(paths, true);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username: b_name.clone(),
        password: password(&b_name).into(),
    });
    let mut generation = 0;
    let mut timeline = Vec::new();
    let mut seen = Vec::new();
    until(&mut events, 120, "the run's end", |event| match event {
        MatrixEvent::Rooms(rooms) => {
            if generation == 0 && rooms.iter().any(|r| r.id == room_id.as_str()) {
                generation = 1;
                handle.send(MatrixCmd::OpenRoom {
                    room_id: room_id.to_string(),
                    generation,
                });
            }
            None
        }
        MatrixEvent::Timeline {
            generation: 1,
            messages,
            ..
        } => {
            timeline = messages;
            None
        }
        MatrixEvent::SearchHistory(run) => {
            let done = matches!(run, HistoryRun::Done { .. });
            seen.push(run);
            done.then_some(())
        }
        _ => None,
    })
    .await;
    assert!(
        matches!(
            seen.as_slice(),
            [
                HistoryRun::Waiting,
                HistoryRun::Running { .. },
                HistoryRun::Done { .. }
            ]
        ),
        "{seen:?}"
    );
    // The index may take a moment to take the last batch in.
    let mut hits = 0;
    for generation in 1..=10 {
        hits = found(&handle, &mut events, generation, &word).await;
        if hits > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert_eq!(hits, 1, "the first message is found");

    // The open room took the older messages in at its top, once each and in order.
    let numbers: Vec<u32> = timeline
        .iter()
        .filter_map(|message| {
            let rest = message.body.strip_prefix("message ")?;
            rest.split(' ').next()?.parse().ok()
        })
        .collect();
    assert!(!numbers.is_empty(), "the open room has its messages");
    assert!(numbers.windows(2).all(|w| w[0] < w[1]), "{numbers:?}");
    assert_eq!(numbers.last(), Some(&59));
    let mut ids: Vec<&str> = timeline.iter().map(|m| m.id.as_str()).collect();
    let shown = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), shown, "no message twice");

    shut_down(handle, events).await;
    let _ = std::fs::remove_dir_all(root);
}

/// A room whose last events hold no message gets its preview from older ones: the
/// latest-event backfill, which comes with the app's queue whatever the setting.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_preview_comes_from_older_messages() {
    let homeserver = homeserver();
    let stamp = stamp();
    let a = account(&homeserver, &format!("histpreva{stamp}")).await;
    let b_name = format!("histprevb{stamp}");
    let b = account(&homeserver, &b_name).await;
    let room_id = shared_room(&a, &b).await;
    let room = a.get_room(&room_id).expect("A's room");
    let word = format!("previewword{stamp}");
    say(&room, format!("{word} before the topics")).await;
    let mut last = None;
    for n in 0..40 {
        last = Some(set_topic(&room, n).await);
    }
    read_up_to(&b, &room_id, last.unwrap()).await;

    let (root, paths) = profile("history-preview");
    let (handle, mut events) = spawn_app(paths, false);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username: b_name.clone(),
        password: password(&b_name).into(),
    });
    until(&mut events, 30, "the login", |event| {
        matches!(event, MatrixEvent::LoggedIn { .. }).then_some(())
    })
    .await;
    // As the app does once it is logged in.
    handle.send(MatrixCmd::Previews(true));
    let mut listed = None;
    let preview = until(&mut events, 40, "the room's preview", |event| {
        let MatrixEvent::Rooms(rooms) = event else {
            return None;
        };
        let room = rooms.into_iter().find(|r| r.id == room_id.as_str())?;
        listed.get_or_insert_with(crate::time::Instant::now);
        room.preview.filter(|preview| preview.contains(&word))
    })
    .await;
    let after = listed.expect("listed").elapsed();
    assert!(after < Duration::from_secs(10), "{after:?}");
    assert!(preview.contains(&word), "{preview}");
    shut_down(handle, events).await;
    let _ = std::fs::remove_dir_all(root);
}
