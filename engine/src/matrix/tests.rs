use super::names::room_display_name;
use super::*;
use crate::format::Outgoing;
use crate::matrix::sync_start_stop::{SYNC_PAUSE_STOP_TIMEOUT, SYNC_STOP_AGAIN};
use crate::model::ItemRef;
use crate::picture_metadata::Metadata;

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

struct MockMatrixServer {
    base_url: String,
    expire_soft: std::sync::Arc<std::sync::atomic::AtomicBool>,
    expire_hard: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Every sync is answered with what the client cannot read.
    bad_sync: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Every sync gets no answer, ever: a hung server.
    stall_sync: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Sync requests so far.
    syncs: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Sync requests are held, never answered, as a long poll that does not end:
    /// one goes only when the client closes it, which it does when its sync stops.
    hold_sync: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Sync requests held now ([`Self::hold_sync`]).
    held_syncs: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Messages sent so far (`PUT …/send/m.room.message/…`), each try.
    messages: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Every message sent is answered 503: a passing failure.
    fail_sends: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Every sync asked from a position is answered 500: a server that fails on the
    /// session's position.
    fail_pos: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Syncs asked from no position (a fresh start of a sync session) once the server
    /// has failed on a position.
    fresh_syncs: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Logins get a refresh token too, and every refresh is answered as one with a
    /// token used before: 403 `M_FORBIDDEN`.
    refuse_refresh: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Before [`Self::refuse_refresh`] does so, one refresh is answered with new
    /// tokens, which run out like the first ones.
    refresh_once: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The next message sent is held until [`Self::let_send_go`] says so, then answered
    /// as one with an access token that ran out.
    expire_send: std::sync::Arc<std::sync::atomic::AtomicBool>,
    let_send_go: std::sync::Arc<tokio::sync::Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for MockMatrixServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockMatrixServer {
    async fn start(different_reauth_device: bool) -> Self {
        Self::start_inner(different_reauth_device, false).await
    }

    async fn start_with_room(different_reauth_device: bool) -> Self {
        Self::start_inner(different_reauth_device, true).await
    }

    async fn start_inner(different_reauth_device: bool, include_room: bool) -> Self {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let expire_soft = Arc::new(AtomicBool::new(false));
        let expire_hard = Arc::new(AtomicBool::new(false));
        let bad_sync = Arc::new(AtomicBool::new(false));
        let stall_sync = Arc::new(AtomicBool::new(false));
        let syncs = Arc::new(AtomicUsize::new(0));
        let hold_sync = Arc::new(AtomicBool::new(false));
        let held_syncs = Arc::new(AtomicUsize::new(0));
        let messages = Arc::new(AtomicUsize::new(0));
        let logins = Arc::new(AtomicUsize::new(0));
        let fail_sends = Arc::new(AtomicBool::new(false));
        let fail_pos = Arc::new(AtomicBool::new(false));
        let fresh_syncs = Arc::new(AtomicUsize::new(0));
        let pos_failures = Arc::new(AtomicUsize::new(0));
        let refuse_refresh = Arc::new(AtomicBool::new(false));
        let refresh_once = Arc::new(AtomicBool::new(false));
        let expire_send = Arc::new(AtomicBool::new(false));
        let let_send_go = Arc::new(tokio::sync::Notify::new());

        let es = expire_soft.clone();
        let eh = expire_hard.clone();
        let bad = bad_sync.clone();
        let stall = stall_sync.clone();
        let counted = syncs.clone();
        let hold = hold_sync.clone();
        let held = held_syncs.clone();
        let sent = messages.clone();
        let failing = fail_sends.clone();
        let failing_pos = fail_pos.clone();
        let fresh = fresh_syncs.clone();
        let pos_failed = pos_failures.clone();
        let used_refresh = refuse_refresh.clone();
        let good_refresh = refresh_once.clone();
        let expiring_send = expire_send.clone();
        let send_goes = let_send_go.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let es = es.clone();
                let eh = eh.clone();
                let bad = bad.clone();
                let stall = stall.clone();
                let counted = counted.clone();
                let hold = hold.clone();
                let held = held.clone();
                let sent = sent.clone();
                let logins = logins.clone();
                let failing = failing.clone();
                let sent = sent.clone();
                let failing_pos = failing_pos.clone();
                let fresh = fresh.clone();
                let pos_failed = pos_failed.clone();
                let used_refresh = used_refresh.clone();
                let good_refresh = good_refresh.clone();
                let expiring_send = expiring_send.clone();
                let send_goes = send_goes.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let mut lines = req.lines();
                    let first = lines.next().unwrap_or("");
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let raw_path = parts.next().unwrap_or("/");
                    let path = raw_path.split('?').next().unwrap_or("/");
                    let auth_tok = lines.clone().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("authorization").then(|| {
                            v.trim()
                                .strip_prefix("Bearer ")
                                .unwrap_or(v.trim())
                                .to_owned()
                        })
                    });

                    if path.contains("sync") && stall.load(Ordering::SeqCst) {
                        counted.fetch_add(1, Ordering::SeqCst);
                        // Held open, never answered.
                        let _stream = stream;
                        return std::future::pending::<()>().await;
                    }
                    let (status, body) = if path == "/_matrix/client/versions" {
                        (
                            "200 OK",
                            r#"{"versions":["v1.11"],"unstable_features":{"org.matrix.simplified_msc3575":true}}"#.to_owned(),
                        )
                    } else if path == "/_matrix/client/v3/login" && method == "GET" {
                        (
                            "200 OK",
                            r#"{"flows":[{"type":"m.login.password"}]}"#.to_owned(),
                        )
                    } else if path == "/_matrix/client/v3/login" && method == "POST" {
                        let count = logins.fetch_add(1, Ordering::SeqCst) + 1;
                        let dev = if count > 1 && different_reauth_device {
                            "OTHERDEV"
                        } else {
                            "SOFTDEV1"
                        };
                        let refresh = if used_refresh.load(Ordering::SeqCst) {
                            format!(r#","refresh_token":"ref_{count}","expires_in_ms":60000"#)
                        } else {
                            String::new()
                        };
                        (
                            "200 OK",
                            format!(
                                r#"{{"user_id":"@alice:localhost","device_id":"{dev}","access_token":"tok_{count}"{refresh}}}"#
                            ),
                        )
                    } else if path == "/_matrix/client/v3/refresh"
                        && good_refresh.swap(false, Ordering::SeqCst)
                    {
                        (
                            "200 OK",
                            r#"{"access_token":"tok_1_again","refresh_token":"ref_1_again","expires_in_ms":60000}"#.to_owned(),
                        )
                    } else if path == "/_matrix/client/v3/refresh"
                        && used_refresh.load(Ordering::SeqCst)
                    {
                        (
                            "403 Forbidden",
                            r#"{"errcode":"M_FORBIDDEN","error":"refresh token isn't valid anymore"}"#.to_owned(),
                        )
                    } else if path.contains("sync") {
                        counted.fetch_add(1, Ordering::SeqCst);
                        if hold.load(Ordering::SeqCst) {
                            // Read on (the rest of the request may come apart) until
                            // the client closes the connection or it breaks.
                            held.fetch_add(1, Ordering::SeqCst);
                            let mut rest = [0u8; 1024];
                            while matches!(stream.read(&mut rest).await, Ok(n) if n > 0) {}
                            held.fetch_sub(1, Ordering::SeqCst);
                            return;
                        }
                        let from_pos = raw_path.contains("pos=");
                        if !from_pos && pos_failed.load(Ordering::SeqCst) > 0 {
                            fresh.fetch_add(1, Ordering::SeqCst);
                        }
                        let is_tok1 = matches!(auth_tok.as_deref(), Some("tok_1" | "tok_1_again"));
                        if from_pos && failing_pos.load(Ordering::SeqCst) {
                            pos_failed.fetch_add(1, Ordering::SeqCst);
                            (
                                "500 Internal Server Error",
                                r#"{"errcode":"M_UNKNOWN","error":"internal"}"#.to_owned(),
                            )
                        } else if bad.load(Ordering::SeqCst) {
                            // A `pos` that is not a string: the client cannot take it in.
                            ("200 OK", r#"{"pos":5,"lists":{},"rooms":{}}"#.to_owned())
                        } else if is_tok1 && eh.load(Ordering::SeqCst) {
                            (
                                "401 Unauthorized",
                                r#"{"errcode":"M_UNKNOWN_TOKEN","error":"hard expired","soft_logout":false}"#.to_owned(),
                            )
                        } else if is_tok1 && es.load(Ordering::SeqCst) {
                            (
                                "401 Unauthorized",
                                r#"{"errcode":"M_UNKNOWN_TOKEN","error":"soft expired","soft_logout":true}"#.to_owned(),
                            )
                        } else if include_room {
                            (
                                "200 OK",
                                r#"{"pos":"1","lists":{"all_rooms":{"count":1}},"rooms":{"!room:localhost":{"name":"Test Room","initial":true,"required_state":[{"type":"m.room.create","state_key":"","sender":"@alice:localhost","event_id":"$c1","origin_server_ts":1,"content":{"creator":"@alice:localhost"}},{"type":"m.room.member","state_key":"@alice:localhost","sender":"@alice:localhost","event_id":"$m1","origin_server_ts":2,"content":{"membership":"join"}}],"timeline":[]}}}"#.to_owned(),
                            )
                        } else {
                            ("200 OK", r#"{"pos":"1","lists":{},"rooms":{}}"#.to_owned())
                        }
                    } else if method == "PUT" && path.contains("/send/m.room.message/") {
                        let n = sent.fetch_add(1, Ordering::SeqCst);
                        if expiring_send.swap(false, Ordering::SeqCst) {
                            send_goes.notified().await;
                            (
                                "401 Unauthorized",
                                r#"{"errcode":"M_UNKNOWN_TOKEN","error":"expired","soft_logout":true}"#.to_owned(),
                            )
                        } else if failing.load(Ordering::SeqCst) {
                            (
                                "503 Service Unavailable",
                                r#"{"errcode":"M_UNKNOWN","error":"unavailable"}"#.to_owned(),
                            )
                        } else {
                            ("200 OK", format!(r#"{{"event_id":"$sent{n}:localhost"}}"#))
                        }
                    } else if method == "GET" && path.contains("/state/m.room.encryption") {
                        // No room here is encrypted: sending asks before it sends.
                        (
                            "404 Not Found",
                            r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#.to_owned(),
                        )
                    } else if path.starts_with("/_matrix/client/") {
                        ("200 OK", "{}".to_owned())
                    } else {
                        ("404 Not Found", "{}".to_owned())
                    };

                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });

        Self {
            base_url,
            expire_soft,
            expire_hard,
            bad_sync,
            stall_sync,
            syncs,
            hold_sync,
            held_syncs,
            messages,
            fail_sends,
            fail_pos,
            fresh_syncs,
            refuse_refresh,
            refresh_once,
            expire_send,
            let_send_go,
            task,
        }
    }
}

async fn store_ed25519_key(paths: &Paths, homeserver: &str, passphrase: &str) -> String {
    let client = matrix_sdk::Client::builder()
        .homeserver_url(homeserver)
        .sqlite_store(paths.store_dir(), Some(passphrase))
        .build()
        .await
        .unwrap();
    let meta = matrix_sdk::SessionMeta {
        user_id: "@alice:localhost".try_into().unwrap(),
        device_id: "SOFTDEV1".into(),
    };
    let session =
        matrix_sdk::AuthSession::Matrix(matrix_sdk::authentication::matrix::MatrixSession {
            meta,
            tokens: matrix_sdk::authentication::SessionTokens {
                access_token: "inspect".into(),
                refresh_token: None,
            },
        });
    client.restore_session(session).await.unwrap();
    client.encryption().ed25519_key().await.unwrap_or_default()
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

/// The sync keeps failing in the app (on an iPhone, 2026-12-03, the event cache held what
/// its store never got; here the server sends what the app cannot read). The SDK's
/// offline mode started the sync again at once each time, about once a second, and the
/// bar blinked. Now: a few
/// starts with pauses that grow, offline said once after the grace and nothing else
/// meanwhile, what failed told (and a reload offered from the third failure), and once
/// the server answers well again, synced after the sync has held.
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_that_keeps_failing_slows_down_and_says_offline_once() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-flap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "flaptest".into(),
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
    .expect("timed out waiting for initial sync");
    // What the start still had on its way (a second `Synced`: the first state is told
    // once by itself and once by its subscriber).
    let _ = tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            events.recv().await.expect("worker stopped");
        }
    })
    .await;

    // Failing for 9 s: failures at about 0, 0, 1, 3 and 7 s.
    server.bad_sync.store(true, Ordering::SeqCst);
    let before = server.syncs.load(Ordering::SeqCst);
    let began = crate::time::Instant::now();
    let mut statuses = Vec::new();
    let mut troubles = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(9), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Sync(status) => statuses.push((began.elapsed(), status)),
                MatrixEvent::SyncTrouble(trouble) => troubles.push(trouble),
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
    })
    .await;
    let requests = server.syncs.load(Ordering::SeqCst) - before;
    // Two syncs per start (the room list's and the encryption's), five starts or so;
    // the SDK's own mode: one start per answer, hundreds in 9 s against this server.
    assert!(
        (3..=24).contains(&requests),
        "{requests} sync requests in 9 s"
    );
    assert_eq!(
        statuses
            .iter()
            .map(|(_, status)| status)
            .collect::<Vec<_>>(),
        [&SyncStatus::Offline],
        "{statuses:?}"
    );
    let offline_after = statuses[0].0;
    assert!(
        offline_after >= sync_retry::GRACE && offline_after < Duration::from_secs(5),
        "offline after {offline_after:?}"
    );
    assert!((4..=7).contains(&troubles.len()), "{troubles:?}");
    for (n, trouble) in troubles.iter().enumerate() {
        assert_eq!(trouble.why, "unreadable answer");
        assert_eq!(trouble.in_a_row, u32::try_from(n + 1).unwrap());
        assert_eq!(
            trouble.reload,
            trouble.in_a_row >= sync_retry::RELOAD_AFTER,
            "{trouble:?}"
        );
    }

    // The server is well again, and the app comes back to the page: the start comes
    // at once, and the bar says synced once the sync has held.
    server.bad_sync.store(false, Ordering::SeqCst);
    handle.send(MatrixCmd::NudgeSync);
    let back = crate::time::Instant::now();
    let mut reload_withdrawn = false;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                MatrixEvent::Sync(other) => panic!("{other:?} before synced"),
                MatrixEvent::SyncTrouble(trouble) => {
                    assert!(!trouble.reload, "{trouble:?}");
                    reload_withdrawn = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for the sync to hold again");
    assert!(back.elapsed() >= sync_retry::SETTLE, "{:?}", back.elapsed());
    // The withdrawal comes right after `Synced`.
    if !reload_withdrawn {
        let trouble = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let MatrixEvent::SyncTrouble(trouble) =
                    events.recv().await.expect("worker stopped")
                {
                    return trouble;
                }
            }
        })
        .await
        .expect("the reload offer is withdrawn");
        assert!(!trouble.reload);
    }

    handle.send(MatrixCmd::Shutdown);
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

