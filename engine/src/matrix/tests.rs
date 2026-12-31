mod crashing;
mod logging_out;
mod mock_server;
mod paused;
mod stopping_the_sync;
mod syncing;

use std::time::Duration;

use matrix_sdk::{Client, SessionChange};
use tokio::sync::mpsc::unbounded_channel;

use super::keep_tokens::TokenWrites;
use super::login_screen::NEWER_NO_LOGIN;
use super::names::room_display_name;
use super::session_end::SessionEnd;
use super::session_loop::on_session_change;
use super::*;
use crate::model::ItemRef;
use crate::picture_metadata::Metadata;

use mock_server::MockMatrixServer;

/// A token the server no longer takes ends the session, softly or for good; other
/// news does not; and a channel of changes that is closed is listened to no more
/// (it would answer at once, every time).
#[test]
fn a_closed_channel_of_session_changes_is_listened_to_no_more() {
    use matrix_sdk::ruma::api::error::UnknownTokenErrorData;
    use tokio::sync::broadcast::error::RecvError;

    let mut open = true;
    let mut soft = UnknownTokenErrorData::new();
    soft.soft_logout = true;
    assert!(matches!(
        on_session_change(Ok(SessionChange::UnknownToken(soft)), &mut open),
        Some(SessionEnd::SoftLogout)
    ));
    assert!(matches!(
        on_session_change(
            Ok(SessionChange::UnknownToken(UnknownTokenErrorData::new())),
            &mut open
        ),
        Some(SessionEnd::Expired)
    ));
    assert!(on_session_change(Ok(SessionChange::TokensRefreshed), &mut open).is_none());
    assert!(on_session_change(Err(RecvError::Lagged(3)), &mut open).is_none());
    assert!(open);

    // What a receiver whose sender is gone answers, again and again.
    let (sender, mut changes) = tokio::sync::broadcast::channel::<SessionChange>(1);
    drop(sender);
    let closed = changes.try_recv().err();
    assert_eq!(
        closed,
        Some(tokio::sync::broadcast::error::TryRecvError::Closed)
    );
    assert!(on_session_change(Err(RecvError::Closed), &mut open).is_none());
    assert!(!open, "a closed channel would be polled on in a spin");
}