/// A sync whose requests get no answer (a hung server, a black-holed network) is
/// noticed: the app is told it timed out, the sync starts again at once (each time
/// the watchdog's wait is over), and the bar says offline after the grace. Before, it said
/// "Synced" all along: for good in the browser, natively for about three minutes. Once
/// the server answers again, synced.
#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_sync_is_noticed_and_started_again() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-stall-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "stalltest".into(),
    };
    paths.create_dirs().unwrap();
    let options = WorkerOptions {
        sync_stall: Duration::from_secs(2),
        ..WorkerOptions::agent(SecretStoreMode::File)
    };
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
    .expect("timed out waiting for initial sync");
    let _ = tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            events.recv().await.expect("worker stopped");
        }
    })
    .await;

    server.stall_sync.store(true, Ordering::SeqCst);
    let trouble = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::SyncTrouble(trouble) => return trouble,
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
    })
    .await
    .expect("a sync that gets no answer is noticed");
    assert_eq!(trouble.why, "timed out");
    assert_eq!(trouble.in_a_row, 1);
    assert!(!trouble.reload, "a stall is not the app's own: {trouble:?}");
    // Started again: new requests come (and hang too).
    let asked = server.syncs.load(Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(5), async {
        while server.syncs.load(Ordering::SeqCst) <= asked {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the stalled sync is started again");
    // Still nothing: offline, said once, and more failures told.
    let mut troubles = vec![trouble];
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Sync(SyncStatus::Offline) => return,
                MatrixEvent::Sync(other) => panic!("{other:?} while it stalls"),
                MatrixEvent::SyncTrouble(trouble) => troubles.push(trouble),
                _ => {}
            }
        }
    })
    .await
    .expect("offline after the grace");

    // The server answers again: synced once the sync has held.
    server.stall_sync.store(false, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(25), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                MatrixEvent::SyncTrouble(trouble) => troubles.push(trouble),
                _ => {}
            }
        }
    })
    .await
    .expect("synced again once the server answers");
    for (n, trouble) in troubles.iter().enumerate() {
        assert_eq!(trouble.why, "timed out", "{trouble:?}");
        assert_eq!(trouble.in_a_row, u32::try_from(n + 1).unwrap());
        assert!(!trouble.reload, "{trouble:?}");
    }

    handle.send(MatrixCmd::Shutdown);
    let _ = std::fs::remove_dir_all(&root);
}

/// A big profile takes a while from the start of the sync until the worker listens to it,
/// and a server nearby answers before that: that answer counts, as the next one may be a
/// long poll away.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_comes_while_the_worker_starts_is_heard() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-early-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "earlytest".into(),
    };
    paths.create_dirs().unwrap();
    let options = WorkerOptions {
        sync_patience: Duration::from_secs(2),
        start_takes: Duration::from_secs(2),
        ..WorkerOptions::agent(SecretStoreMode::File)
    };
    let (handle, mut events) = spawn_with(paths.clone(), options);
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    let said = tokio::time::timeout(Duration::from_secs(20), async {
        // The sync has had its first answers by the fourth request; from then on there are
        // none.
        while server.syncs.load(Ordering::SeqCst) < 4 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        server.stall_sync.store(true, Ordering::SeqCst);
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Connecting) => {}
                MatrixEvent::Sync(status) => return status,
                _ => {}
            }
        }
    });
    assert_eq!(said.await.expect("no word of the sync"), SyncStatus::Synced);

    handle.send(MatrixCmd::Shutdown);
    let _ = std::fs::remove_dir_all(&root);
}

/// "Synced" stands for answers of the server, not for a sync that was started: a server
/// that takes the requests and never answers is connecting, then without an answer, and
/// synced only once it does answer. A browser that loses its network is offline at once,
/// not when a request on its way fails, and back as soon as the server answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_never_answers_the_sync_is_not_called_synced() {
    use std::sync::atomic::Ordering;

    /// The next `count` words of the bar.
    async fn says(events: &mut MatrixEventRx, count: usize) -> Vec<SyncStatus> {
        let mut said = Vec::new();
        tokio::time::timeout(Duration::from_secs(20), async {
            while said.len() < count {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(status) if said.last() != Some(&status) => {
                        said.push(status);
                    }
                    _ => {}
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the bar said {said:?}, and nothing more"));
        said
    }

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-silence-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "silencetest".into(),
    };
    paths.create_dirs().unwrap();
    let options = WorkerOptions {
        sync_patience: Duration::from_secs(2),
        sync_stall: Duration::from_secs(5),
        ..WorkerOptions::agent(SecretStoreMode::File)
    };
    let (handle, mut events) = spawn_with(paths.clone(), options);
    server.stall_sync.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    assert_eq!(
        says(&mut events, 2).await,
        [SyncStatus::Connecting, SyncStatus::NoAnswer]
    );
    // What waits hangs for good; the watchdog's start is the first that is answered (it
    // may be offline for a moment, on a machine that takes long over the start).
    server.stall_sync.store(false, Ordering::SeqCst);
    let mut said = says(&mut events, 1).await;
    if said == [SyncStatus::Offline] {
        said = says(&mut events, 1).await;
    }
    assert_eq!(said, [SyncStatus::Synced]);

    handle.send(MatrixCmd::NetworkGone);
    assert_eq!(says(&mut events, 1).await, [SyncStatus::Offline]);
    handle.send(MatrixCmd::NudgeSync);
    assert_eq!(says(&mut events, 1).await, [SyncStatus::Synced]);

    handle.send(MatrixCmd::Shutdown);
    let _ = std::fs::remove_dir_all(&root);
}

/// A server that fails on the session's position for good (its own error, 500, start
/// after start: Continuwuity did so on 2026-12-17) gets fresh sync sessions, which it
/// answers, and the sync comes back. Asked from that position again and again, as the
/// SDK does by itself, it never came back, nor did what changed meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_the_server_fails_on_for_good_starts_anew_and_comes_back() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-sync-anew-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "syncanew".into(),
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
    .expect("the first sync");
    // Both sync sessions run from a position by now (the mock answers at once).
    tokio::time::sleep(Duration::from_secs(1)).await;

    server.fail_pos.store(true, Ordering::SeqCst);
    let mut failed = 0_u32;
    tokio::time::timeout(Duration::from_secs(30), async {
        while server.fresh_syncs.load(Ordering::SeqCst) == 0 {
            tokio::select! {
                event = events.recv() => {
                    if let MatrixEvent::SyncTrouble(_) = event.expect("worker stopped") {
                        failed += 1;
                    }
                }
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("the sessions never started anew ({failed} failures told meanwhile)")
    });
    assert!(
        failed >= 2,
        "the sessions start anew only after failures: {failed}"
    );
    server.fail_pos.store(false, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let MatrixEvent::Sync(SyncStatus::Synced) =
                events.recv().await.expect("worker stopped")
            {
                return;
            }
        }
    })
    .await
    .expect("synced again");

    handle.send(MatrixCmd::Shutdown);
    let _ = tokio::time::timeout(Duration::from_secs(10), async {
        while events.recv().await.is_some() {}
    })
    .await;
    let _ = std::fs::remove_dir_all(&root);
}

/// A room's send queue that a passing failure stopped is started again by the retry
/// only while the session may write: while the tab is frozen (the sync paused) the
/// restart waits, and the message goes out once the tab is back. Started at once, it
/// sent while the page was frozen (a room's queue runs on its own flag).
#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_send_queue_is_not_started_again_while_the_sync_is_paused() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start_with_room(false).await;
    server.fail_sends.store(true, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("matrix-rat-send-paused-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "sendpaused".into(),
    };
    paths.create_dirs().unwrap();
    // Long enough that the sync is paused well before it is over.
    const PAUSES: [Duration; 1] = [Duration::from_secs(1)];
    let options = WorkerOptions {
        send_retry_pauses: &PAUSES,
        // A paused sync brings no room list: a restart would wait that long for it.
        list_patience: Duration::ZERO,
        ..WorkerOptions::agent(SecretStoreMode::File)
    };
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
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut synced = false;
        let mut saw_room = false;
        while !(synced && saw_room) {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => synced = true,
                MatrixEvent::Rooms(rooms) if rooms.iter().any(|r| r.id == "!room:localhost") => {
                    saw_room = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("initial sync with room");
    // A message is sent from an open room, as in the app.
    handle.send(MatrixCmd::OpenRoom {
        room_id: "!room:localhost".to_owned(),
        generation: 1,
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let MatrixEvent::Timeline { generation: 1, .. } =
                events.recv().await.expect("worker stopped")
            {
                return;
            }
        }
    })
    .await
    .expect("the room's timeline");
    // The worker's events are not looked at from here on; they must not fill up.
    let drain = tokio::spawn(async move { while events.recv().await.is_some() {} });

    handle.send(MatrixCmd::Send {
        room_id: "!room:localhost".to_owned(),
        message: Outgoing::Text {
            plain: "through the trouble".to_owned(),
            html: None,
            mentions: None,
        },
        reply_to: None,
        send: 1,
    });
    // The send queue's own tries fail, and it stops the room's queue; the syncs go on
    // answering, so the retry's first pause starts.
    tokio::time::timeout(Duration::from_secs(30), async {
        while server.messages.load(Ordering::SeqCst) < 3 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the send queue's own tries");
    tokio::time::sleep(Duration::from_millis(100)).await;
    handle.send(MatrixCmd::PauseSync);
    server.fail_sends.store(false, Ordering::SeqCst);
    let tried = server.messages.load(Ordering::SeqCst);
    // Past the retry's first pause (1 s), by as much again.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        server.messages.load(Ordering::SeqCst),
        tried,
        "a paused session sends nothing"
    );

    handle.send(MatrixCmd::ResumeSync);
    tokio::time::timeout(Duration::from_secs(15), async {
        while server.messages.load(Ordering::SeqCst) == tried {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the message goes out once the tab is back");

    handle.send(MatrixCmd::Shutdown);
    let _ = tokio::time::timeout(Duration::from_secs(10), drain).await;
    let _ = std::fs::remove_dir_all(&root);
}

/// The server turns the refresh token down as used before (403 `M_FORBIDDEN`, as
/// Synapse and Tuwunel say it; seen with a profile put back from an older copy,
/// GitHub issue 8): the login form comes, for this device and with its store kept,
/// and a login goes on with both. It stayed "offline" for ever.
#[tokio::test(flavor = "multi_thread")]
async fn a_refresh_token_used_before_asks_to_log_in_again_on_this_device() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    server.refuse_refresh.store(true, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("matrix-rat-used-refresh-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "usedrefresh".into(),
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
    let synced = async |events: &mut crate::matrix::MatrixEventRx| {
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
        .expect("no sync");
    };
    synced(&mut events).await;

    // The access token runs out; the refresh after it is refused.
    server.expire_soft.store(true, Ordering::SeqCst);
    let target = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::NeedReauth { target, .. } => return target,
                MatrixEvent::NeedLogin { reason } => {
                    panic!("the device must be kept: {reason:?}")
                }
                _ => {}
            }
        }
    })
    .await
    .expect("no login was asked for");
    assert_eq!(target.device_id, "SOFTDEV1");
    assert!(paths.store_dir().exists());

    handle.send(MatrixCmd::ReauthPassword {
        password: String::from("pw").into(),
    });
    synced(&mut events).await;
    assert!(!paths.data_dir.join("store.previous.1").exists());

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
}

/// The server gives new tokens and takes them back at once, while the disk is slow to
/// take them: the session's end waits for that write. It came after the mark of the
/// soft logout and wrote over it, so that the next start took the session for a
/// running one.
#[tokio::test(flavor = "multi_thread")]
async fn tokens_still_being_written_do_not_undo_the_mark_of_a_soft_logout() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    server.refuse_refresh.store(true, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("matrix-rat-late-tokens-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "latetokens".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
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
    .expect("no sync");

    let slow = session::slow_disk::hold(&paths.session_file());
    server.refresh_once.store(true, Ordering::SeqCst);
    server.expire_soft.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(15), slow.begun)
        .await
        .expect("the new tokens are saved")
        .unwrap();
    let mut asked = Box::pin(async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::NeedReauth { .. } => return,
                MatrixEvent::NeedLogin { reason } => {
                    panic!("the device must be kept: {reason:?}")
                }
                _ => {}
            }
        }
    });
    // It does not come before the write is through; if it does, that writes last.
    let early = tokio::time::timeout(Duration::from_secs(2), &mut asked).await;
    slow.release.send(()).unwrap();
    let _ = slow.done.await;
    if early.is_err() {
        tokio::time::timeout(Duration::from_secs(15), &mut asked)
            .await
            .expect("no login was asked for");
    }
    drop(asked);
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
    assert_eq!(saved["soft_logout"], true, "the mark is gone");
    assert!(!saved.to_string().contains("tok_1"), "old tokens are kept");

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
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

#[tokio::test(flavor = "multi_thread")]
async fn worker_soft_logout_keeps_device_and_hard_logout_forgets() {
    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-soft-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "softtest".into(),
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

    // Wait until first sync completes cleanly.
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
    .expect("timed out waiting for initial sync");

    let pass_before: String = {
        let v: serde_json::Value =
            serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
        v["passphrase"].as_str().unwrap().to_owned()
    };

    // Trigger soft_logout = true from the server.
    server
        .expire_soft
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let reauth_target = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::NeedReauth { target, .. } => return target,
                MatrixEvent::NeedLogin { reason } => {
                    panic!("soft logout must not drop to NeedLogin: {reason:?}");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for NeedReauth");

    assert_eq!(reauth_target.user_id, "@alice:localhost");
    assert_eq!(reauth_target.device_id, "SOFTDEV1");
    assert!(paths.store_dir().exists());
    assert!(!paths.data_dir.join("store.previous.1").exists());

    // Shutdown before inspecting the encrypted store directly so SQLite locks close,
    // then start a fresh worker to also verify soft_logout survives restart.
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}

    let key_before = store_ed25519_key(&paths, &server.base_url, &pass_before).await;
    assert!(!key_before.is_empty());

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    match tokio::time::timeout(Duration::from_secs(10), events.recv())
        .await
        .unwrap()
        .unwrap()
    {
        MatrixEvent::NeedReauth { target, .. } => {
            assert_eq!(target.device_id, "SOFTDEV1");
        }
        other => panic!("expected NeedReauth on restart, got {other:?}"),
    }

    handle.send(MatrixCmd::ReauthPassword {
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::ActionFailed(e) => panic!("unexpected ActionFailed: {e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for re-auth sync");
    assert!(!paths.data_dir.join("store.previous.1").exists());

    // Shutdown and verify the encrypted Olm identity key survived intact.
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let key_after = store_ed25519_key(&paths, &server.base_url, &pass_before).await;
    assert_eq!(key_before, key_after);

    // Hard logout (`soft_logout: false`): restore old expired tok_1 behavior? Simply run a new
    // worker with expire_hard on tok_1 -> verify NeedLogin & deleted session.json.
    let _ = std::fs::remove_dir_all(&root);
}

/// A logout closes the session's stores before it deletes them (`end_session`):
/// once it is done no file of the store is open here, not even a deleted one that
/// could still be written to or made again by its name, and the store is gone.
#[tokio::test(flavor = "multi_thread")]
async fn worker_logout_closes_the_stores_before_it_deletes_them() {
    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-logout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "logouttest".into(),
    };
    paths.create_dirs().unwrap();
    // As the system names it, also once it is deleted.
    let store = std::fs::canonicalize(&paths.data_dir)
        .unwrap()
        .join("store");
    if session::store_open_below(store.clone()).await.is_none() {
        eprintln!("skipped: without /proc what is open cannot be told");
        return;
    }

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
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
    assert_eq!(session::store_open_below(store.clone()).await, Some(true));

    handle.send(MatrixCmd::Logout);
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoggedOut => return,
                MatrixEvent::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for the logout");
    assert_eq!(session::store_open_below(store.clone()).await, Some(false));
    assert!(!paths.store_dir().exists());

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread")]
async fn worker_hard_logout_ends_the_session_and_device_mismatch_sets_the_store_aside() {
    // Part 1: hard logout (soft_logout = false) marks session.json ended and emits NeedLogin.
    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-hard-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "hardtest".into(),
    };
    paths.create_dirs().unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if matches!(
                events.recv().await,
                Some(MatrixEvent::Sync(SyncStatus::Synced))
            ) {
                return;
            }
        }
    })
    .await
    .unwrap();
    assert!(paths.session_file().exists());

    server
        .expire_hard
        .store(true, std::sync::atomic::Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::NeedLogin { reason } => {
                    assert!(reason.unwrap_or_default().contains("expired"));
                    return;
                }
                MatrixEvent::NeedReauth { .. } => {
                    panic!("hard logout must not emit NeedReauth");
                }
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    // The session file stays, marked ended, with the passphrase of the store it
    // opens: the next login sets both aside together.
    let ended: serde_json::Value =
        serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
    assert_eq!(ended["auth"]["kind"], "ended");
    assert!(ended["passphrase"].as_str().is_some_and(|p| !p.is_empty()));
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);

    // Part 2: soft logout where server returns a DIFFERENT device_id on re-auth sets old store aside.
    let server2 = MockMatrixServer::start(true).await;
    let root2 = std::env::temp_dir().join(format!("matrix-rat-mismatch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root2);
    let paths2 = Paths {
        config_dir: root2.join("config"),
        data_dir: root2.join("data"),
        log_dir: root2.join("log"),
        runtime_dir: root2.join("run"),
        profile: "mismatchtest".into(),
    };
    paths2.create_dirs().unwrap();

    let (handle2, mut events2) =
        spawn_with(paths2.clone(), WorkerOptions::agent(SecretStoreMode::File));
    handle2.send(MatrixCmd::LoginPassword {
        homeserver: server2.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if matches!(
                events2.recv().await,
                Some(MatrixEvent::Sync(SyncStatus::Synced))
            ) {
                return;
            }
        }
    })
    .await
    .unwrap();

    server2
        .expire_soft
        .store(true, std::sync::atomic::Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if matches!(events2.recv().await, Some(MatrixEvent::NeedReauth { .. })) {
                return;
            }
        }
    })
    .await
    .unwrap();

    handle2.send(MatrixCmd::ReauthPassword {
        password: String::from("pw").into(),
    });
    let mut saw_notice = false;
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events2.recv().await.expect("worker stopped") {
                MatrixEvent::ActionFailed(msg) if msg.contains("new device ID") => {
                    saw_notice = true;
                }
                MatrixEvent::Sync(SyncStatus::Synced) if saw_notice => return,
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert!(paths2.data_dir.join("store.previous.1/store").exists());
    assert!(
        paths2
            .data_dir
            .join("store.previous.1/session.json")
            .exists()
    );
    handle2.send(MatrixCmd::Shutdown);
    while events2.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root2);
}