/// The future of the session loop stays small. It is the bottom of the stack of
/// every command the worker handles, and whatever it waits for inline (for
/// `Timelines::handle` among them: see `the_futures_of_handling_a_command_stay_small`
/// in `rooms`) is part of it, and, in a build without optimisation, again on its
/// stack for each place that waits.
///
/// Measured in 1.6 (debug, x86-64): 21.3 KB and 261 KB of stack, with the
/// timeline's build inline in `handle` and the room list's summaries (9 KB) waited
/// for at seven places. With both on the heap: 9.3 KB and 86 KB. The budget leaves
/// room to grow, and fails if a wait of either size comes back.
#[tokio::test]
async fn the_future_of_the_session_loop_stays_small() {
    const BUDGET: usize = 12 * 1024;
    // Only measured: nothing is polled, so no file is opened and nothing is asked
    // of the server.
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (_commands, command_rx) = unbounded_channel();
    let (events, _events) = crate::matrix::matrix_event_channel();
    let nowhere = std::env::temp_dir().join("matrix-rat-never-opened");
    let mut worker = Worker {
        paths: Paths {
            config_dir: nowhere.join("config"),
            data_dir: nowhere.join("data"),
            log_dir: nowhere.join("log"),
            runtime_dir: nowhere.join("run"),
            profile: "it".into(),
        },
        options: WorkerOptions::app(SecretStoreMode::File, false),
        commands: command_rx,
        events,
        fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        fence_is_up: tokio::sync::watch::Sender::new(false),
        #[cfg(not(target_family = "wasm"))]
        client_slot: ActiveClientSlot::default(),
        ended: Ended::default(),
    };
    let active = session::ActiveSession {
        client,
        passphrase: String::new(),
        in_keyring: false,
        keyring_profile: None,
        crypto: Default::default(),
        target: ReauthTarget {
            homeserver: String::new(),
            user_id: String::new(),
            device_id: String::new(),
            kind: ReauthKind::Password,
            client_id: None,
        },
    };
    let left = left::LeftRooms::default();
    let writes = TokenWrites::default();
    let session = worker.run_session(&active, None, &left, &writes);
    let size = std::mem::size_of_val(&session);
    drop(session);
    assert!(
        size <= BUDGET,
        "the future of the session loop is {size} bytes, over {BUDGET}: put what it waits for on the heap"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn room_display_name_on_unnamed_room_keeps_cache_empty() {
    use matrix_sdk::ruma::room_id;

    use super::spaces::fake;

    let server = fake::Server::answering(
        serde_json::json!({}),
        Box::new(|request| {
            if request.method == "POST"
                && request.path == "/_matrix/client/v3/rooms/!fresh:localhost/join"
            {
                Some(fake::Reply::Json(
                    r#"{"room_id":"!fresh:localhost"}"#.to_owned(),
                ))
            } else {
                None
            }
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let room = client
        .join_room_by_id(room_id!("!fresh:localhost"))
        .await
        .unwrap();
    assert!(room.cached_display_name().is_none());

    assert_eq!(room_display_name(&room), UNNAMED_ROOM);
    assert!(
        room.cached_display_name().is_none(),
        "reading a provisional name must not write cached_display_name"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn room_display_name_returns_synced_name_and_hero_name() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::room_id;
    use matrix_sdk_base::RoomDisplayName;

    use super::spaces::fake;

    let syncs = AtomicUsize::new(0);
    let server = fake::Server::answering(
        serde_json::json!({}),
        Box::new(move |request| {
            if request.method == "POST"
                && request.path == "/_matrix/client/v3/rooms/!named:localhost/join"
            {
                return Some(fake::Reply::Json(
                    r#"{"room_id":"!named:localhost"}"#.to_owned(),
                ));
            }
            if !request.path.ends_with("/sync") {
                return None;
            }
            if syncs.fetch_add(1, Ordering::SeqCst) == 0 {
                // First sync: an unnamed DM room with Bob as hero, no !named room yet.
                let dm = serde_json::json!({
                    "state": { "events": [
                        fake::state("m.room.create", "", serde_json::json!({
                            "creator": fake::ME,
                            "room_version": "10",
                        })),
                        fake::state("m.room.member", fake::ME, serde_json::json!({
                            "membership": "join",
                        })),
                        {
                            "type": "m.room.member",
                            "state_key": "@bob:localhost",
                            "sender": "@bob:localhost",
                            "event_id": "$member-bob-dm",
                            "origin_server_ts": 100,
                            "content": { "membership": "join", "displayname": "Bob" },
                        },
                    ] },
                    "timeline": { "events": [], "limited": false },
                    "summary": { "m.joined_member_count": 2, "m.heroes": ["@bob:localhost"] },
                });
                Some(fake::Reply::Json(
                    serde_json::json!({
                        "next_batch": "s1",
                        "rooms": { "join": { "!dm:localhost": dm } },
                    })
                    .to_string(),
                ))
            } else {
                // Second sync: delivers m.room.name for the previously joined !named room.
                let named = fake::joined(
                    false,
                    vec![fake::state(
                        "m.room.name",
                        "",
                        serde_json::json!({ "name": "Doctor Cache Room" }),
                    )],
                );
                Some(fake::Reply::Json(
                    serde_json::json!({
                        "next_batch": "s2",
                        "rooms": { "join": { "!named:localhost": named } },
                    })
                    .to_string(),
                ))
            }
        }),
    )
    .await;
    let client = fake::client(&server).await;

    let dm = client.get_room(room_id!("!dm:localhost")).unwrap();
    assert_eq!(
        dm.cached_display_name(),
        Some(RoomDisplayName::Calculated("Bob".to_owned()))
    );
    assert_eq!(room_display_name(&dm), "Bob");

    let named = client
        .join_room_by_id(room_id!("!named:localhost"))
        .await
        .unwrap();
    assert!(named.cached_display_name().is_none());
    assert_eq!(room_display_name(&named), "Empty Room");
    assert!(named.cached_display_name().is_none());

    client.sync_once(SyncSettings::default()).await.unwrap();
    assert_eq!(
        named.cached_display_name(),
        Some(RoomDisplayName::Named("Doctor Cache Room".to_owned()))
    );
    assert_eq!(room_display_name(&named), "Doctor Cache Room");
}

/// The room list reports each room's latest message.
/// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn rooms_come_with_their_latest_message() {
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let root = std::env::temp_dir().join(format!("matrix-rat-preview-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    // With the app's options: the latest-event backfill runs, as for users.
    let (handle, mut events) = spawn_app(paths, false);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });
    let text = format!("preview {}", std::process::id());
    let mut sent = false;
    let wait = async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) => {
                    let joined = rooms.iter().find(|r| !r.is_pending());
                    if let Some(room) = joined {
                        if !sent {
                            sent = true;
                            // As the app does once it is logged in.
                            handle.send(MatrixCmd::Previews(true));
                            handle.send(MatrixCmd::Send {
                                send: 0,
                                room_id: room.id.clone(),
                                message: crate::format::parse(&text),
                                reply_to: None,
                            });
                        }
                        if let Some(preview) = &room.preview
                            && preview.contains(&text)
                        {
                            return preview.clone();
                        }
                    }
                }
                _ => {}
            }
        }
    };
    let preview = tokio::time::timeout(Duration::from_secs(45), wait)
        .await
        .expect("timed out waiting for the latest message of a room");
    assert_eq!(preview, format!("You: {text}"));
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

/// End-to-end check against a local homeserver. Start one with
/// `scripts/dev-homeserver.sh`, create the user, then run:
/// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn password_login_sync_and_restore() {
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

    let root = std::env::temp_dir().join(format!("matrix-rat-it-{}", std::process::id()));
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();

    async fn until_rooms(events: &mut crate::matrix::MatrixEventRx) -> (bool, Vec<RoomSummary>) {
        let mut needed_login = false;
        let wait = async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::NeedLogin { .. } => needed_login = true,
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms) if !rooms.is_empty() => return rooms,
                    _ => {}
                }
                if needed_login {
                    return Vec::new();
                }
            }
        };
        let rooms = tokio::time::timeout(Duration::from_secs(30), wait)
            .await
            .expect("timed out waiting for rooms");
        (needed_login, rooms)
    }

    // First run: no session, so the worker asks for a login.
    let (handle, mut events) = spawn(paths.clone());
    let (needed_login, _) = until_rooms(&mut events).await;
    assert!(needed_login);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });
    let (_, rooms) = until_rooms(&mut events).await;
    assert!(!rooms.is_empty());
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}

    // Second run: the saved session is restored without logging in again.
    let (handle, mut events) = spawn(paths.clone());
    let (needed_login, rooms) = until_rooms(&mut events).await;
    assert!(!needed_login, "session was not restored");
    assert!(!rooms.is_empty());
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