/// Verifies against a real local homeserver (`scripts/dev-homeserver.sh` / continuwuity)
/// that re-authenticating with the saved `device_id` keeps both the device ID and the
/// encrypted SQLite Olm store's identity key intact. (Note: continuwuity itself does not emit
/// `soft_logout: true` on `/logout`, so soft logout detection is covered by `worker_soft_logout_*`).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn soft_logout_reauth_preserves_device_id_and_crypto_keys() {
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let reg_token = std::env::var("MATRIX_RAT_REG_TOKEN").unwrap_or_else(|_| "devtoken".to_owned());
    let root = std::env::temp_dir().join(format!("matrix-rat-e2e-soft-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "e2e-soft".into(),
    };
    paths.create_dirs().unwrap();

    // Register a disposable user for this test.
    let username = format!("sess_{}", std::process::id());
    let password = "e2e_session_pass".to_owned();
    {
        use matrix_sdk::ruma::api::client::account::register::v3::Request as RegisterRequest;
        use matrix_sdk::ruma::api::client::uiaa::{AuthData, RegistrationToken};

        let reg_client = matrix_sdk::Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        let mut request = RegisterRequest::new();
        request.username = Some(username.clone());
        request.password = Some(password.clone());
        request.inhibit_login = true;
        match reg_client.matrix_auth().register(request.clone()).await {
            Ok(_) => {}
            Err(err) => {
                let session = err
                    .as_uiaa_response()
                    .expect("registration UIAA response")
                    .session
                    .clone();
                let mut auth = RegistrationToken::new(reg_token);
                auth.session = session;
                request.auth = Some(AuthData::RegistrationToken(auth));
                reg_client.matrix_auth().register(request).await.unwrap();
            }
        }
    }

    let active = session::login_password(
        &paths,
        &homeserver,
        &username,
        &password,
        &WorkerOptions::agent(SecretStoreMode::File),
    )
    .await
    .unwrap();
    let orig_device = active.target.device_id.clone();
    let orig_key = active.client.encryption().ed25519_key().await.unwrap();
    assert!(active.target.user_id.starts_with(&format!("@{username}:")));

    // Server invalidates the old access token via /logout and we record soft-logout state.
    active.client.logout().await.unwrap();
    session::mark_soft_logout(&paths, &active).await.unwrap();
    session::close(&paths, active).await;

    let session::RestoreOutcome::NeedReauth {
        target,
        passphrase,
        in_keyring,
        keyring_profile,
        ..
    } = session::restore(&paths, &WorkerOptions::agent(SecretStoreMode::File)).await
    else {
        panic!("expected NeedReauth");
    };
    assert_eq!(target.device_id, orig_device);

    let reauth = session::reauth_password(
        &paths,
        &target,
        &password,
        &passphrase,
        in_keyring,
        keyring_profile.as_deref(),
        &WorkerOptions::agent(SecretStoreMode::File),
    )
    .await
    .unwrap();
    assert!(reauth.kept_device);
    assert_eq!(reauth.session.target.device_id, orig_device);
    assert!(!paths.data_dir.join("store.previous.1").exists());
    let reauth_key = reauth
        .session
        .client
        .encryption()
        .ed25519_key()
        .await
        .unwrap();
    assert_eq!(orig_key, reauth_key);

    // As the worker logs out: the stores are closed before they are deleted, and
    // nothing is made again in their place.
    reauth.session.client.logout().await.unwrap();
    session::close(&paths, reauth.session).await;
    session::clear(&paths, Some(&target)).await;
    assert!(!paths.store_dir().exists());
    let _ = std::fs::remove_dir_all(&root);
}

/// What this crate logs on this thread while it lives.
fn thread_log() -> crate::logging::ThreadLog {
    crate::logging::ThreadLog::start("off,matrix_rat_engine=info")
}

/// The line `stop_sync` logs when it told the room list's loop again.
const TOLD_AGAIN: &str = "the sync's stop had not ended the room list's loop; told it again";

/// A sync service, logged in at the mock server, which holds its sync requests: a
/// request stays open until its loop ends, and a loop that runs on waits there (it
/// neither fails nor spins).
async fn held_sync_service() -> (MockMatrixServer, SyncService) {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let client = matrix_sdk::Client::builder()
        .homeserver_url(&server.base_url)
        .build()
        .await
        .unwrap();
    client
        .matrix_auth()
        .login_username("alice", "pw")
        .send()
        .await
        .unwrap();
    let sync = SyncService::builder(client).build().await.unwrap();
    server.hold_sync.store(true, Ordering::SeqCst);
    (server, sync)
}