/// Sends a message into the first joined room and waits for the server to confirm
/// it. Same setup as above; the user must have joined at least one room.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn send_and_see_it_confirmed() {
    use crate::model::SendState;
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let root = std::env::temp_dir().join(format!("matrix-rat-send-{}", std::process::id()));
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
        username,
        password: password.into(),
    });

    let body = format!("integration test {}", std::process::id());
    let wait = async {
        let mut room_id = None;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err)
                | MatrixEvent::Error(err)
                | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) if room_id.is_none() => {
                    let joined = rooms.iter().find(|r| !r.is_pending());
                    if let Some(room) = joined {
                        room_id = Some(room.id.clone());
                        handle.send(MatrixCmd::OpenRoom {
                            room_id: room.id.clone(),
                            generation: 1,
                        });
                        handle.send(MatrixCmd::Send {
                            send: 0,
                            room_id: room.id.clone(),
                            message: crate::format::parse(&format!("**{body}**")),
                            reply_to: None,
                        });
                    }
                }
                MatrixEvent::Timeline {
                    generation: 1,
                    messages,
                    ..
                } => {
                    // The debug output must not contain message text.
                    let debug = format!(
                        "{:?}",
                        MatrixEvent::Timeline {
                            room_id: String::new(),
                            generation: 1,
                            messages: messages.clone(),
                            reached_start: false,
                            detached: None,
                        }
                    );
                    assert!(!debug.contains(&body));
                    let confirmed = messages.iter().any(|m| {
                        m.body.contains(&body)
                            && m.state == SendState::Sent
                            && m.own
                            && m.html.as_deref().is_some_and(|h| h.contains("<strong>"))
                            && matches!(m.item, Some(ItemRef::Event(_)))
                    });
                    if confirmed {
                        return;
                    }
                }
                _ => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(30), wait)
        .await
        .expect("timed out waiting for the sent message");
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

/// What the server has about the poll: the type and the time of each event, oldest first.
async fn about_the_poll(client: &Client, room: &str, poll: &str) -> Vec<(String, u64)> {
    use matrix_sdk::ruma::api::client::relations::get_relating_events::v1::Request;
    use matrix_sdk::ruma::{EventId, RoomId};

    let (room, poll) = (RoomId::parse(room).unwrap(), EventId::parse(poll).unwrap());
    let answer = client.send(Request::new(room, poll)).await;
    let events = answer.expect("what is about the poll").chunk;
    let events = events.iter().rev().map(|event| {
        let kind = event.get_field("type").unwrap().unwrap();
        (kind, event.get_field("origin_server_ts").unwrap().unwrap())
    });
    events.collect()
}

/// A poll from start to end, and a sticker, against a real server: what the worker
/// sends must come back through the SDK's timeline as what the UI shows. The poll is
/// ended right after the vote in it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_poll_is_started_voted_in_and_ended_and_a_sticker_arrives() {
    use crate::model::SendState;
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    // The sticker's picture is a real one on the server: the room it lands in is
    // shared, and every later client that shows it fetches it (an address the
    // server does not have fails each of them).
    let picture = crate::upload::tests::png(64, 64);
    let picture_size = picture.len() as u64;
    let uploader = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    uploader
        .matrix_auth()
        .login_username(&username, &password)
        .initial_device_display_name("matrix-rat sticker test")
        .send()
        .await
        .unwrap();
    let sticker_url = uploader
        .media()
        .upload(&mime::IMAGE_PNG, picture, None)
        .await
        .expect("the sticker's picture is uploaded")
        .content_uri
        .to_string();
    let root = std::env::temp_dir().join(format!("matrix-rat-poll-{}", std::process::id()));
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
        username,
        password: password.into(),
    });

    let question = format!("poll test {}?", std::process::id());
    let sticker = format!("sticker test {}", std::process::id());
    let wait = async {
        let mut room_id: Option<String> = None;
        let mut ending = false;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err)
                | MatrixEvent::Error(err)
                | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) if room_id.is_none() => {
                    if let Some(room) = rooms.iter().find(|r| !r.is_pending()) {
                        room_id = Some(room.id.clone());
                        handle.send(MatrixCmd::OpenRoom {
                            room_id: room.id.clone(),
                            generation: 1,
                        });
                        handle.send(MatrixCmd::SendPoll {
                            room_id: room.id.clone(),
                            question: question.clone(),
                            answers: vec!["one".into(), "  ".into(), "two".into()],
                            disclosed: true,
                            max_selections: 1,
                        });
                        handle.send(MatrixCmd::SendSticker {
                            room_id: room.id.clone(),
                            name: sticker.clone(),
                            url: sticker_url.clone(),
                            dimensions: Some((64, 64)),
                            size: Some(picture_size),
                            mime: Some("image/png".into()),
                        });
                    }
                }
                MatrixEvent::Timeline {
                    generation: 1,
                    messages,
                    ..
                } => {
                    let room_id = room_id.clone().expect("a room is open");
                    let sticker_seen = messages.iter().any(|m| {
                        m.own
                            && m.state == SendState::Sent
                            && m.image
                                .as_ref()
                                .is_some_and(|image| image.sticker && image.name == sticker)
                    });
                    let Some(message) = messages.iter().find(|m| {
                        m.state == SendState::Sent
                            && m.poll.as_ref().is_some_and(|p| p.question == question)
                    }) else {
                        continue;
                    };
                    // Voting needs the event's id, which the server has to give first.
                    let Some(ItemRef::Event(poll_event_id)) = message.item.clone() else {
                        continue;
                    };
                    let poll = message.poll.as_ref().unwrap();
                    // The blank answer was dropped on the way out.
                    let texts: Vec<&str> = poll.answers.iter().map(|a| a.text.as_str()).collect();
                    assert_eq!(texts, ["one", "two"]);
                    assert!(poll.disclosed && !poll.is_multi());
                    // The question is not in what a log line of this event would hold.
                    let debug = format!(
                        "{:?}",
                        MatrixEvent::Timeline {
                            room_id: String::new(),
                            generation: 1,
                            messages: messages.clone(),
                            reached_start: false,
                            detached: None,
                        }
                    );
                    assert!(!debug.contains(&question));
                    if !ending {
                        assert!(message.editable(), "an unvoted own poll can be edited");
                        ending = true;
                        handle.send(MatrixCmd::VotePoll {
                            room_id: room_id.clone(),
                            poll_event_id: poll_event_id.clone(),
                            answers: vec![poll.answers[1].id.clone()],
                        });
                        handle.send(MatrixCmd::EndPoll {
                            room_id,
                            poll_event_id,
                            number: None,
                        });
                    } else if poll.ended && sticker_seen {
                        assert_eq!(poll.winner_max(), 1);
                        assert_eq!(poll.total_voters, 1);
                        assert!(poll.answers[1].own && !poll.answers[0].own);
                        assert!(!message.editable());
                        let about = about_the_poll(&uploader, &room_id, &poll_event_id).await;
                        let kinds: Vec<_> = about.iter().map(|(kind, _)| &kind[..]).collect();
                        let plain = ["response", "end"]
                            .map(|what| format!("org.matrix.msc3381.poll.{what}"));
                        assert!(
                            kinds == plain || kinds == ["m.room.encrypted"; 2],
                            "the vote, then the end: {kinds:?}"
                        );
                        assert!(about[0].1 <= about[1].1);
                        return;
                    }
                }
                _ => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(40), wait)
        .await
        .expect("timed out waiting for the poll and the sticker");
    // Its device is not needed any more; what it uploaded stays.
    let _ = uploader.logout().await;
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