/// Starts the sync and has `stop_sync` stop it at once, `rounds` times: each stop ends
/// both loops, and the server sees their requests closed. `as_if_long_started` tells
/// `stop_sync` the start was a while ago, so that it does not wait.
async fn stop_right_after_start(
    server: &MockMatrixServer,
    sync: &SyncService,
    rounds: usize,
    as_if_long_started: bool,
) {
    use std::sync::atomic::Ordering;

    let started = SyncStarted::now();
    for round in 0..rounds {
        start_sync(sync, &started).await;
        if as_if_long_started {
            let now = crate::time::Instant::now();
            started.set(now.checked_sub(SYNC_STOP_AGAIN).unwrap());
        }
        tokio::time::timeout(Duration::from_secs(10), stop_sync(sync, &started))
            .await
            .unwrap_or_else(|_| panic!("round {round}: the sync must stop"));
        assert!(matches!(sync.state().get(), State::Idle), "round {round}");
        tokio::time::timeout(Duration::from_secs(10), async {
            while server.held_syncs.load(Ordering::SeqCst) > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: its sync requests must be closed"));
    }
}

/// A stop right after a start waits a moment (see `stop_sync`), in which both loops have
/// their first turn, and ends both.
#[tokio::test]
async fn a_sync_stopped_right_after_its_start_stops_on_one_thread() {
    let (server, sync) = held_sync_service().await;
    stop_right_after_start(&server, &sync, 3, false).await;
}

/// The same on many threads, where a task can wait for its first turn in a slot that
/// only its own thread takes from: the moment's wait gives the encryption loop its turn
/// before the SDK stops it (no one can tell it again).
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_stopped_right_after_its_start_stops_on_many_threads() {
    let (server, sync) = held_sync_service().await;
    stop_right_after_start(&server, &sync, 3, false).await;
}

/// Stopped at once after a start, the SDK's own stop is lost on the room list's loop,
/// which syncs on while the stop waits for it: told again, it ends, and the log says so
/// once per stop. One thread runs the SDK's tasks in turn, so the stop is lost each time.
#[tokio::test]
async fn a_stop_lost_on_the_room_lists_loop_is_told_again() {
    let log = thread_log();
    let (server, sync) = held_sync_service().await;
    stop_right_after_start(&server, &sync, 3, true).await;
    assert_eq!(log.text().matches(TOLD_AGAIN).count(), 3, "{}", log.text());
}

/// The watchdog's restart of a stalled sync stops it as every stop of the sync does
/// (`stop_sync`), and notes its start where the next stop reads it (`start_sync`). With
/// the SDK's plain stop, a restart right after a start lost the word on the room list's
/// loop and waited out its bound while that loop synced on; and a pause right after
/// the restart's start took that start for long ago and did not wait for its loops.
#[tokio::test]
async fn the_watchdog_s_restart_stops_the_sync_as_every_stop_does_and_notes_its_start() {
    use std::sync::atomic::Ordering;

    let log = thread_log();
    let (server, sync) = held_sync_service().await;
    let sync = std::sync::Arc::new(sync);
    let started = SyncStarted::now();
    // Right after a start: the room list's loop has had no turn yet.
    start_sync(&sync, &started).await;
    tokio::time::timeout(
        Duration::from_secs(10),
        restart_stalled(sync.clone(), started.clone()),
    )
    .await
    .expect("the restart ends");
    assert!(
        !log.text().contains("timed out after a stall"),
        "{}",
        log.text()
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        while server.held_syncs.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the restarted sync syncs");

    // As if the last start were a while ago: the restart's own start is noted.
    let a_while_ago = crate::time::Instant::now()
        .checked_sub(Duration::from_secs(10))
        .unwrap();
    started.set(a_while_ago);
    tokio::time::timeout(
        Duration::from_secs(10),
        restart_stalled(sync.clone(), started.clone()),
    )
    .await
    .expect("the second restart ends");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the restart's start was not noted"
    );
    tokio::time::timeout(Duration::from_secs(10), stop_sync(&sync, &started))
        .await
        .expect("the sync stops");
}

/// A start made by a task of `SyncOpRunner` (a retry's, a resume's, a nudge's) is noted
/// where the stop reads it, once the runner has ended: the stop right after it waits its
/// moment and ends both loops.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_off_the_loop_is_noted_for_the_stop_right_after_it() {
    use std::sync::atomic::Ordering;

    let (server, sync) = held_sync_service().await;
    let sync = std::sync::Arc::new(sync);
    let started = SyncStarted::now();
    let long_ago = Duration::from_secs(60);
    for round in 0..3 {
        started.set(crate::time::Instant::now().checked_sub(long_ago).unwrap());
        let mut ops = SyncOpRunner::default();
        let (task_sync, task_started) = (sync.clone(), started.clone());
        ops.enqueue(async move { start_sync(&task_sync, &task_started).await });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !matches!(sync.state().get(), State::Running) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: the sync must start"));
        ops.end().await;
        assert!(
            started.elapsed() < long_ago / 2,
            "round {round}: the start must be noted"
        );
        tokio::time::timeout(Duration::from_secs(10), stop_sync(&sync, &started))
            .await
            .unwrap_or_else(|_| panic!("round {round}: the sync must stop"));
        assert!(matches!(sync.state().get(), State::Idle), "round {round}");
        tokio::time::timeout(Duration::from_secs(10), async {
            while server.held_syncs.load(Ordering::SeqCst) > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: its sync requests must be closed"));
    }
}

/// S1: a pause's or a fence's stop that never ends (a loop that missed its word) is
/// waited for `SYNC_PAUSE_STOP_TIMEOUT` at most, with one warning that names only its
/// kind; then the worker handles the next command, `Shutdown` too. The loop below is the
/// worker's, cut down to the two commands; on paused time, so the bound passes at once.
#[tokio::test(start_paused = true)]
async fn a_pause_whose_stop_never_ends_still_lets_the_worker_shut_down() {
    let log = thread_log();
    let (cmd_tx, mut cmd_rx) = unbounded_channel::<MatrixCmd>();
    let begun = tokio::time::Instant::now();
    let worker_loop = tokio::spawn(async move {
        let mut handled = Vec::new();
        while let Some(cmd) = cmd_rx.recv().await {
            match cmd {
                MatrixCmd::PauseSync => {
                    stop_for_pause(std::future::pending(), "pause").await;
                    handled.push("pause");
                }
                MatrixCmd::Shutdown => {
                    handled.push("shutdown");
                    break;
                }
                _ => {}
            }
        }
        handled
    });
    cmd_tx.send(MatrixCmd::PauseSync).unwrap();
    cmd_tx.send(MatrixCmd::Shutdown).unwrap();
    let handled = tokio::time::timeout(SYNC_PAUSE_STOP_TIMEOUT * 4, worker_loop)
        .await
        .expect("the worker must handle Shutdown after a stop that never ends")
        .unwrap();
    assert_eq!(handled, ["pause", "shutdown"]);
    let waited = begun.elapsed();
    assert!(
        waited >= SYNC_PAUSE_STOP_TIMEOUT && waited < SYNC_PAUSE_STOP_TIMEOUT * 2,
        "{waited:?}"
    );
    let text = log.text();
    let warned: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("the sync did not stop in time"))
        .collect();
    assert_eq!(warned.len(), 1, "{text}");
    assert!(
        warned[0].contains("WARN") && warned[0].contains("kind=\"pause\""),
        "{text}"
    );
}

/// A stop cut short (by a timeout, or with the task it ran in) leaves the SDK's
/// supervisor ending the loops on its own, while the state still says running; the
/// next stop finds nothing to stop in the SDK and returns at once. `stop_sync` waits
/// for the state, and tells the room list's loop again meanwhile: here that loop missed
/// the first word, stopped at once after the start, and syncs on until told again.
#[tokio::test]
async fn a_stop_cut_short_is_finished_by_the_next_one() {
    use std::sync::atomic::Ordering;

    let (server, sync) = held_sync_service().await;
    let started = SyncStarted::now();
    for round in 0..3 {
        start_sync(&sync, &started).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(200), sync.stop())
                .await
                .is_err(),
            "round {round}: the SDK's stop at once after the start must hang"
        );
        assert!(
            matches!(sync.state().get(), State::Running),
            "round {round}"
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            while server.held_syncs.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: its loops must sync on"));
        tokio::time::timeout(Duration::from_secs(10), stop_sync(&sync, &started))
            .await
            .unwrap_or_else(|_| panic!("round {round}: the sync must stop"));
        assert!(matches!(sync.state().get(), State::Idle), "round {round}");
        tokio::time::timeout(Duration::from_secs(10), async {
            while server.held_syncs.load(Ordering::SeqCst) > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: its sync requests must be closed"));
    }
}

/// L3: `PauseSync` stops sync requests (the server sees the ones waiting there
/// closed, and no new one), gates retry timers, and suppresses sync errors until
/// `ResumeSync` restarts sync cleanly.
#[tokio::test(flavor = "multi_thread")]
async fn worker_pause_sync_stops_sync_and_suppresses_errors_until_resume() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-pause-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "pausetest".into(),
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
    .expect("initial sync");

    // The worker says nothing once it has paused, and a fixed wait cannot tell a pause
    // still to come from one that did not stop the sync (as when it came right after
    // the start, see `stop_sync`). So the server tells: its sync requests are held
    // open until both of the client's (the room list's and the encryption's) wait
    // there, and only a sync that has stopped closes them.
    let held = || server.held_syncs.load(Ordering::SeqCst);
    server.hold_sync.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(15), async {
        while held() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both syncs wait at the server");
    handle.send(MatrixCmd::PauseSync);
    tokio::time::timeout(Duration::from_secs(15), async {
        while held() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("PauseSync must end both sync requests");

    // Paused: from here every sync request is answered at once, with what the client
    // cannot read. None may come, nor any error or offline churn.
    while events.try_recv().is_ok() {}
    server.bad_sync.store(true, Ordering::SeqCst);
    server.hold_sync.store(false, Ordering::SeqCst);
    let syncs_while_paused_start = server.syncs.load(Ordering::SeqCst);
    let mut paused_events = Vec::new();
    let _ = tokio::time::timeout(Duration::from_millis(1200), async {
        loop {
            let ev = events.recv().await.expect("worker stopped");
            if matches!(
                ev,
                MatrixEvent::Sync(SyncStatus::Offline) | MatrixEvent::SyncTrouble(_)
            ) {
                paused_events.push(ev);
            }
        }
    })
    .await;
    let syncs_during_pause = server.syncs.load(Ordering::SeqCst) - syncs_while_paused_start;
    assert_eq!(syncs_during_pause, 0, "no /sync may run while paused");
    assert!(
        paused_events.is_empty(),
        "no error or offline churn while paused: {paused_events:?}"
    );

    // Server recovers; ResumeSync restarts sync and receives new /sync responses.
    server.bad_sync.store(false, Ordering::SeqCst);
    let syncs_before_resume = server.syncs.load(Ordering::SeqCst);
    handle.send(MatrixCmd::ResumeSync);
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if server.syncs.load(Ordering::SeqCst) > syncs_before_resume {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("ResumeSync must restart /sync");

    handle.send(MatrixCmd::Shutdown);
    handle.stopped().await;
    let _ = std::fs::remove_dir_all(&root);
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

/// H1: once write-fenced and paused, neither `expire_hard`, `expire_soft`, queued
/// `SaveDraft`, nor `Abandon` may overwrite or delete the shared session file.
#[tokio::test(flavor = "multi_thread")]
async fn worker_pause_and_abandon_never_writes_session_or_marks_logout() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start_with_room(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-abandon-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "abandontest".into(),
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
        let mut synced = false;
        let mut saw_room = false;
        while !(synced && saw_room) {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => synced = true,
                MatrixEvent::Rooms(rooms) if rooms.iter().any(|r| r.id == "!room:localhost") => {
                    saw_room = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("initial sync with room");

    // Save a baseline draft before freezing and fence behind a synchronous command reply
    // so we know the baseline draft is persisted in the encrypted state store.
    handle.send(MatrixCmd::SaveDraft {
        room_id: "!room:localhost".to_owned(),
        text: "kept before freeze".to_owned(),
        below_stored: false,
        tell: false,
    });
    handle.send(MatrixCmd::Paginate {
        room_id: "!none:localhost".to_owned(),
        generation: 1,
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if matches!(
                events.recv().await.expect("worker stopped"),
                MatrixEvent::Paginated { generation: 1, .. }
            ) {
                return;
            }
        }
    })
    .await
    .expect("baseline SaveDraft flushed");

    // Arm write fence synchronously and pause sync (simulating `freeze`).
    handle.arm_write_fence();
    handle.send(MatrixCmd::PauseSync);
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Simulate Tab B taking over and writing fresh rotated tokens to the session file.
    let mut tab_b_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
    tab_b_json["access_token"] = serde_json::Value::String("tok_tab_b_fresh".to_owned());
    tab_b_json["refresh_token"] = serde_json::Value::String("ref_tab_b_fresh".to_owned());
    let expected_bytes = serde_json::to_vec_pretty(&tab_b_json).unwrap();
    std::fs::write(paths.session_file(), &expected_bytes).unwrap();

    // Simulate Tab A's old token expiring + a late SaveDraft + ResumeSync while still
    // fenced, then Abandon (taken over while frozen).
    server.expire_hard.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::SaveDraft {
        room_id: "!room:localhost".to_owned(),
        text: "late fenced draft".to_owned(),
        below_stored: false,
        tell: false,
    });
    handle.send(MatrixCmd::ResumeSync);
    tokio::time::sleep(Duration::from_millis(200)).await;
    handle.abandon();
    tokio::time::timeout(Duration::from_secs(10), handle.stopped())
        .await
        .expect("worker stops promptly on Abandon");

    // The session file written by Tab B must remain byte-identical (neither overwritten
    // by Tab A's old tokens nor deleted by expire_hard).
    let actual_bytes = std::fs::read(paths.session_file()).expect("session file must stay");
    assert_eq!(
        actual_bytes, expected_bytes,
        "fenced + abandoned worker must never touch session file"
    );

    // Reopen the store locally and verify the buffered SaveDraft never ran after Abandon
    // (the pre-freeze baseline draft is still intact).
    let restored = session::restore(&paths, &WorkerOptions::agent(SecretStoreMode::File)).await;
    let client = match restored {
        session::RestoreOutcome::Restored(active)
        | session::RestoreOutcome::Running {
            session: active, ..
        } => active.client,
        _ => panic!("expected restored session to inspect draft store"),
    };
    let room = client
        .get_room(matrix_sdk::ruma::room_id!("!room:localhost"))
        .expect("room present in state store");
    let stored_draft = drafts::load(&room, None).await.expect("load stored draft");
    assert_eq!(
        stored_draft, "kept before freeze",
        "buffered SaveDraft must never execute after Abandon"
    );
    drop(client);
    let _ = std::fs::remove_dir_all(&root);
}

/// A session of the real worker with a pusher on its server, which a logout has removed
/// first. The server keeps back its answer to that until [`Self::answer_the_removal`].
struct WithPusher {
    server: super::spaces::fake::Server,
    removal: std::sync::Arc<tokio::sync::Semaphore>,
    root: std::path::PathBuf,
    paths: Paths,
    /// The session file as the login left it.
    saved: Vec<u8>,
    handle: MatrixHandle,
    events: MatrixEventRx,
}

impl WithPusher {
    async fn start(name: &str) -> Self {
        use super::spaces::fake;
        use crate::push::{Gateway, Subscription};
        use base64::Engine as _;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use serde_json::json;

        let removal = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
        let sync = fake::syncing(|answer| (answer == 0).then(|| json!({})));
        let server = fake::Server::answering(
            json!({}),
            Box::new({
                let removal = removal.clone();
                move |request| {
                    if removes_a_pusher(request) {
                        return Some(fake::Reply::Held(removal.clone(), "{}".to_owned()));
                    }
                    sync(request)
                }
            }),
        )
        .await;
        let root =
            std::env::temp_dir().join(format!("matrix-rat-logout-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "logoutpusher".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        let mut session = Self {
            server,
            removal,
            root,
            paths,
            saved: Vec::new(),
            handle,
            events,
        };
        session
            .until("the first sync", |event| {
                matches!(event, MatrixEvent::Sync(SyncStatus::Synced))
            })
            .await;
        let mut key = [5u8; crate::push::KEY_LEN];
        key[0] = 4;
        let key = URL_SAFE_NO_PAD.encode(key);
        let gateway = "https://gateway.example.org/_matrix/push/v1/notify";
        let endpoint = "https://push.example.org/send/1";
        session.handle.send(MatrixCmd::Push(PushCmd::Register {
            request: 1,
            gateway: Gateway::for_test(gateway, &key),
            subscription: Subscription::for_test(
                endpoint,
                &key,
                &URL_SAFE_NO_PAD.encode([6u8; 16]),
            ),
            lang: "en".into(),
        }));
        session
            .until("the pusher", |event| {
                matches!(
                    event,
                    MatrixEvent::Push(PushEvent::Registered { result: Ok(()), .. })
                )
            })
            .await;
        session.saved = std::fs::read(session.paths.session_file()).unwrap();
        session
    }

    async fn until(&mut self, what: &str, wanted: impl Fn(&MatrixEvent) -> bool) {
        let seen = async {
            loop {
                let event = self.events.recv().await.expect("worker stopped");
                if let MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) = &event {
                    panic!("{e}");
                }
                if wanted(&event) {
                    return;
                }
            }
        };
        let seen = tokio::time::timeout(Duration::from_secs(15), seen).await;
        seen.unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    /// The user logs out: until the server is asked to remove the pusher.
    async fn log_out(&self) {
        self.handle.send(MatrixCmd::Logout);
        let asked = async {
            while !self.server.requests().iter().any(removes_a_pusher) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let asked = tokio::time::timeout(Duration::from_secs(5), asked).await;
        asked.expect("the pusher is removed first");
    }

    fn answer_the_removal(&self) {
        self.removal.add_permits(1);
    }

    /// How often the server was asked for something at an address that ends with `end`.
    fn asked(&self, end: &str) -> usize {
        let requests = self.server.requests();
        requests.iter().filter(|r| r.path.ends_with(end)).count()
    }

    /// Another tab has the session: this one's worker ends, and has neither logged the
    /// device out nor touched what is saved.
    async fn assert_left_alone(mut self) {
        let stopped = tokio::time::timeout(Duration::from_secs(10), self.handle.stopped()).await;
        assert_eq!(self.asked("/logout"), 0, "the device of the other tab");
        stopped.expect("the worker ends");
        let mut told = Vec::new();
        while let Some(event) = self.events.recv().await {
            told.push(event);
        }
        let logged_out = |event: &MatrixEvent| matches!(event, MatrixEvent::LoggedOut);
        assert!(!told.iter().any(logged_out), "{told:?}");
        let saved = std::fs::read(self.paths.session_file()).expect("the session file");
        assert!(saved == self.saved, "the session file is as it was");
        assert!(self.paths.store_dir().exists());
        let _ = std::fs::remove_dir_all(&self.root);
    }

    /// The logout goes through: at the server, and then here.
    async fn assert_logged_out(mut self) {
        self.until("the logout", |event| {
            matches!(event, MatrixEvent::LoggedOut)
        })
        .await;
        assert_eq!(self.asked("/logout"), 1);
        assert!(!self.paths.session_file().exists());
        assert!(!self.paths.store_dir().exists());
        self.handle.send(MatrixCmd::Shutdown);
        while self.events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn removes_a_pusher(request: &super::spaces::fake::Request) -> bool {
    let body: serde_json::Value = serde_json::from_str(&request.body).unwrap_or_default();
    request.path.ends_with("/pushers/set") && body["kind"].is_null()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_logout_removes_the_pusher_and_then_the_device() {
    let session = WithPusher::start("plain").await;
    session.log_out().await;
    assert_eq!(session.asked("/logout"), 0, "the pusher first");
    session.answer_the_removal();
    session.assert_logged_out().await;
}

/// Another tab took the session over while the logout waited for the pusher to go.
#[tokio::test(flavor = "multi_thread")]
async fn a_logout_ends_when_another_tab_takes_the_session_over() {
    let session = WithPusher::start("abandoned").await;
    session.log_out().await;
    session.handle.abandon();
    session.answer_the_removal();
    session.assert_left_alone().await;
}

/// The page is frozen while the logout waits for the pusher to go. Only when it runs again
/// is it known whether another tab took the session over meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_logout_of_a_frozen_page_waits_until_the_session_is_known_to_be_its_own() {
    for taken in [true, false] {
        let session = WithPusher::start(if taken { "taken" } else { "kept" }).await;
        session.log_out().await;
        session.handle.arm_write_fence();
        session.handle.send(MatrixCmd::PauseSync);
        session.answer_the_removal();
        tokio::time::sleep(Duration::from_millis(500)).await;
        let syncs = session.asked("/sync");
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(session.asked("/logout"), 0, "nobody knows yet");
        assert_eq!(session.asked("/sync"), syncs, "a frozen page does not sync");
        if taken {
            session.handle.abandon();
            session.assert_left_alone().await;
        } else {
            session.handle.disarm_write_fence();
            session.handle.send(MatrixCmd::ResumeSync);
            session.assert_logged_out().await;
        }
    }
}

/// The page is frozen while the session's work ends, after the wait for the pusher: the
/// server is asked for the logout only once the session is known to be this page's.
#[tokio::test]
async fn the_server_is_asked_for_a_logout_only_while_the_session_is_this_pages() {
    for taken in [true, false] {
        let root = std::env::temp_dir().join(format!(
            "matrix-rat-logout-fenced-{taken}-{}",
            std::process::id()
        ));
        let (server, paths, active) = an_indexed_session(&root).await;
        let (commands, received) = unbounded_channel();
        let (events, _heard) = crate::matrix::matrix_event_channel();
        let fenced = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let mut worker = Worker {
            paths: paths.clone(),
            options: WorkerOptions::app(SecretStoreMode::File, false),
            commands: received,
            events,
            fenced: fenced.clone(),
            fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            fence_is_up: tokio::sync::watch::Sender::new(false),
            ended: Ended::default(),
            client_slot: ActiveClientSlot::default(),
        };
        let asked = || {
            let requests = server.requests();
            requests.iter().any(|r| r.path.ends_with("/logout"))
        };
        let mut pending = None;
        let on = {
            let logout = worker.log_out(active, &mut pending);
            tokio::pin!(logout);
            let early = tokio::time::timeout(Duration::from_millis(500), &mut logout).await;
            assert!(!asked(), "nobody knows yet");
            assert!(early.is_err(), "it waits");
            if taken {
                commands.send(MatrixCmd::Abandon).unwrap();
            } else {
                fenced.store(false, std::sync::atomic::Ordering::SeqCst);
                commands.send(MatrixCmd::ResumeSync).unwrap();
            }
            logout.await
        };
        assert_eq!(
            on, !taken,
            "the worker goes on to the login screen, or ends"
        );
        assert_eq!(asked(), !taken);
        assert_eq!(pending.is_some(), !taken);
        assert_eq!(paths.store_dir().exists(), taken);
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// Commands arriving while fenced/paused for a plain freeze without takeover are
/// deferred until `ResumeSync` instead of being silently dropped.
#[tokio::test(flavor = "multi_thread")]
async fn worker_buffers_commands_during_plain_freeze_and_delivers_on_resume() {
    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-bufcmd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "bufcmdtest".into(),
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
    .expect("initial sync");

    // Drain any queued startup events.
    while events.try_recv().is_ok() {}

    // Freeze: arm write fence and pause sync.
    handle.arm_write_fence();
    handle.send(MatrixCmd::PauseSync);
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Send a command with an observable worker reply (`MeasureStores`) while frozen:
    // it must stay buffered (not run while fenced) and execute once resumed.
    handle.send(MatrixCmd::MeasureStores { generation: 42 });
    let ran_while_frozen = tokio::time::timeout(Duration::from_millis(300), async {
        loop {
            match events.recv().await {
                Some(MatrixEvent::DoctorStoreSizes { generation: 42, .. }) => return true,
                Some(_) => {}
                None => return false,
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        !ran_while_frozen,
        "command must not run while worker is fenced/paused"
    );

    // Plain resume without takeover: disarm fence and resume sync -> buffered command runs.
    handle.disarm_write_fence();
    handle.send(MatrixCmd::ResumeSync);
    let delivered = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if matches!(
                events.recv().await.expect("worker stopped"),
                MatrixEvent::DoctorStoreSizes { generation: 42, .. }
            ) {
                return true;
            }
        }
    })
    .await
    .expect("buffered command must be delivered after ResumeSync");
    assert!(delivered);

    handle.send(MatrixCmd::Shutdown);
    handle.stopped().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// A page is frozen while a message is on its way, whose answer says that the access
/// token ran out: the new tokens come while the fence is up, and nothing of them is
/// written. They are written as soon as the fence is down, not at a later try, and also
/// where the worker does not come to its next command (its stop of the sync hangs): the
/// page may load again before it does.
#[tokio::test(flavor = "multi_thread")]
async fn tokens_refreshed_while_the_page_is_frozen_are_saved_once_the_fence_is_down() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start_with_room(false).await;
    // Logins get a refresh token, and one refresh is answered with new tokens.
    server.refuse_refresh.store(true, Ordering::SeqCst);
    server.refresh_once.store(true, Ordering::SeqCst);
    let root =
        std::env::temp_dir().join(format!("matrix-rat-frozen-refresh-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "frozenrefresh".into(),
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
        let (mut synced, mut saw_room) = (false, false);
        while !(synced && saw_room) {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => synced = true,
                MatrixEvent::Rooms(rooms) => {
                    saw_room |= rooms.iter().any(|room| room.id == "!room:localhost");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("initial sync with room");
    let saved = || std::fs::read_to_string(paths.session_file()).unwrap();
    assert!(saved().contains("\"ref_1\""), "the login's refresh token");

    // A message is on its way when the page is frozen.
    server.expire_send.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::Send {
        send: 1,
        room_id: "!room:localhost".to_owned(),
        message: crate::format::parse("hello"),
        reply_to: None,
    });
    let until = async |what: &str, most: Duration, done: &dyn Fn() -> bool| {
        tokio::time::timeout(most, async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{what}"));
    };
    let sent = || server.messages.load(Ordering::SeqCst);
    let while_waiting = Duration::from_secs(15);
    until("the message is on its way", while_waiting, &|| sent() == 1).await;
    handle.arm_write_fence();
    handle.send(MatrixCmd::PauseSync);
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Its answer brings new tokens, with which it goes again.
    server.let_send_go.notify_one();
    until("sent again, with new tokens", while_waiting, &|| {
        sent() == 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        saved().contains("\"ref_1\""),
        "nothing is written while the fence is up"
    );

    // Well before a failed save would be tried again (`TOKENS_RETRY`), and with no
    // command for the worker, which is how it looks to one that is held up.
    handle.disarm_write_fence();
    until("the new tokens are saved", TOKENS_RETRY / 3, &|| {
        saved().contains("\"ref_1_again\"")
    })
    .await;

    handle.send(MatrixCmd::ResumeSync);
    handle.send(MatrixCmd::Shutdown);
    while let Some(event) = events.recv().await {
        assert!(
            !matches!(event, MatrixEvent::SessionSaved(false)),
            "a save put off by the fence is no failed one"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A burst past the 32-command freeze buffer refuses the 33rd command with an explicit
/// failure notice instead of silently dropping the oldest buffered command, and delivers
/// the first 32 commands in FIFO order once resumed.
#[tokio::test(flavor = "multi_thread")]
async fn worker_refuses_overflow_command_while_frozen_and_preserves_first_32_in_order() {
    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-bufcap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "bufcaptest".into(),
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
    .expect("initial sync");

    while events.try_recv().is_ok() {}

    handle.arm_write_fence();
    handle.send(MatrixCmd::PauseSync);
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Send 33 commands while frozen: first 32 buffer; 33rd must be refused immediately.
    for generation in 1..=33u64 {
        handle.send(MatrixCmd::Paginate {
            room_id: "!none:localhost".to_owned(),
            generation,
        });
    }
    let refusal = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::ActionFailed(msg) => return msg,
                MatrixEvent::Paginated { generation, .. } => {
                    panic!("command {generation} ran while worker was paused");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("33rd command must receive a refusal event while paused");
    assert!(
        refusal.contains("paused"),
        "unexpected refusal wording: {refusal}"
    );
    // What the app says of big uploads past the cap is dropped without a word: it
    // says it again on resume. Before, each was refused with "The Matrix side is
    // paused", for nothing the user did (the next loop panics on that).
    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Waiting {
        room_id: "!none:localhost".to_owned(),
        files: Vec::new(),
    }));
    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Forget {
        uploads: vec![1],
    }));
    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: 1 }));
    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Told));
    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Keep {
        uploads: Vec::new(),
    }));
    // A message and files past the cap go back to their conversation, as not sent.
    // Before, they were refused like any command, and never answered: their text
    // and files were neither sent nor given back.
    handle.send(MatrixCmd::Send {
        send: 7,
        room_id: "!none:localhost".to_owned(),
        message: crate::format::parse("hello"),
        reply_to: None,
    });
    handle.send(MatrixCmd::SendFiles {
        metadata: Metadata::Keep,
        send: 8,
        room_id: "!none:localhost".to_owned(),
        files: vec![std::path::PathBuf::from("/nowhere/notes.txt").into()],
        caption: None,
        reply_to: None,
        noted: Vec::new(),
    });
    let not_sent = tokio::time::timeout(Duration::from_secs(5), async {
        let mut answered = Vec::new();
        while answered.len() < 2 {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::TextNotSent { send, reason }
                | MatrixEvent::FilesNotSent { send, reason } => {
                    assert_eq!(reason, "Could not send: this tab is paused");
                    answered.push(send);
                }
                MatrixEvent::ActionFailed(msg) => panic!("refused, not answered: {msg}"),
                _ => {}
            }
        }
        answered
    })
    .await
    .expect("a message and files past the cap are answered");
    assert_eq!(not_sent, [7, 8]);

    // Resume: the first 32 commands must execute in exact FIFO order (1..=32), never 33.
    handle.disarm_write_fence();
    handle.send(MatrixCmd::ResumeSync);
    let delivered = tokio::time::timeout(Duration::from_secs(10), async {
        let mut order = Vec::with_capacity(32);
        while order.len() < 32 {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Paginated { generation, .. } => order.push(generation),
                MatrixEvent::ActionFailed(err) => {
                    panic!("unexpected extra ActionFailed after resume: {err}");
                }
                _ => {}
            }
        }
        order
    })
    .await
    .expect("all 32 buffered commands must arrive after resume");
    let expected: Vec<u64> = (1..=32).collect();
    assert_eq!(delivered, expected);

    // Confirm command 33 does not sneak through afterwards.
    let extra_33 = tokio::time::timeout(Duration::from_millis(250), async {
        loop {
            if matches!(
                events.recv().await,
                Some(MatrixEvent::Paginated { generation: 33, .. })
            ) {
                return true;
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(!extra_33, "refused 33rd command must never execute");

    handle.send(MatrixCmd::Shutdown);
    handle.stopped().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// Unwinding a task that owns session managers and event handler drop guards drops
/// `Client` (no `Calls` handler `Arc` cycle) and aborts every background task so
/// `events` closes immediately without calling `.stop()` (`A4-1`).
#[tokio::test]
async fn worker_unwind_drops_client_and_closes_events_without_calling_stop() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let weak_client = client.downgrade();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();

    let task = rt::spawn(async move {
        let (_ignored_tx, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
        let own_refresh = std::sync::Arc::new(tokio::sync::watch::Sender::new(0u64));
        let own_room_names = people::OwnRoomNames::default();
        let left = left::LeftRooms::default();
        let notification_settings = client.notification_settings().await;
        let space_service =
            std::sync::Arc::new(matrix_sdk_ui::spaces::SpaceService::new(client.clone()).await);
        let people = people::People::start(
            client.clone(),
            events_tx.clone(),
            own_refresh.clone(),
            own_room_names.clone(),
            left.clone(),
            direct::Door::default(),
        );
        let relist = std::sync::Arc::new(tokio::sync::Notify::new());
        let manager = manage::Manager::new(
            client.clone(),
            events_tx.clone(),
            own_room_names.clone(),
            people.sync_poke(),
            own_refresh.clone(),
            left.clone(),
            notification_settings.clone(),
            relist,
            std::sync::Arc::clone(&space_service),
        );
        let manage_refresh = manager.refresh_signal();

        let _timelines = rooms::Timelines::new(
            client.clone(),
            events_tx.clone(),
            ignored.clone(),
            own_refresh.subscribe(),
            own_room_names,
            left.clone(),
        );
        let _people = people;
        let _manager = manager;
        let calls = calls::Calls::new(
            client.clone(),
            events_tx.clone(),
            ignored.clone(),
            left.clone(),
            true,
            notification_settings,
        );
        let _rtc_guard = calls.register_handler();
        let emote_mgr = emotes::EmoteManager::new(
            client.clone(),
            events_tx.clone(),
            left.clone(),
            space_service,
            manage_refresh.clone(),
        );
        let _emote_guards = emote_mgr.register_handlers(&client);
        let _state_guard = watch_room_state::<
            matrix_sdk::ruma::events::room::name::SyncRoomNameEvent,
        >(&client, &manage_refresh);
        let _agent = agent::Agent::new(
            client.clone(),
            events_tx.clone(),
            ignored,
            left,
            Metadata::Keep,
        );

        // Simulate an unexpected panic in the session loop — `.stop()` is never called.
        panic!("simulated mid-session unwind");
    });

    let join_err = task.await.expect_err("task should panic");
    assert!(join_err.is_panic());

    // Drain any initial event (`OwnProfile`) until EOF; must close promptly.
    let closed = rt::timeout(Duration::from_secs(3), async {
        while events_rx.recv().await.is_some() {}
    })
    .await;
    assert!(
        closed.is_ok(),
        "all background tasks holding events_tx must abort on unwind"
    );

    // Give aborted tasks a brief turn to release their dropped futures and `Client` clones.
    let released = rt::timeout(Duration::from_secs(3), async {
        while weak_client.get().is_some() {
            tokio::task::yield_now().await;
            rt::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(
        released.is_ok(),
        "Client must drop on unwind with zero Arc cycle in event handlers"
    );
}

/// Unwinding a task that started a REAL `SyncService`
/// genuinely held in `State::Running` (sliding-sync request held open by the stand-in
/// server) drops `SyncStopGuard`, which stops `SyncService` so the `Client` drops
/// before any respawn. Without `SyncStopGuard`, `SyncService` stays running forever.
#[tokio::test]
async fn worker_unwind_with_real_sync_service_stops_sync_and_drops_client() {
    let client = left::testing::Server {
        hold_sliding_sync: true,
        ..Default::default()
    }
    .client()
    .await;
    let slot = ActiveClientSlot::default();
    slot.set(&client);
    assert!(slot.is_alive());

    let task = rt::spawn(async move {
        let sync = std::sync::Arc::new(
            SyncService::builder(client.clone())
                .with_room_list_timeline_limit(20)
                .build()
                .await
                .expect("build real SyncService against stand-in server"),
        );
        let _sync_guard = SyncStopGuard::new(sync.clone(), SyncStarted::now());
        let state = sync.state();
        sync.start().await;
        // Verify sliding-sync is genuinely held in State::Running (never fell into
        // State::Error due to invalid sliding-sync body!).
        rt::sleep(Duration::from_millis(50)).await;
        assert!(
            matches!(state.get(), State::Running),
            "SyncService must still be genuinely Running right before unwind (T1)"
        );
        // Drop `client` local and unwind without calling normal `sync.stop()`.
        drop(client);
        panic!("simulated worker panic with running SyncService");
    });

    let err = task.await.expect_err("task should panic");
    assert!(err.is_panic());
    assert!(
        slot.wait_until_dropped(Duration::from_secs(4)).await,
        "SyncStopGuard must stop SyncService on unwind so Client drops before respawn"
    );
}

/// cancelling/dropping `Worker::run_session` itself mid-session against
/// a running sliding-sync stand-in drops `SyncStopGuard` and every handler/manager so
/// the `Client` drops cleanly and `events` closes.
#[tokio::test]
async fn run_session_unwind_drops_client_and_closes_events() {
    let client = left::testing::Server {
        hold_sliding_sync: true,
        ..Default::default()
    }
    .client()
    .await;
    let slot = ActiveClientSlot::default();
    slot.set(&client);
    let (_cmd_tx, cmd_rx) = unbounded_channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-run-session-unwind-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut worker = Worker {
        paths: Paths {
            config_dir: dir.join("config"),
            data_dir: dir.join("data"),
            log_dir: dir.join("log"),
            runtime_dir: dir.join("run"),
            profile: "test-run-session-unwind".into(),
        },
        options: WorkerOptions::app(SecretStoreMode::File, false),
        commands: cmd_rx,
        events: events_tx,
        fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        fence_is_up: tokio::sync::watch::Sender::new(false),
        ended: Ended::default(),
        client_slot: slot.clone(),
    };
    let active = session::ActiveSession {
        client,
        target: ReauthTarget {
            homeserver: "http://127.0.0.1:1".to_owned(),
            user_id: left::testing::ME.to_owned(),
            device_id: "STANDIN".to_owned(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        passphrase: String::new(),
        in_keyring: false,
        keyring_profile: None,
        crypto: Default::default(),
    };
    let left = left::LeftRooms::default();

    let handle = rt::spawn(async move {
        let _ = worker
            .run_session(&active, None, &left, &TokenWrites::default())
            .await;
        drop(active);
        drop(worker);
    });

    // Wait until `run_session` completes setup (SyncService::build + all_rooms + LoggedIn).
    let logged_in = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(ev) = events_rx.recv().await {
            if matches!(ev, MatrixEvent::LoggedIn { .. }) {
                return true;
            }
        }
        false
    })
    .await
    .expect("run_session must emit LoggedIn");
    assert!(logged_in);
    assert!(slot.is_alive());

    // Abort `run_session` directly (dropping every guard/manager on its stack).
    handle.abort();
    let _ = handle.await;

    assert!(
        slot.wait_until_dropped(Duration::from_secs(4)).await,
        "dropping run_session mid-flight must stop SyncService and drop Client"
    );
    // Event channel closes once worker's event sender drops with run_session.
    let closed = tokio::time::timeout(Duration::from_secs(2), async {
        while events_rx.recv().await.is_some() {}
    })
    .await;
    assert!(
        closed.is_ok(),
        "events channel must close when worker drops"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `run_session` emits `LoggedIn` only after `SyncService::build()`
/// and `all_rooms()` both succeed — an unauthenticated / failing setup emits no
/// `MatrixEvent::LoggedIn`.
#[tokio::test]
async fn run_session_does_not_emit_logged_in_when_setup_fails() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (_cmd_tx, cmd_rx) = unbounded_channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let nowhere = std::env::temp_dir().join("matrix-rat-no-login-on-fail");
    let mut worker = Worker {
        paths: Paths {
            config_dir: nowhere.join("config"),
            data_dir: nowhere.join("data"),
            log_dir: nowhere.join("log"),
            runtime_dir: nowhere.join("run"),
            profile: "test-no-login-on-fail".into(),
        },
        options: WorkerOptions::app(SecretStoreMode::File, false),
        commands: cmd_rx,
        events: events_tx,
        fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        fence_is_up: tokio::sync::watch::Sender::new(false),
        #[cfg(not(target_family = "wasm"))]
        client_slot: ActiveClientSlot::default(),
        ended: Ended::default(),
    };
    let active = session::ActiveSession {
        client,
        target: ReauthTarget {
            homeserver: "http://127.0.0.1:1".to_owned(),
            user_id: "@alice:example.org".to_owned(),
            device_id: "DEV".to_owned(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        passphrase: String::new(),
        in_keyring: false,
        keyring_profile: None,
        crypto: Default::default(),
    };
    let left = left::LeftRooms::default();
    let err = worker
        .run_session(&active, None, &left, &TokenWrites::default())
        .await;
    assert!(err.is_err(), "failing session setup must return Err");
    while let Ok(ev) = events_rx.try_recv() {
        assert!(
            !matches!(ev, MatrixEvent::LoggedIn { .. }),
            "LoggedIn must not be emitted when session setup fails: {ev:?}"
        );
    }
}

/// Panics inside `MatrixCmd::Recover` and `MatrixCmd::ReportContent` emit
/// `RecoverResult(Err)` and `ReportResult(Err)` instead of wedging UI modals.
#[tokio::test]
async fn panicking_recover_and_report_content_emit_error_fallbacks() {
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let recovered = super::run_guarded_recover(tx.clone(), async {
        panic!("synthetic recover panic");
    })
    .await;
    assert!(matches!(
        rx.try_recv(),
        Ok(MatrixEvent::RecoverResult(Err(_)))
    ));
    assert!(!recovered, "nothing is fetched after it");
    // Fetching what was caught while logged out follows a key that was accepted, and
    // only that; its own panic is told as well.
    for (result, goes_on) in [
        (Ok(Recovered::All), true),
        (Ok(Recovered::NotTheMainKey), true),
        (Err("no".to_owned()), false),
    ] {
        let recovered = super::run_guarded_recover(tx.clone(), async { result }).await;
        assert_eq!(recovered, goes_on);
        assert!(matches!(rx.try_recv(), Ok(MatrixEvent::RecoverResult(_))));
    }
    super::run_guarded_fetching(tx.clone(), async {
        panic!("synthetic fetching panic");
    })
    .await;
    assert!(matches!(
        rx.try_recv(),
        Ok(MatrixEvent::Devices(DevicesEvent::Fetching(
            Fetching::Failed(Some(_))
        )))
    ));

    super::run_guarded_report_content(tx, async {
        panic!("synthetic report_content panic");
    })
    .await;
    assert!(matches!(
        rx.try_recv(),
        Ok(MatrixEvent::ReportResult(Err(_)))
    ));
}

/// Verifies that a genuine panic unwind drops `SyncStopGuard` and stops `SyncService`
/// so the `Client` reference count drops to zero. Paired with
/// `worker_unwind_with_real_sync_service_stops_sync_and_drops_client` (which cancels
/// `run_session` directly, dropping all `run_session` locals in the same order),
/// this covers both real panic unwinding of the stop guard and `run_session` teardown.
#[tokio::test]
async fn run_session_panic_unwind_stops_sync_and_drops_client() {
    let client = left::testing::Server {
        hold_sliding_sync: true,
        ..Default::default()
    }
    .client()
    .await;
    let slot = ActiveClientSlot::default();
    slot.set(&client);
    let sync = std::sync::Arc::new(
        SyncService::builder(client.clone())
            .build()
            .await
            .expect("build SyncService against sliding-sync stand-in"),
    );
    sync.start().await;
    let mut state_stream = sync.state();
    let running = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if matches!(
                state_stream.get(),
                matrix_sdk_ui::sync_service::State::Running
            ) {
                return true;
            }
            if state_stream.next().await.is_none() {
                return false;
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        running,
        "SyncService must reach State::Running before panic"
    );
    drop(state_stream);
    drop(client);

    let guard_handle = rt::spawn(async move {
        let _stop_guard = SyncStopGuard::new(sync, SyncStarted::now());
        panic!("synthetic mid-session panic unwind");
    });
    let join_err = guard_handle
        .await
        .expect_err("task must unwind via real panic");
    assert!(join_err.is_panic(), "must be a real panic, not an abort");

    assert!(
        slot.wait_until_dropped(Duration::from_secs(4)).await,
        "SyncStopGuard unwind drop must stop SyncService and drop Client"
    );
}

#[tokio::test]
async fn run_active_session_emits_worker_needs_restart_when_client_outlives_fence() {
    let client = matrix_sdk::Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    // Hold a strong clone outside `ActiveSession` so the drop fence times out.
    let _pinned = client.clone();

    let (_cmd_tx, cmd_rx) = unbounded_channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let nowhere = std::env::temp_dir().join("matrix-rat-active-session-fence");
    let mut worker = Worker {
        paths: Paths {
            config_dir: nowhere.join("config"),
            data_dir: nowhere.join("data"),
            log_dir: nowhere.join("log"),
            runtime_dir: nowhere.join("run"),
            profile: "test-active-session-fence".into(),
        },
        options: WorkerOptions::app(SecretStoreMode::File, false),
        commands: cmd_rx,
        events: events_tx,
        fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        fence_is_up: tokio::sync::watch::Sender::new(false),
        ended: Ended::default(),
        client_slot: ActiveClientSlot::default(),
    };
    let active = session::ActiveSession {
        client,
        target: ReauthTarget {
            homeserver: "http://127.0.0.1:1".to_owned(),
            user_id: "@alice:example.org".to_owned(),
            device_id: "DEV".to_owned(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        passphrase: String::new(),
        in_keyring: false,
        keyring_profile: None,
        crypto: Default::default(),
    };
    let mut pending = None;
    let keep_running = worker
        .run_active_session_with_delays(
            active,
            None,
            &mut pending,
            Duration::from_millis(20),
            Duration::from_millis(60),
        )
        .await;
    assert!(
        !keep_running,
        "run_active_session must stop worker when old Client outlives fence"
    );
    let mut saw_restarting = false;
    let mut saw_needs_restart = false;
    while let Ok(ev) = events_rx.try_recv() {
        if matches!(ev, MatrixEvent::SessionRestarting) {
            saw_restarting = true;
        }
        if matches!(ev, MatrixEvent::WorkerNeedsRestart) {
            saw_needs_restart = true;
        }
    }
    assert!(saw_restarting, "expected SessionRestarting before retry");
    assert!(
        saw_needs_restart,
        "expected WorkerNeedsRestart when Client stayed alive past fence"
    );
}

/// The room whose message [`an_indexed_session`] indexed, and a word of it.
const INDEXED_ROOM: &str = "!indexed:localhost";
const INDEXED_WORD: &str = "mooncake";

/// A session of a fake server, in a profile of its own under `root`, whose client
/// synced a room with a message and indexed it; the server goes with it.
async fn an_indexed_session(
    root: &std::path::Path,
) -> (super::spaces::fake::Server, Paths, session::ActiveSession) {
    use super::spaces::fake;
    use matrix_sdk::authentication::SessionTokens;
    use matrix_sdk::authentication::matrix::MatrixSession;
    let said = serde_json::json!({
        "type": "m.room.message",
        "content": { "msgtype": "m.text", "body": format!("a {INDEXED_WORD} for everyone") },
        "sender": "@bob:localhost",
        "event_id": "$said",
        "origin_server_ts": 1_700_000_000_000_u64,
    });
    let mut room = fake::joined(false, vec![]);
    room["timeline"] = serde_json::json!({ "events": [said], "limited": false });
    let server = fake::Server::start(serde_json::json!({ "join": { INDEXED_ROOM: room } })).await;
    let _ = std::fs::remove_dir_all(root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "test".into(),
    };
    paths.create_dirs().unwrap();
    let client = session::offline_client(&paths, &server.url, "a passphrase", false)
        .await
        .unwrap();
    client
        .restore_session(matrix_sdk::AuthSession::Matrix(MatrixSession {
            meta: matrix_sdk::SessionMeta {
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
    client
        .sync_once(matrix_sdk::config::SyncSettings::default())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while found_in_index(&client).await == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the index never found it");
    let active = session::ActiveSession {
        target: ReauthTarget {
            homeserver: server.url.clone(),
            user_id: fake::ME.to_owned(),
            device_id: "FAKE".to_owned(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        client,
        passphrase: "a passphrase".to_owned(),
        in_keyring: false,
        keyring_profile: None,
        crypto: Default::default(),
    };
    (server, paths, active)
}

/// How many messages a search of [`INDEXED_ROOM`]'s index finds.
async fn found_in_index(client: &Client) -> usize {
    let room = client
        .get_room(INDEXED_ROOM.try_into().unwrap())
        .expect("the room");
    room.search(INDEXED_WORD, 10, None)
        .await
        .map_or(0, |result| result.total_count)
}

/// Whether the search index of `paths` is closed and its room's folder gone.
async fn assert_index_closed_and_gone(paths: &Paths, held: &Client) {
    assert_eq!(
        found_in_index(held).await,
        0,
        "the room's index is still open"
    );
    assert!(!paths.search_dir().join(INDEXED_ROOM).exists());
    match session::store_open_below(paths.search_dir()).await {
        Some(open) => assert!(!open, "a file of the index is still open"),
        None => eprintln!("skipped: without /proc what is open cannot be told"),
    }
}

/// A logout during the drop fence of a restart, while the SDK's own tasks still hold
/// the client of the session that failed (`end_session` closed its stores, not its
/// search index): before the logout deletes the folders, the index of the room the
/// client opened is closed through that hold, and no file of the index is open.
#[tokio::test(flavor = "multi_thread")]
async fn a_logout_during_the_drop_fence_closes_the_held_search_index_first() {
    let root = std::env::temp_dir().join(format!(
        "matrix-rat-fence-logout-index-{}",
        std::process::id()
    ));
    let (_server, paths, active) = an_indexed_session(&root).await;

    // The session failed and `end_session` closed it, while a task holds the client.
    let held = active.client.clone();
    let weak_client = active.client.downgrade();
    session::close(&paths, active).await;
    close_held_index_for_good(&paths, &weak_client, Duration::from_millis(100)).await;

    assert_index_closed_and_gone(&paths, &held).await;
    drop(held);
    let _ = std::fs::remove_dir_all(&root);
}

/// "Log out" on the re-authenticate form after a soft logout, while the SDK's own
/// tasks still hold the client of the session that ended (closed, not for good):
/// before the logout deletes the folders, the index of the room the client opened is
/// closed through that hold, and no file of the index is open.
#[tokio::test(flavor = "multi_thread")]
async fn a_logout_after_a_soft_logout_closes_the_held_search_index_first() {
    let root = std::env::temp_dir().join(format!(
        "matrix-rat-soft-logout-index-{}",
        std::process::id()
    ));
    let (_server, paths, active) = an_indexed_session(&root).await;
    let held = active.client.clone();
    let (commands, command_rx) = unbounded_channel();
    let (events, mut events_rx) = crate::matrix::matrix_event_channel();
    let mut worker = Worker {
        paths: paths.clone(),
        options: WorkerOptions::app(SecretStoreMode::File, false),
        commands: command_rx,
        events,
        fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        fence_is_up: tokio::sync::watch::Sender::new(false),
        ended: Ended::default(),
        client_slot: ActiveClientSlot::default(),
    };

    // The server ended the session softly; the form waits.
    let (pending, marked) = worker
        .end_soft_logout(active, &left::LeftRooms::default())
        .await;
    assert!(marked, "its store gives its drafts");
    let PendingAuth::Reauth {
        target,
        passphrase,
        in_keyring,
        keyring_profile,
        held: weak_client,
        ..
    } = pending
    else {
        panic!("the re-authenticate form must wait");
    };
    commands.send(MatrixCmd::Logout).unwrap();
    commands.send(MatrixCmd::Shutdown).unwrap();
    let next = worker
        .wait_for_login(
            Some((target, passphrase, in_keyring, keyring_profile)),
            weak_client,
            None,
            None,
        )
        .await;
    assert!(next.is_none());
    let mut logged_out = false;
    while let Ok(event) = events_rx.try_recv() {
        logged_out |= matches!(event, MatrixEvent::LoggedOut);
    }
    assert!(logged_out);

    assert_index_closed_and_gone(&paths, &held).await;
    drop(held);
    let _ = std::fs::remove_dir_all(&root);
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