/// A start that could not open the saved session tidies nothing away and waits:
/// "Try again" restores again, from the start; a login is refused only when a newer
/// matrix-rat wrote the session.
#[tokio::test(flavor = "multi_thread")]
async fn try_again_after_a_blocked_start_restores_again() {
    let root = std::env::temp_dir().join(format!("matrix-rat-retry-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "retrytest".into(),
    };
    paths.create_dirs().unwrap();
    std::fs::write(paths.session_file(), b"not a session").unwrap();
    std::fs::create_dir_all(paths.store_dir()).unwrap();
    std::fs::write(paths.store_dir().join("db"), b"keys").unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    let first = tokio::time::timeout(Duration::from_secs(10), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            first,
            MatrixEvent::Blocked {
                hold: Hold::Unusable,
                ..
            }
        ),
        "{first:?}"
    );
    // Nothing was tidied away.
    assert_eq!(
        std::fs::read(paths.session_file()).unwrap(),
        b"not a session"
    );
    assert_eq!(
        std::fs::read(paths.store_dir().join("db")).unwrap(),
        b"keys"
    );
    assert!(events.try_recv().is_err());

    // Mended meanwhile (here: the damaged file moved away by hand): Try again.
    std::fs::remove_file(paths.session_file()).unwrap();
    handle.send(MatrixCmd::RetryRestore);
    let again = tokio::time::timeout(Duration::from_secs(10), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(again, MatrixEvent::NeedLogin { .. }), "{again:?}");
    // On a login screen that is not after a blocked start, it is nothing.
    handle.send(MatrixCmd::RetryRestore);
    handle.send(MatrixCmd::Shutdown);
    while let Some(event) = events.recv().await {
        assert!(
            !matches!(
                event,
                MatrixEvent::NeedLogin { .. } | MatrixEvent::Blocked { .. }
            ),
            "{event:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A start blocked by a newer matrix-rat's profile takes no login of any kind (it
/// would set that profile aside): each says why, and nothing of the profile changes;
/// "Try again" still restores again.
#[tokio::test(flavor = "multi_thread")]
async fn a_profile_of_a_newer_matrix_rat_takes_no_login() {
    let root = std::env::temp_dir().join(format!("matrix-rat-newer-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "newertest".into(),
    };
    paths.create_dirs().unwrap();
    let newer = r#"{"format":99,"since":"9.1.0"}"#;
    std::fs::write(paths.data_dir.join("format"), newer).unwrap();
    std::fs::write(paths.session_file(), b"a newer session").unwrap();
    std::fs::create_dir_all(paths.store_dir()).unwrap();
    std::fs::write(paths.store_dir().join("db"), b"keys").unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    let first = tokio::time::timeout(Duration::from_secs(10), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            first,
            MatrixEvent::Blocked {
                hold: Hold::Newer,
                ..
            }
        ),
        "{first:?}"
    );
    for login in [
        MatrixCmd::LoginPassword {
            homeserver: "http://127.0.0.1:9".to_owned(),
            username: "alice".to_owned(),
            password: Secret::new("alicepass".to_owned()),
        },
        MatrixCmd::LoginBrowser {
            homeserver: "http://127.0.0.1:9".to_owned(),
        },
        MatrixCmd::LoginQr {
            request: 1,
            homeserver: "http://127.0.0.1:9".to_owned(),
        },
    ] {
        handle.send(login);
        let answer = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .unwrap()
            .unwrap();
        let MatrixEvent::LoginFailed(why) = answer else {
            panic!("a login was taken: {answer:?}");
        };
        assert_eq!(why, NEWER_NO_LOGIN);
        assert!(events.try_recv().is_err());
    }
    // Nothing of the profile changed.
    assert_eq!(
        std::fs::read_to_string(paths.data_dir.join("format")).unwrap(),
        newer
    );
    assert_eq!(
        std::fs::read(paths.session_file()).unwrap(),
        b"a newer session"
    );
    assert_eq!(
        std::fs::read(paths.store_dir().join("db")).unwrap(),
        b"keys"
    );
    let entries = std::fs::read_dir(&paths.data_dir).unwrap().count();
    handle.send(MatrixCmd::RetryRestore);
    let again = tokio::time::timeout(Duration::from_secs(10), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            again,
            MatrixEvent::Blocked {
                hold: Hold::Newer,
                ..
            }
        ),
        "{again:?}"
    );
    assert_eq!(std::fs::read_dir(&paths.data_dir).unwrap().count(), entries);
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
}

/// A message or files handed over while there is no session (here: before the login,
/// and while one is under way) are answered at once as not sent, so that they go
/// back to their conversation; a big upload fails, to be tried again. Before, they
/// were dropped without a word: the text was gone, and the app waited for an answer
/// for good (a reload held, the files kept on disk).
#[tokio::test(flavor = "multi_thread")]
async fn a_message_with_no_session_to_go_in_is_answered_as_not_sent() {
    use crate::files::PickedFile;

    let root = std::env::temp_dir().join(format!("matrix-rat-nosession-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "nosessiontest".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    let send = |send: u64| MatrixCmd::Send {
        send,
        room_id: "!room:localhost".into(),
        message: crate::format::parse("hello"),
        reply_to: None,
    };
    let files = |send: u64| MatrixCmd::SendFiles {
        metadata: Metadata::Keep,
        send,
        room_id: "!room:localhost".into(),
        files: vec![std::path::PathBuf::from("/nowhere/notes.txt").into()],
        caption: None,
        reply_to: None,
        noted: Vec::new(),
    };
    let change = |send: u64| MatrixCmd::Edit {
        send,
        room_id: "!room:localhost".into(),
        item: ItemRef::Event("$ours:localhost".into()),
        message: crate::format::parse("better"),
    };
    let in_thread = |command: MatrixCmd| MatrixCmd::InThread {
        root: "$root:localhost".into(),
        command: Box::new(command),
    };
    // What came back, in order: texts and files by number, big uploads by theirs.
    async fn answers(events: &mut crate::matrix::MatrixEventRx, count: usize) -> Vec<String> {
        let mut answered = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), async {
            while answered.len() < count {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::TextNotSent { send, reason }
                    | MatrixEvent::FilesNotSent { send, reason } => {
                        assert_eq!(reason, "Could not send: not connected");
                        answered.push(format!("not sent {send}"));
                    }
                    MatrixEvent::EditNotSent { send, .. } => {
                        answered.push(format!("not changed {send}"));
                    }
                    MatrixEvent::BigUpload(update) => {
                        assert_eq!(
                            update.state,
                            BigUploadState::Failed("Could not send: not connected".into())
                        );
                        answered.push(format!("upload {} failed", update.upload));
                    }
                    MatrixEvent::TextQueued(send) => panic!("{send} was queued"),
                    MatrixEvent::FilesSent(send) => panic!("{send} was sent"),
                    _ => {}
                }
            }
        })
        .await
        .expect("all are answered");
        answered
    }

    // Before a login.
    handle.send(send(5));
    handle.send(in_thread(send(6)));
    handle.send(files(7));
    handle.send(in_thread(files(8)));
    handle.send(change(11));
    handle.send(in_thread(change(12)));
    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Start {
        metadata: Metadata::Keep,
        upload: 1,
        attempt: 2,
        room_id: "!room:localhost".into(),
        file: PickedFile::from_bytes("film.mp4", "video/mp4", vec![7; 10]),
        caption: None,
        reply_to: None,
    }));
    assert_eq!(
        answers(&mut events, 7).await,
        [
            "not sent 5",
            "not sent 6",
            "not sent 7",
            "not sent 8",
            "not changed 11",
            "not changed 12",
            "upload 1 failed"
        ]
    );

    // While a login is under way (to a server that never answers).
    let server = spaces::fake::Server::answering(
        serde_json::json!({}),
        Box::new(|_| Some(spaces::fake::Reply::Never)),
    )
    .await;
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.url.clone(),
        username: "alice".to_owned(),
        password: "alicepass".to_owned().into(),
    });
    // Until the server has been asked, the login may not be under way yet.
    tokio::time::timeout(Duration::from_secs(10), async {
        while server.requests().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the login asks the server");
    handle.send(send(9));
    handle.send(files(10));
    assert_eq!(answers(&mut events, 2).await, ["not sent 9", "not sent 10"]);
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
}

/// A message the send queue kept from an earlier run (the app was closed, or
/// ended, before it went) goes out at the next start, also when its room is never
/// opened. Before, it waited until the room's timeline was built, which only
/// opening the room does.
#[test]
fn a_message_kept_from_an_earlier_run_goes_out_at_the_next_start() {
    // With a room in its store, the worker of a test build went deeper than the 2 MiB
    // a thread of tokio's has by default (it overflowed in the 20 s the test waits
    // without the fix, which aborts every test of the run): its threads get more.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(16 << 20)
        .enable_all()
        .build()
        .unwrap();
    let test = runtime.spawn(message_kept_from_an_earlier_run_goes_out());
    if let Err(err) = runtime.block_on(test) {
        std::panic::resume_unwind(err.into_panic());
    }
}

async fn message_kept_from_an_earlier_run_goes_out() {
    use std::sync::atomic::Ordering;
    const ROOM: &str = "!waited:localhost";

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-waited-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "waitedtest".into(),
    };
    paths.create_dirs().unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for the first sync");
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}

    // The earlier run: a room it was in, and a message for it that the queue held
    // when the app ended (here the queue is off, so it never goes).
    let passphrase: String = {
        let v: serde_json::Value =
            serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
        v["passphrase"].as_str().unwrap().to_owned()
    };
    {
        let rooms = spaces::fake::Server::start(
            serde_json::json!({ "join": { ROOM: spaces::fake::joined(false, vec![]) } }),
        )
        .await;
        let client = matrix_sdk::Client::builder()
            .homeserver_url(&rooms.url)
            .sqlite_store(paths.store_dir(), Some(&passphrase))
            .build()
            .await
            .unwrap();
        let session =
            matrix_sdk::AuthSession::Matrix(matrix_sdk::authentication::matrix::MatrixSession {
                meta: matrix_sdk::SessionMeta {
                    user_id: "@alice:localhost".try_into().unwrap(),
                    device_id: "SOFTDEV1".into(),
                },
                tokens: matrix_sdk::authentication::SessionTokens {
                    access_token: "tok_1".into(),
                    refresh_token: None,
                },
            });
        client.restore_session(session).await.unwrap();
        client
            .sync_once(matrix_sdk::config::SyncSettings::default())
            .await
            .unwrap();
        client.send_queue().set_enabled(false).await;
        let room_id = <&matrix_sdk::ruma::RoomId>::try_from(ROOM).unwrap();
        let room = client.get_room(room_id).expect("the room is known");
        room.send_queue()
            .send(
                matrix_sdk::ruma::events::room::message::RoomMessageEventContent::text_plain(
                    "kept",
                )
                .into(),
            )
            .await
            .unwrap();
        assert_eq!(server.messages.load(Ordering::SeqCst), 0);
    }

    // The next start sends it, with nothing opened.
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    let sent = tokio::time::timeout(Duration::from_secs(20), async {
        while server.messages.load(Ordering::SeqCst) == 0 {
            tokio::select! {
                Some(event) = events.recv() => {
                    if let MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) = event {
                        panic!("{e}");
                    }
                }
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    })
    .await;
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
    assert!(
        sent.is_ok(),
        "the message kept from the earlier run was not sent"
    );
}

/// The app has to tell the two apart: after a login the first lists of rooms are parts
/// of the whole, and at a start with a saved session the first one is whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_is_told_before_its_session_and_a_saved_session_comes_without_one() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-new-login-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "newlogin".into(),
    };
    paths.create_dirs().unwrap();
    // What came until the session was synced, as far as it says how that began.
    let begun = async |events: &mut crate::matrix::MatrixEventRx| {
        let mut seen = Vec::new();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::NewLogin => seen.push("login"),
                    MatrixEvent::LoggedIn { .. } => seen.push("session"),
                    MatrixEvent::Sync(SyncStatus::Synced) => return,
                    _ => {}
                }
            }
        })
        .await
        .expect("no sync");
        seen
    };

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    assert_eq!(begun(&mut events).await, ["login", "session"]);
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert_eq!(begun(&mut events).await, ["session"]);

    // A login again to the same session is one, too.
    server.expire_soft.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(15), async {
        while !matches!(
            events.recv().await.expect("worker stopped"),
            MatrixEvent::NeedReauth { .. }
        ) {}
    })
    .await
    .expect("no login was asked for");
    handle.send(MatrixCmd::ReauthPassword {
        password: String::from("pw").into(),
    });
    assert_eq!(begun(&mut events).await, ["login", "session"]);
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
}

/// What this crate logs on this thread while it lives.
fn thread_log() -> crate::logging::ThreadLog {
    crate::logging::ThreadLog::start("off,matrix_rat_engine=info")
}

/// How `serve` runs on a configuration whose value for the metadata of pictures is not
/// understood, beside another such key: it removes it, and the log says so without the
/// values.
#[cfg(not(target_family = "wasm"))]
#[test]
fn serve_removes_picture_metadata_where_the_value_is_not_understood() {
    use crate::agent::serve::worker_options;
    use crate::config::Config;

    let options = |source: &str| {
        let config = Config::parse(source).unwrap();
        let log = thread_log();
        (worker_options(&config), log.text())
    };
    let (wrong, log) = options("remove_picture_metadata = \"yes\"\nmouse = \"maybe\"");
    assert_eq!(
        wrong,
        WorkerOptions::serve(Config::default().secret_store, Metadata::Remove)
    );
    assert!(
        log.contains("but `remove_picture_metadata` counts as on") && log.contains("`mouse`"),
        "{log}"
    );
    assert!(!log.contains("yes") && !log.contains("maybe"), "{log}");
    for (source, metadata) in [
        ("remove_picture_metadata = true", Metadata::Remove),
        ("remove_picture_metadata = false", Metadata::Keep),
        ("", Metadata::Keep),
    ] {
        let (right, log) = options(source);
        assert_eq!(right.metadata, metadata, "{source}");
        assert!(log.is_empty(), "{log}");
    }
}

/// `serve`'s worker holds the clients of the agent channel to the setting it was
/// started with: a picture that cannot be cleaned does not go, whatever it is called,
/// and the client hears why; no command of its says otherwise.
#[cfg(not(target_family = "wasm"))]
#[tokio::test(flavor = "multi_thread")]
async fn serve_holds_its_clients_to_the_picture_metadata_setting() {
    use crate::picture_metadata::tests::heic;

    let server = MockMatrixServer::start_with_room(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-metadata-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "metadatatest".into(),
    };
    paths.create_dirs().unwrap();
    let options = WorkerOptions::serve(SecretStoreMode::File, Metadata::Remove);
    assert_eq!(
        WorkerOptions::serve(SecretStoreMode::File, Metadata::Keep),
        WorkerOptions::agent(SecretStoreMode::File)
    );
    let (handle, mut events) = spawn_with(paths.clone(), options);
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    let refused = tokio::time::timeout(Duration::from_secs(30), async {
        let (mut synced, mut saw_room, mut asked) = (false, false, false);
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => synced = true,
                MatrixEvent::Rooms(rooms) => {
                    saw_room |= rooms.iter().any(|room| room.id == "!room:localhost");
                }
                MatrixEvent::Agent(AgentEvent::Sent { result, .. }) => return result,
                _ => {}
            }
            if synced && saw_room && !asked {
                asked = true;
                let places = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
                handle.send(MatrixCmd::Agent(AgentCmd::Upload {
                    request: 1,
                    room_id: "!room:localhost".into(),
                    file: Box::new(agent::FileToSend {
                        name: "notes.txt".into(),
                        bytes: heic(),
                        signature: None,
                        caption: None,
                        reply_to: None,
                        key: None,
                        place: places.try_acquire_owned().unwrap(),
                    }),
                }));
            }
        }
    })
    .await
    .expect("an answer");
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
    let why = refused.unwrap_err();
    assert!(why.contains("only without their metadata"), "{why}");
}

#[tokio::test]
async fn offline_client_tracked_registers_client_in_slot_immediately() {
    let dir = std::env::temp_dir().join(format!("matrix-rat-tracked-slot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let paths = Paths {
        config_dir: dir.join("config"),
        data_dir: dir.join("data"),
        log_dir: dir.join("log"),
        runtime_dir: dir.join("run"),
        profile: "test-tracked-slot".into(),
    };
    paths.create_dirs().unwrap();
    let slot = ActiveClientSlot::default();
    assert!(!slot.is_alive());
    let (client, crypto) = session::offline_client_tracked(
        &paths,
        "http://127.0.0.1:1",
        "test-secret",
        false,
        Some(&slot),
    )
    .await
    .unwrap();
    assert!(
        slot.is_alive(),
        "offline_client_tracked must register Client immediately after build"
    );
    assert!(crypto.is_open());
    drop(client);
    assert!(!slot.is_alive());
    assert!(
        !crypto.is_open(),
        "the way to the crypto store held it open"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

pub(super) const TURNS: usize = 50;

/// The order of the room list in a second session with a kept store, after a message
/// came for the room at the bottom, its latest message shown or not (`previews`; in
/// the first session they are on): the ids, top first.
async fn order_after_a_message(previews: bool) -> Vec<String> {
    use super::spaces::fake;
    use serde_json::{Value, json};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let said = |id: &str, at: u64, body: &str| {
        json!({
            "type": "m.room.message",
            "event_id": id,
            "sender": "@bob:localhost",
            "origin_server_ts": at,
            "content": { "msgtype": "m.text", "body": body },
        })
    };
    // `stamp` is the room's place in the server's order.
    let room = |name: &str, stamp: u64, message: Value| {
        json!({
            "name": name,
            "initial": true,
            "bump_stamp": stamp,
            "required_state": [
                fake::state("m.room.create", "", json!({ "creator": fake::ME })),
                fake::state("m.room.member", fake::ME, json!({ "membership": "join" })),
            ],
            "timeline": [message],
        })
    };
    let news = Arc::new(AtomicBool::new(false));
    let sync = fake::syncing({
        let news = news.clone();
        move |answer| match answer {
            0 => Some(json!({
                "!top:localhost": room("Top", 200, said("$top", 2_000, "later")),
                "!low:localhost": room("Low", 100, said("$low", 1_000, "long ago")),
            })),
            1 if news.load(Ordering::SeqCst) => Some(json!({ "!low:localhost": {
                "bump_stamp": 300,
                "timeline": [said("$news", 3_000, "news")],
            } })),
            _ => None,
        }
    });
    let server = fake::Server::answering(json!({}), Box::new(sync)).await;
    let root = std::env::temp_dir().join(format!(
        "matrix-rat-order-{previews}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "order".into(),
    };
    paths.create_dirs().unwrap();
    // Reads on until the list is as `wanted`, for some seconds; answers with the last.
    async fn list_until(
        events: &mut MatrixEventRx,
        wanted: impl Fn(&[RoomSummary]) -> bool,
    ) -> Vec<RoomSummary> {
        let mut last = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(8), async {
            while !wanted(&last) {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Rooms(rooms) => last = rooms,
                    _ => {}
                }
            }
        })
        .await;
        last
    }
    async fn logged_in(events: &mut MatrixEventRx) {
        let there = async {
            while !matches!(
                events.recv().await.expect("worker stopped"),
                MatrixEvent::LoggedIn { .. }
            ) {}
        };
        let there = tokio::time::timeout(Duration::from_secs(15), there).await;
        there.expect("logged in");
    }
    let ids = |rooms: &[RoomSummary]| -> Vec<String> {
        rooms.iter().map(|room| room.id.clone()).collect()
    };

    // The first session, with previews: each room gets its latest message.
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    logged_in(&mut events).await;
    handle.send(MatrixCmd::Previews(true));
    let first = list_until(&mut events, |rooms| {
        rooms.len() == 2 && rooms.iter().all(|room| room.preview.is_some())
    })
    .await;
    assert!(first.iter().all(|room| room.preview.is_some()));
    assert_eq!(ids(&first), ["!top:localhost", "!low:localhost"]);
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}

    // The second one: the message has come meanwhile.
    news.store(true, Ordering::SeqCst);
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    logged_in(&mut events).await;
    handle.send(MatrixCmd::Previews(previews));
    let last = list_until(&mut events, |rooms| {
        rooms
            .first()
            .is_some_and(|room| room.id == "!low:localhost")
    })
    .await;
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
    let shown = last.iter().any(|room| room.preview.is_some());
    assert!(previews || !shown, "no line is made while they are off");
    ids(&last)
}

/// The SDK sorts the room list by the time of each room's latest message. It keeps that
/// time with the room, and goes on with it only for rooms that are followed. Without
/// previews nobody here asks for that: the SDK's sync does, for each room it brings news
/// of. Should it stop to, the room would keep its old place, with a time from when the
/// previews were on.
#[tokio::test(flavor = "multi_thread")]
async fn a_room_with_a_new_message_moves_up_with_previews_and_without_them() {
    for previews in [true, false] {
        assert_eq!(
            order_after_a_message(previews).await,
            ["!low:localhost", "!top:localhost"],
            "previews: {previews}"
        );
    }
}
