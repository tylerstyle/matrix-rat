use super::*;
use crate::matrix::left::LeftRooms;
use crate::matrix::left::testing::{BOB, Server};
use crate::matrix::{MatrixCmd, spawn};
use crate::paths::Paths;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::room_id;

/// The room's info keeps no waker for the watch's turns for other things (a
/// refresh, a postponed fetch), as eyeball's `Subscriber` kept one each.
#[tokio::test]
async fn a_room_s_info_keeps_no_waker_for_turns_of_the_watch_it_did_not_wake() {
    use crate::wakers::testing::kept_over_turns;

    let client = Server {
        joined: vec!["!a:localhost"],
        ..Server::default()
    }
    .client()
    .await;
    let room = client.get_room(room_id!("!a:localhost")).unwrap();
    let mut bare = room.subscribe_info();
    assert!(
        kept_over_turns(&mut bare, 50) >= 50,
        "as the SDK hands it out"
    );
    let mut changes = info_changes(&room);
    assert_eq!(kept_over_turns(&mut changes, 50), 0);
    assert!(
        changes.kept() <= 1,
        "the info kept {} wakers",
        changes.kept()
    );
}

/// What a command left running holds the session's client: it is given up when the
/// session ends, so that nothing of the session outlives it.
#[tokio::test]
async fn commands_left_running_end_with_the_session() {
    let client = Server::default().client().await;
    let settings = client.notification_settings().await;
    let space_service = Arc::new(SpaceService::new(client.clone()).await);
    let (events, _received) = crate::matrix::matrix_event_channel();
    let mut manager = Manager::new(
        client,
        events,
        crate::matrix::people::OwnRoomNames::default(),
        Arc::new(Notify::new()),
        Arc::new(watch::Sender::new(0)),
        LeftRooms::default(),
        settings,
        Arc::new(Notify::new()),
        space_service,
    );
    let (held, released) = tokio::sync::oneshot::channel::<()>();
    manager.spawn_guarded_task(
        "manage::test_hold",
        Limit::asks(TASK_BUDGET),
        async move {
            let _held = held;
            std::future::pending::<()>().await;
        },
        ManageEvent::Opened {
            request: 1,
            result: Err("unexpected".to_owned()),
        },
    );
    // Opening and closing the room info view leave it running: what was started on
    // the server carries on (a leave, a kick, a new name).
    manager.handle(ManageCmd::Info {
        room_id: "!elsewhere:localhost".to_owned(),
    });
    manager.handle(ManageCmd::StopInfo);
    // Time for an abort, had there been one, to take effect.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut released = released;
    assert!(
        matches!(
            released.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ),
        "given up with the room info view"
    );
    manager.stop();
    let outcome = tokio::time::timeout(Duration::from_secs(10), released)
        .await
        .expect("the work was given up");
    assert!(outcome.is_err(), "it ended without finishing");
}

/// A panic inside a `Manager::spawn_guarded_task` delivers its fallback
/// `ManageEvent` so modal `busy` state clears instead of spinning forever.
#[tokio::test]
async fn panicking_manage_task_delivers_fallback_event() {
    let client = crate::matrix::left::testing::Server::default()
        .client()
        .await;
    let settings = client.notification_settings().await;
    let space_service = Arc::new(matrix_sdk_ui::spaces::SpaceService::new(client.clone()).await);
    let (events, mut received) = crate::matrix::matrix_event_channel();
    let mut manager = Manager::new(
        client,
        events,
        crate::matrix::people::OwnRoomNames::default(),
        Arc::new(Notify::new()),
        Arc::new(watch::Sender::new(0)),
        LeftRooms::default(),
        settings,
        Arc::new(Notify::new()),
        space_service,
    );
    manager.spawn_guarded_task(
        "manage::join",
        Limit::changes(TASK_BUDGET, "you joined the room"),
        async {
            panic!("synthetic manage join panic");
        },
        ManageEvent::Opened {
            request: 55,
            result: Err("Could not join the room.".to_owned()),
        },
    );
    let ev = tokio::time::timeout(Duration::from_secs(2), received.recv())
        .await
        .expect("timed out waiting for manage fallback")
        .expect("events closed");
    assert!(matches!(
        ev,
        MatrixEvent::Manage(ManageEvent::Opened {
            request: 55,
            result: Err(_),
        })
    ));
}

/// A command that runs out of its budget (in the browser a request that is never
/// answered is never given up) is told, saying why, and only once.
#[tokio::test]
async fn a_command_that_runs_out_of_its_budget_is_told_in_time() {
    let client = crate::matrix::left::testing::Server::default()
        .client()
        .await;
    let settings = client.notification_settings().await;
    let space_service = Arc::new(matrix_sdk_ui::spaces::SpaceService::new(client.clone()).await);
    let (events, mut received) = crate::matrix::matrix_event_channel();
    let mut manager = Manager::new(
        client,
        events,
        crate::matrix::people::OwnRoomNames::default(),
        Arc::new(Notify::new()),
        Arc::new(watch::Sender::new(0)),
        LeftRooms::default(),
        settings,
        Arc::new(Notify::new()),
        space_service,
    );
    manager.task_budget = Duration::from_millis(200);
    for (limit, told) in [
        (
            Limit::asks(TASK_BUDGET),
            "Could not open the chat: the server did not answer in time",
        ),
        // A change may have been made.
        (
            Limit::changes(TASK_BUDGET, "the chat was started"),
            "It is not known whether the chat was started: the server did not answer in time",
        ),
    ] {
        manager.spawn_guarded_task(
            "manage::direct_chat",
            limit,
            std::future::pending(),
            ManageEvent::Opened {
                request: 56,
                result: Err("Could not open the chat.".to_owned()),
            },
        );
        let event = tokio::time::timeout(Duration::from_secs(5), received.recv())
            .await
            .expect("the popup would wait for ever")
            .expect("events closed");
        let MatrixEvent::Manage(ManageEvent::Opened {
            request: 56,
            result: Err(text),
        }) = event
        else {
            panic!("not the command's answer");
        };
        assert_eq!(text, told);
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(300), received.recv())
            .await
            .is_err(),
        "told once"
    );
}

/// The room commands of a session with `client`, and what they answer.
pub(super) async fn commands(
    client: &Client,
    left: &LeftRooms,
) -> (Manager, crate::matrix::MatrixEventRx) {
    let (events, received) = crate::matrix::matrix_event_channel();
    let manager = Manager::new(
        client.clone(),
        events,
        crate::matrix::people::OwnRoomNames::default(),
        Arc::new(Notify::new()),
        Arc::new(watch::Sender::new(0)),
        left.clone(),
        client.notification_settings().await,
        Arc::new(Notify::new()),
        Arc::new(SpaceService::new(client.clone()).await),
    );
    (manager, received)
}

/// Runs `command`, whose request to a path with `silent` in it gets no answer, with the
/// clock going straight to the next limit once it was asked. What it says, and when.
pub(super) async fn unanswered(
    server: &crate::matrix::spaces::fake::Server,
    manager: &mut Manager,
    received: &mut crate::matrix::MatrixEventRx,
    command: ManageCmd,
    silent: impl Fn(&crate::matrix::spaces::fake::Request) -> bool,
) -> (ManageEvent, Duration) {
    let before = server.requests().len();
    let name = command.name();
    let began = tokio::time::Instant::now();
    manager.handle(command);
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !server.requests()[before..].iter().any(&silent) {
        if let Ok(MatrixEvent::Manage(event)) = received.try_recv()
            && is_answer(&event)
        {
            panic!("{name} was answered before it asked: {}", told(event));
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{name} asked only for {:?}",
            &server.requests()[before..]
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::pause();
    let event = loop {
        if let MatrixEvent::Manage(event) = received.recv().await.expect("events closed")
            && is_answer(&event)
        {
            break event;
        }
    };
    let took = began.elapsed();
    tokio::time::resume();
    (event, took)
}

/// Whether it says what became of a command, or shows what was asked for.
fn is_answer(event: &ManageEvent) -> bool {
    matches!(
        event,
        ManageEvent::Done { .. }
            | ManageEvent::StepDone { .. }
            | ManageEvent::Info { .. }
            | ManageEvent::SpaceEdited { .. }
            | ManageEvent::Left { .. }
            | ManageEvent::Opened { .. }
            | ManageEvent::Knocked { .. }
            | ManageEvent::SpaceCreated { .. }
    )
}

/// Why a change was not made, or not known to be.
pub(super) fn told(event: ManageEvent) -> String {
    match event {
        ManageEvent::Done { result, .. }
        | ManageEvent::StepDone { result, .. }
        | ManageEvent::SpaceEdited { result, .. }
        | ManageEvent::Left { result, .. } => result.unwrap_err(),
        ManageEvent::Opened { result, .. }
        | ManageEvent::Knocked { result, .. }
        | ManageEvent::SpaceCreated { result, .. } => result.unwrap_err(),
        other => panic!("not the answer to a change: {other:?}"),
    }
}

/// A small change is told of after as long as one request may take, or two; what may
/// rightly take long keeps its time. In both cases the server may have done it, and
/// nothing says that it could not be done.
#[tokio::test]
async fn a_change_without_an_answer_is_told_as_not_known_and_a_small_one_soon() {
    changes_without_an_answer(None).await;
}

/// Natively the SDK gives a request up after thirty seconds itself, before some commands
/// have used up their time, and at the same moment as others.
#[tokio::test]
async fn a_change_whose_request_the_sdk_gave_up_is_told_as_not_known() {
    changes_without_an_answer(Some(Duration::from_millis(29_500))).await;
}

/// `patience`: how long the SDK waits for an answer, if not for ever.
async fn changes_without_an_answer(patience: Option<Duration>) {
    use crate::matrix::spaces::fake;

    const ROOM: &str = "!room:localhost";
    const SPACE: &str = "!space:localhost";
    const OLD: &str = "!old:localhost";
    const NEW: &str = "!new:localhost";
    const BOB: &str = "@bob:localhost";
    let content = || serde_json::json!({ "users": { fake::ME: 100 } });
    let levels = || fake::state(LEVELS, "", content());
    let bob = fake::state(
        "m.room.member",
        BOB,
        serde_json::json!({ "membership": "join" }),
    );
    let child = serde_json::json!({ "via": ["localhost"] });
    let closed = serde_json::json!({ "body": "", "replacement_room": NEW });
    // The server says what it is asked, and is silent about what it is to change.
    let changes =
        |request: &fake::Request| request.method != "GET" && !request.path.contains("/keys/");
    let server = fake::Server::answering(
        serde_json::json!({ "join": {
            ROOM: fake::joined(false, vec![levels(), bob]),
            SPACE: fake::joined(true, vec![
                levels(),
                fake::state("m.space.child", ROOM, child),
            ]),
            OLD: fake::joined(false, vec![
                levels(),
                fake::state("m.room.tombstone", "", closed),
            ]),
        } }),
        Box::new(move |request| {
            if changes(request) {
                return Some(fake::Reply::Never);
            }
            if fake::asks_for_the_limit(request) {
                return Some(fake::Reply::Json(fake::UPLOADS.into()));
            }
            let path = request.path.as_str();
            if path.contains("/state/m.room.encryption/") {
                let none = serde_json::json!({ "errcode": "M_NOT_FOUND", "error": "" });
                return Some(fake::Reply::Status(404, none.to_string()));
            }
            let said = if path.contains("/state/m.room.member/") {
                serde_json::json!({ "membership": "join" })
            } else if path.contains("/state/m.room.power_levels") {
                content()
            } else if path.ends_with("/members") {
                serde_json::json!({ "chunk": [] })
            } else if path.ends_with("/capabilities") {
                serde_json::json!({ "capabilities": {} })
            } else {
                return None;
            };
            Some(fake::Reply::Json(said.to_string()))
        }),
    )
    .await;
    let client = match patience {
        Some(patience) => fake::impatient_client(&server, patience).await,
        None => fake::waiting_client(&server).await,
    };
    let left = LeftRooms::default();
    let (mut manager, mut received) = commands(&client, &left).await;

    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let picture = crate::upload::Source::Bytes {
        name: "rats.png".to_owned(),
        mime: "image/png".to_owned(),
        data: png.into_inner().into(),
        video: None,
        small: None,
    };
    let (room_id, user_id) = (|| ROOM.to_owned(), || BOB.to_owned());
    let some = |text: &str| Some(text.to_owned());
    let commands: Vec<(ManageCmd, u64, &str)> = vec![
        (
            ManageCmd::SetName {
                room_id: room_id(),
                name: "Rats".into(),
            },
            30,
            "the room was renamed",
        ),
        (
            ManageCmd::SetTopic {
                room_id: room_id(),
                topic: "Cheese".into(),
            },
            30,
            "the topic was changed",
        ),
        (
            ManageCmd::Kick {
                request: 1,
                room_id: room_id(),
                user_id: user_id(),
                reason: None,
            },
            30,
            "they were removed",
        ),
        (
            ManageCmd::Ban {
                request: 1,
                room_id: room_id(),
                user_id: user_id(),
                reason: None,
            },
            30,
            "they were banned",
        ),
        (
            ManageCmd::Unban {
                request: 1,
                room_id: room_id(),
                user_id: user_id(),
                reason: None,
            },
            30,
            "they were unbanned",
        ),
        (
            ManageCmd::DeclineKnock {
                request: 1,
                room_id: room_id(),
                user_id: user_id(),
            },
            30,
            "the request to join was declined",
        ),
        (
            ManageCmd::BanKnock {
                request: 1,
                room_id: room_id(),
                user_id: user_id(),
                reason: None,
            },
            30,
            "they were banned",
        ),
        (
            ManageCmd::SetRole {
                request: 1,
                room_id: room_id(),
                user_id: user_id(),
                level: 50,
            },
            60,
            "the role was changed",
        ),
        (
            ManageCmd::SetPermissions {
                room_id: room_id(),
                edit: PermissionsEdit {
                    next: RoomPermissions {
                        invite: 50,
                        ..RoomPermissions::default()
                    },
                    ..PermissionsEdit::default()
                },
            },
            60,
            "the permissions were changed",
        ),
        (
            ManageCmd::SetGuestAccess {
                room_id: room_id(),
                access: RoomGuestAccess::Forbidden,
            },
            30,
            "guest access was changed",
        ),
        (
            ManageCmd::SetListed {
                room_id: room_id(),
                listed: true,
            },
            30,
            "the public directory was changed",
        ),
        (
            ManageCmd::SetHistoryVisibility {
                room_id: room_id(),
                visibility: RoomHistory::Joined,
            },
            30,
            "history visibility was changed",
        ),
        (
            ManageCmd::RemoveRoomAvatar { room_id: room_id() },
            30,
            "the room picture was removed",
        ),
        (
            ManageCmd::SetRoomAvatar {
                room_id: room_id(),
                source: picture,
                metadata: crate::picture_metadata::Metadata::Keep,
            },
            60,
            "the room picture was changed",
        ),
        (
            ManageCmd::SetAddresses {
                room_id: room_id(),
                canonical: some("#rats:localhost"),
                alt_aliases: Vec::new(),
            },
            30,
            "the addresses were changed",
        ),
        (
            ManageCmd::CreateLocalAlias {
                room_id: room_id(),
                alias: "#rats:localhost".into(),
            },
            30,
            "the local address was created",
        ),
        (
            ManageCmd::DeleteLocalAlias {
                room_id: room_id(),
                alias: "#rats:localhost".into(),
            },
            30,
            "the local address was deleted",
        ),
        (
            ManageCmd::SetOwnName {
                room_id: room_id(),
                name: some("Al"),
            },
            60,
            "your name in this room was changed",
        ),
        (
            ManageCmd::SetFavourite {
                room_id: room_id(),
                on: true,
            },
            60,
            "the favourites were changed",
        ),
        (
            ManageCmd::SetLowPriority {
                room_id: room_id(),
                on: true,
            },
            60,
            "low priority was changed",
        ),
        (
            ManageCmd::SetNotify {
                room_id: room_id(),
                level: NotifyLevel::Mute,
            },
            60,
            "the notifications of this room were changed",
        ),
        (
            ManageCmd::SetJoinRule {
                room_id: room_id(),
                rule: RoomJoinRule::Public,
                add: Vec::new(),
                remove: Vec::new(),
            },
            60,
            "who can join was changed",
        ),
        (
            ManageCmd::EnableEncryption { room_id: room_id() },
            60,
            "encryption was enabled",
        ),
        (
            ManageCmd::SetDirect {
                room_id: room_id(),
                direct: true,
            },
            30,
            "the direct-chat setting was changed",
        ),
        (
            ManageCmd::EditSpace {
                request: 1,
                space_id: SPACE.into(),
                child_id: ROOM.into(),
                edit: SpaceEdit::Remove,
            },
            60,
            "the space was changed",
        ),
        (
            ManageCmd::Leave { room_id: room_id() },
            60,
            "you left the room",
        ),
        (
            ManageCmd::Knock {
                request: 2,
                target: NEW.into(),
                via: Vec::new(),
                reason: None,
            },
            20,
            "the request to join went out",
        ),
        (
            ManageCmd::Join {
                request: 3,
                target: NEW.into(),
                via: Vec::new(),
            },
            180,
            "you joined the room",
        ),
        (
            ManageCmd::FollowTombstone {
                request: 4,
                room_id: OLD.into(),
            },
            180,
            "you joined the replacement room",
        ),
        (
            ManageCmd::DirectChat {
                request: 5,
                user_id: "@erin:localhost".into(),
                create: true,
            },
            180,
            "the chat was started",
        ),
        (
            ManageCmd::Create {
                request: 6,
                name: "Rats".into(),
                topic: None,
                alias: None,
                encrypted: false,
            },
            180,
            "the room was created",
        ),
        (
            ManageCmd::CreateSpace {
                request: 7,
                name: "Rats".into(),
                topic: None,
                alias: None,
            },
            180,
            "the space was created",
        ),
        (
            ManageCmd::Upgrade {
                request: 8,
                room_id: room_id(),
            },
            120,
            "the room was upgraded",
        ),
    ];
    for (command, seconds, done) in commands {
        let name = command.name();
        let (event, took) =
            unanswered(&server, &mut manager, &mut received, command, changes).await;
        assert_eq!(
            told(event),
            format!("It is not known whether {done}: {}", requests::TOO_SLOW),
            "{name}"
        );
        let limit = Duration::from_secs(seconds);
        // It ends with its own limit, some of which went by before the request; or with the
        // SDK's, where that comes first. (Pictures, upgrades and notifications have one of
        // their own there.)
        assert!(
            took <= limit + Duration::from_secs(2)
                && took + Duration::from_secs(5) > patience.unwrap_or(limit).min(limit),
            "{name} took {took:?}"
        );
    }
    // Nothing of all that was done here either: the room is still there.
    let room = client.get_room(room_id!("!room:localhost")).unwrap();
    assert_eq!(room.state(), RoomState::Joined);
    assert!(!left.gone(&room));
}

/// Natively the SDK gives up a request after thirty seconds itself, and a room is asked
/// for once only: the server may have made it by then.
#[tokio::test]
async fn a_room_whose_making_the_sdk_gave_up_is_told_as_not_known() {
    use crate::matrix::spaces::fake;

    let creates = |request: &fake::Request| request.path.ends_with("/createRoom");
    let server = fake::Server::answering(
        serde_json::json!({}),
        Box::new(move |request| creates(request).then_some(fake::Reply::Never)),
    )
    .await;
    let client = fake::client(&server).await;
    let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
    let command = ManageCmd::Create {
        request: 1,
        name: "Rats".into(),
        topic: None,
        alias: None,
        encrypted: false,
    };
    let (event, took) = unanswered(&server, &mut manager, &mut received, command, creates).await;
    assert!(took < Duration::from_secs(40), "{took:?}");
    assert_eq!(
        told(event),
        "It is not known whether the room was created: the server did not answer in time"
    );
}

/// Leaving is done when the server let go of the user; that it forgets the room is asked
/// for after that, once, and changes nothing about it.
#[tokio::test]
async fn a_room_that_was_left_counts_as_left_although_nobody_answers_about_forgetting_it() {
    use crate::matrix::spaces::fake;

    let forgets = |request: &fake::Request| request.path.ends_with("/forget");
    for (was, room, patience) in [
        ("join", fake::joined(false, vec![]), None),
        ("invite", fake::invited(false), None),
        ("invite", fake::invited(false), Some(30)),
        ("knock", fake::knocked(false), None),
    ] {
        let rooms = serde_json::json!({ was: { "!room:localhost": room } });
        let server = fake::Server::answering(
            rooms,
            Box::new(move |request| forgets(request).then_some(fake::Reply::Never)),
        )
        .await;
        let patience = patience.map(Duration::from_secs);
        let (client, inside) = fake::own_client(&server, patience).await;
        let left = LeftRooms::default();
        let (manager, mut received) = commands(&client, &left).await;
        let mut manager = manager.with_crypto(inside);
        let room = client.get_room(room_id!("!room:localhost")).unwrap();
        let command = ManageCmd::Leave {
            room_id: "!room:localhost".into(),
        };
        let (event, took) =
            unanswered(&server, &mut manager, &mut received, command, forgets).await;
        assert!(
            matches!(&event, ManageEvent::Left { result: Ok(()), .. }),
            "{was}: {event:?}"
        );
        assert!(took < Duration::from_secs(32), "{was}: {took:?}");
        assert!(left.gone(&room));
        let asked = server.requests();
        let asked = asked.iter().filter(|r| forgets(r)).count();
        assert_eq!(asked, 1, "{was}, {patience:?}");
    }
}

/// The sync tells of a room that was left also where nobody answers that it was. A server
/// that refuses something else is believed.
#[tokio::test]
async fn a_room_that_the_sync_shows_as_left_was_left_although_leaving_got_no_answer() {
    use crate::matrix::spaces::fake;

    const ROOM: &str = "!room:localhost";
    let leaves = |request: &fake::Request| request.path.ends_with("/leave");
    for (was, room, told_by_sync) in [
        ("invite", fake::invited(false), true),
        ("join", fake::joined(false, vec![]), true),
        ("join", fake::joined(false, vec![]), false),
    ] {
        let syncs = std::sync::atomic::AtomicUsize::new(0);
        let server = fake::Server::answering(
            serde_json::json!({ was: { ROOM: room } }),
            Box::new(move |request| {
                if leaves(request) {
                    return Some(fake::Reply::Never);
                }
                let nth = || syncs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                (told_by_sync && request.path.ends_with("/sync") && nth() > 0).then(|| {
                    let gone = serde_json::json!({
                        "next_batch": "s2",
                        "rooms": { "leave": { ROOM: {} } },
                    });
                    fake::Reply::Json(gone.to_string())
                })
            }),
        )
        .await;
        let client = fake::impatient_client(&server, Duration::from_secs(30)).await;
        let left = LeftRooms::default();
        let (mut manager, mut received) = commands(&client, &left).await;
        let room = client.get_room(room_id!("!room:localhost")).unwrap();
        manager.handle(ManageCmd::Leave {
            room_id: ROOM.into(),
        });
        let asked = async {
            while !server.requests().iter().any(leaves) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), asked)
            .await
            .expect("it was not left");
        client
            .sync_once(matrix_sdk::config::SyncSettings::default())
            .await
            .unwrap();
        tokio::time::pause();
        let result = loop {
            if let MatrixEvent::Manage(ManageEvent::Left { result, .. }) =
                received.recv().await.expect("events closed")
            {
                break result;
            }
        };
        tokio::time::resume();
        let unsure = "It is not known whether you left the room: the server did not answer \
                      in time";
        let says = if told_by_sync {
            Ok(())
        } else {
            Err(unsure.to_owned())
        };
        assert_eq!(result, says, "{was}");
        assert_eq!(left.gone(&room), told_by_sync, "{was}");
        let asked = server.requests();
        let forgotten = asked.iter().filter(|r| r.path.ends_with("/forget"));
        assert_eq!(forgotten.count(), usize::from(told_by_sync), "{was}");
    }
}

/// An error that does not say why it came is a missing answer only where the SDK gives a
/// request up, and then: in the browser it waits, and a refusal may come late.
#[tokio::test(start_paused = true)]
async fn a_late_refusal_is_a_refusal_where_the_sdk_waits_for_ever() {
    for (after, gives_up, timed_out) in [
        (Duration::from_millis(29_500), Some(STEP), true),
        (Duration::from_secs(5), Some(STEP), false),
        (Duration::from_millis(29_500), None, false),
        (Duration::from_secs(50), None, false),
    ] {
        let refused = async {
            tokio::time::sleep(after).await;
            "refused"
        };
        assert_eq!(
            noting_time(refused, gives_up).await,
            ("refused", timed_out),
            "{after:?}, {gives_up:?}"
        );
    }
}

/// The SDK tries three times to change the notifications, and says no more in the end than
/// that it did not work.
#[tokio::test]
async fn notifications_that_were_refused_only_after_a_try_without_an_answer_are_not_known() {
    use crate::matrix::spaces::fake;

    let changes =
        |request: &fake::Request| request.method == "PUT" && request.path.contains("/pushrules/");
    for (silent_at_first, says) in [
        (
            true,
            "It is not known whether the notifications of this room were changed: the server \
             did not answer in time",
        ),
        (
            false,
            "Could not change the notifications: the server did not take the change; try \
             again in a moment",
        ),
    ] {
        let tries = std::sync::atomic::AtomicUsize::new(0);
        let server = fake::Server::answering(
            serde_json::json!({ "join": { "!room:localhost": fake::joined(false, vec![]) } }),
            Box::new(move |request| {
                changes(request).then(|| {
                    let nth = tries.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if nth == 0 && silent_at_first {
                        fake::Reply::Never
                    } else {
                        fake::Reply::Status(403, r#"{"errcode":"M_FORBIDDEN"}"#.into())
                    }
                })
            }),
        )
        .await;
        let patience = Duration::from_millis(29_500);
        let client = fake::impatient_client(&server, patience).await;
        let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
        let command = ManageCmd::SetNotify {
            room_id: "!room:localhost".into(),
            level: NotifyLevel::Mute,
        };
        let event = if silent_at_first {
            unanswered(&server, &mut manager, &mut received, command, changes)
                .await
                .0
        } else {
            manager.handle(command);
            loop {
                if let MatrixEvent::Manage(event) = received.recv().await.unwrap()
                    && is_answer(&event)
                {
                    break event;
                }
            }
        };
        assert_eq!(told(event), says);
    }
}

/// Whether a room is encrypted already is asked first, with a limit of its own. Nothing is
/// sent as long as nobody says so.
#[tokio::test]
async fn encryption_is_not_turned_on_while_nobody_says_whether_it_is_on_already() {
    use crate::matrix::spaces::fake;

    const ROOM: &str = "!room:localhost";
    let asks = |request: &fake::Request| {
        request.method == "GET" && request.path.contains("/state/m.room.encryption")
    };
    for silent in [true, false] {
        let server = fake::Server::answering(
            serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
            Box::new(move |request| {
                let unknown = || {
                    let no = r#"{"errcode":"M_NOT_FOUND","error":"No."}"#;
                    fake::Reply::Status(404, no.to_owned())
                };
                asks(request).then(|| {
                    if silent {
                        fake::Reply::Never
                    } else {
                        unknown()
                    }
                })
            }),
        )
        .await;
        let client = fake::waiting_client(&server).await;
        let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
        let command = ManageCmd::EnableEncryption {
            room_id: ROOM.into(),
        };
        if silent {
            let (event, took) =
                unanswered(&server, &mut manager, &mut received, command, asks).await;
            assert_eq!(
                told(event),
                "Could not enable encryption: the server does not say whether it is on already."
            );
            assert!(took < Duration::from_secs(6), "{took:?}");
            assert!(server.sent_state(ROOM).is_empty());
        } else {
            manager.handle(command);
            let sent = async {
                while server.sent_state(ROOM).is_empty() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            };
            tokio::time::timeout(Duration::from_secs(20), sent)
                .await
                .expect("it was not turned on");
            assert_eq!(server.sent_state(ROOM)[0].0, "m.room.encryption");
        }
    }
}

/// The other half of a room's link to its space is a courtesy, and the space has the room
/// without it.
#[tokio::test]
async fn a_room_is_in_the_space_although_nobody_answers_about_its_link_back() {
    use crate::matrix::spaces::fake;

    let links = |request: &fake::Request| request.path.contains("/state/m.space.parent/");
    let server = fake::Server::answering(
        serde_json::json!({ "join": {
            "!space:localhost": fake::joined(true, vec![]),
            "!room:localhost": fake::joined(false, vec![]),
        } }),
        Box::new(move |request| links(request).then_some(fake::Reply::Never)),
    )
    .await;
    let client = fake::waiting_client(&server).await;
    let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
    let command = ManageCmd::EditSpace {
        request: 1,
        space_id: "!space:localhost".into(),
        child_id: "!room:localhost".into(),
        edit: SpaceEdit::Add,
    };
    let (event, took) = unanswered(&server, &mut manager, &mut received, command, links).await;
    assert!(
        matches!(&event, ManageEvent::SpaceEdited { result: Ok(()), .. }),
        "{event:?}"
    );
    assert!(took < Duration::from_secs(32), "{took:?}");
}

/// Nor does the link take the change of the space beyond its time, however long that one
/// took by itself.
#[tokio::test]
async fn a_room_put_into_a_space_late_is_told_as_put_there_although_its_link_gets_no_answer() {
    use crate::matrix::spaces::fake;

    let held = Arc::new(tokio::sync::Semaphore::new(0));
    let permits = held.clone();
    let changes = |request: &fake::Request| request.path.contains("/state/m.space.child/");
    let links = |request: &fake::Request| request.path.contains("/state/m.space.parent/");
    let server = fake::Server::answering(
        serde_json::json!({ "join": {
            "!space:localhost": fake::joined(true, vec![]),
            "!room:localhost": fake::joined(false, vec![]),
        } }),
        Box::new(move |request| {
            if links(request) {
                return Some(fake::Reply::Never);
            }
            let sent = || r#"{"event_id":"$sent"}"#.to_owned();
            changes(request).then(|| fake::Reply::Held(permits.clone(), sent()))
        }),
    )
    .await;
    let client = fake::waiting_client(&server).await;
    let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
    manager.handle(ManageCmd::EditSpace {
        request: 1,
        space_id: "!space:localhost".into(),
        child_id: "!room:localhost".into(),
        edit: SpaceEdit::Add,
    });
    let until = async |asked: &dyn Fn(&fake::Request) -> bool| {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !server.requests().iter().any(asked) {
            assert!(std::time::Instant::now() < deadline, "it does not ask");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    until(&changes).await;
    // The answer takes its time, and comes.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(40)).await;
    tokio::time::resume();
    held.add_permits(1);
    until(&links).await;
    tokio::time::pause();
    let event = loop {
        if let MatrixEvent::Manage(event) = received.recv().await.expect("events closed")
            && is_answer(&event)
        {
            break event;
        }
    };
    assert!(
        matches!(&event, ManageEvent::SpaceEdited { result: Ok(()), .. }),
        "{event:?}"
    );
}

/// A room just joined does not say yet whether it is encrypted. The server is asked, and
/// the window does not wait for ever for what it says.
#[tokio::test]
async fn the_details_of_a_room_come_although_nobody_says_whether_it_is_encrypted() {
    use crate::matrix::spaces::fake;

    let asks = |request: &fake::Request| request.path.contains("/state/m.room.encryption");
    let server = fake::Server::answering(
        serde_json::json!({ "join": { "!room:localhost": fake::joined(false, vec![
            fake::state("m.room.name", "", serde_json::json!({ "name": "Rats" })),
        ]) } }),
        Box::new(move |request| asks(request).then_some(fake::Reply::Never)),
    )
    .await;
    let client = fake::waiting_client(&server).await;
    let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
    let command = ManageCmd::Info {
        room_id: "!room:localhost".into(),
    };
    let answer = unanswered(&server, &mut manager, &mut received, command, asks);
    let (event, took) = tokio::time::timeout(Duration::from_secs(600), answer)
        .await
        .expect("the window waits for ever");
    let ManageEvent::Info {
        result: Ok(details),
        ..
    } = event
    else {
        panic!("expected the details, got {event:?}");
    };
    assert_eq!(details.name, "Rats");
    assert_eq!(details.encrypted, None, "nobody said so");
    assert!(took < Duration::from_secs(15), "{took:?}");
}

/// The version an upgrade asks the server for is asked within a budget of its own:
/// it was asked with none, and a server that did not answer held the upgrade (in
/// the browser for ever).
#[tokio::test]
async fn an_upgrade_gives_up_on_a_server_that_does_not_say_which_version() {
    use crate::matrix::spaces::fake;

    let server = fake::Server::answering(
        serde_json::json!({}),
        Box::new(|request| {
            request
                .path
                .ends_with("/capabilities")
                .then_some(fake::Reply::Never)
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let asked = tokio::time::timeout(
        Duration::from_secs(5),
        suggested_version(&client, Duration::from_millis(300)),
    )
    .await
    .expect("the upgrade waited on");
    assert_eq!(
        asked,
        Err("Could not upgrade the room: the server did not answer in time".to_owned())
    );
}

/// The room list's notification levels come from what the store has. A room whose
/// encryption the sync has not told (`Unknown`) would have the server asked about it
/// by `latest_encryption_state`: in the session's loop, for every such room, every
/// time the list is made.
#[tokio::test]
async fn the_room_list_asks_the_server_nothing_for_a_notification_level() {
    let room = room_id!("!quiet:localhost");
    let server = Server {
        joined: vec![room.as_str()],
        ..Server::default()
    };
    let seen = server.seen.clone();
    let client = server.client().await;
    let settings = client.notification_settings().await;
    let room = client.get_room(room).unwrap();
    assert!(matches!(
        room.encryption_state(),
        matrix_sdk::EncryptionState::Unknown
    ));
    seen.lock().unwrap().clear();
    let level = notification_mode(&settings, &room).await;
    assert!(level.is_some());
    let asked = seen.lock().unwrap().clone();
    assert!(
        !asked.iter().any(|path| path.contains("m.room.encryption")),
        "{asked:?}"
    );
}

#[tokio::test]
async fn muting_a_room_has_the_room_list_made_again_at_once() {
    let room = room_id!("!loud:localhost");
    let client = Server {
        joined: vec![room.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let settings = client.notification_settings().await;
    let space_service = Arc::new(SpaceService::new(client.clone()).await);
    let relist = Arc::new(Notify::new());
    let (events, mut received) = crate::matrix::matrix_event_channel();
    let mut manager = Manager::new(
        client.clone(),
        events,
        crate::matrix::people::OwnRoomNames::default(),
        Arc::new(Notify::new()),
        Arc::new(watch::Sender::new(0)),
        LeftRooms::default(),
        settings.clone(),
        relist.clone(),
        space_service,
    );
    manager.handle(ManageCmd::SetNotify {
        room_id: room.to_string(),
        level: NotifyLevel::Mute,
    });
    match tokio::time::timeout(Duration::from_secs(10), received.recv()).await {
        Ok(Some(MatrixEvent::Manage(ManageEvent::Done { result, .. }))) => {
            assert_eq!(result, Ok(()));
        }
        other => panic!("expected the change to be done, got {other:?}"),
    }
    tokio::time::timeout(Duration::from_secs(1), relist.notified())
        .await
        .expect("the room list is made again");
    // And made again, it shows the room muted.
    let room = client.get_room(room).unwrap();
    assert_eq!(
        notification_mode(&settings, &room).await,
        Some(RoomNotificationMode::Mute)
    );
}

#[tokio::test]
async fn a_chat_left_here_is_not_taken_for_the_chat_with_that_person() {
    let chat = room_id!("!chat:localhost");
    let client = Server {
        joined: vec![chat.as_str()],
        direct: vec![chat.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let (left, door) = (LeftRooms::default(), Door::default());
    assert_eq!(
        direct_chat(&client, &left, &door, &DirectChats::default(), BOB, false).await,
        Ok(Some(chat.to_string()))
    );
    // Left, and looking joined still: there is no chat with Bob (and one would be
    // made, were it asked for).
    left.mark(chat);
    assert_eq!(
        direct_chat(&client, &left, &door, &DirectChats::default(), BOB, false).await,
        Ok(None)
    );
}

/// The server tells of a new chat before the other person is invited, and the members
/// fetched in that moment are taken for all: what is said there is for Bob too.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_message_in_a_new_chat_can_be_read_there() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::matrix::invite::tests as inviting;
    use crate::matrix::spaces::fake::Reply;

    let made = Arc::new(AtomicBool::new(false));
    let bob = inviting::keys_of(BOB, "BOBDEVICE").await;
    let (server, client, room) = inviting::alice_in(vec![inviting::encryption()], Some(bob), {
        let made = made.clone();
        move |request| {
            if request.path.ends_with("/createRoom") {
                made.store(true, Ordering::SeqCst);
                let room = serde_json::json!({ "room_id": inviting::ROOM });
                return Some(Reply::Json(room.to_string()));
            }
            (inviting::is_members(request) && made.load(Ordering::SeqCst)).then(|| {
                let people = [("@alice:localhost", "join"), (BOB, "invite")];
                Reply::Json(inviting::member_list(&people).to_string())
            })
        }
    })
    .await;
    // The room is there already, with Alice alone in it.
    room.sync_members().await.unwrap();
    assert!(room.are_members_synced());
    let (left, door) = (LeftRooms::default(), Door::default());
    assert_eq!(
        direct_chat(&client, &left, &door, &DirectChats::default(), BOB, true).await,
        Ok(Some(inviting::ROOM.to_owned()))
    );
    inviting::say(&room, "hello Bob").await;
    assert_eq!(inviting::count(&server, inviting::is_to_device), 1);
}

/// Accepting is one click. It stops only where there is something to say about the
/// person, and the popup's question gets the same answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_join_request_is_accepted_with_the_past_unless_the_identity_changed() {
    use crate::matrix::invite::tests as inviting;
    use crate::matrix::spaces::fake;

    for changed in [false, true] {
        let bobs = inviting::Bobs::new(2).await;
        let answering = bobs.clone();
        let (server, client, room) =
            inviting::alice_in(vec![inviting::encryption()], None, move |request| {
                answering.answer(request)
            })
            .await;
        let encryption = client.encryption();
        encryption.bootstrap_cross_signing(None).await.unwrap();
        inviting::say(&room, "before").await;
        inviting::meet_bob(&client).await;
        if changed {
            bobs.now_has(1);
        }
        let settings = client.notification_settings().await;
        let space_service = Arc::new(SpaceService::new(client.clone()).await);
        let (events, mut received) = crate::matrix::matrix_event_channel();
        let mut manager = Manager::new(
            client.clone(),
            events,
            crate::matrix::people::OwnRoomNames::default(),
            Arc::new(Notify::new()),
            Arc::new(watch::Sender::new(0)),
            LeftRooms::default(),
            settings.clone(),
            Arc::new(Notify::new()),
            space_service,
        );
        manager.handle(ManageCmd::CheckPerson {
            request: 7,
            room_id: inviting::ROOM.into(),
            user_id: inviting::BOB.into(),
        });
        let doubt = match next_manage(&mut received).await {
            ManageEvent::PersonChecked { request: 7, doubt } => doubt,
            other => panic!("expected the answer, got {other:?}"),
        };
        assert_eq!(matches!(doubt, Some(Doubt::Changed(_))), changed);
        manager.handle(ManageCmd::AcceptKnock {
            request: 8,
            room_id: inviting::ROOM.into(),
            user_id: inviting::BOB.into(),
            share: true,
            despite: None,
        });
        let result = match next_manage(&mut received).await {
            ManageEvent::Invited {
                request: 8,
                change: Change::AcceptKnock,
                result,
                ..
            } => result,
            other => panic!("expected the acceptance, got {other:?}"),
        };
        let sent = inviting::count(&server, inviting::is_to_device);
        if changed {
            assert_eq!(result.unwrap_err().doubt, doubt);
            assert_eq!(sent, 0);
        } else {
            assert_eq!(result, Ok(PastShared::Given));
            assert_eq!(sent, 1);
        }
        // And the room's details say beforehand that the past goes along.
        let details = head(&room, &Door::default(), &settings, None, None, &[]).await;
        assert!(details.newcomers_read_past);
        manager.stop();
    }
    // Not where the room shows newcomers only what comes after them.
    for (shown, reads) in [("joined", false), ("invited", false), ("shared", true)] {
        let history = serde_json::json!({ "history_visibility": shown });
        let state = vec![fake::state("m.room.history_visibility", "", history)];
        let (_server, client, room) = inviting::alice_in(state, None, |_| None).await;
        let settings = client.notification_settings().await;
        let details = head(&room, &Door::default(), &settings, None, None, &[]).await;
        assert_eq!(details.newcomers_read_past, reads, "{shown}");
    }
}

#[tokio::test]
async fn an_invitation_to_a_chat_left_before_is_the_chat_with_that_person() {
    let chat = room_id!("!asked:localhost");
    let client = Server {
        invited: vec![chat.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let (left, door) = (LeftRooms::default(), Door::default());
    left.mark(chat);
    assert_eq!(
        direct_chat(&client, &left, &door, &DirectChats::default(), BOB, false).await,
        Ok(Some(chat.to_string()))
    );
}

#[tokio::test]
async fn the_info_of_an_invitation_to_a_room_left_before_can_be_looked_at() {
    let (gone, asked) = (room_id!("!gone:localhost"), room_id!("!asked:localhost"));
    let client = Server {
        joined: vec![gone.as_str()],
        invited: vec![asked.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let settings = client.notification_settings().await;
    let space_service = Arc::new(SpaceService::new(client.clone()).await);
    let left = LeftRooms::default();
    left.mark(gone);
    left.mark(asked);
    let (events, mut received) = crate::matrix::matrix_event_channel();
    let mut manager = Manager::new(
        client,
        events,
        crate::matrix::people::OwnRoomNames::default(),
        Arc::new(Notify::new()),
        Arc::new(watch::Sender::new(0)),
        left,
        settings,
        Arc::new(Notify::new()),
        space_service,
    );
    let mut info = async |room: &RoomId| {
        manager.handle(ManageCmd::Info {
            room_id: room.to_string(),
        });
        match next_manage(&mut received).await {
            ManageEvent::Info { room_id, result } if room_id == room.as_str() => result,
            other => panic!("expected the info, got {other:?}"),
        }
    };
    // Left here, and looking joined still: there is nothing to show.
    assert_eq!(
        info(gone).await.err().as_deref(),
        Some("You are not in this room any more.")
    );
    // Invited since: that is news, and shown.
    assert!(info(asked).await.is_ok());
    manager.stop();
}

/// Whoever made a room may do everything in it by the defaults. Until its power levels are
/// here that is not taken for what holds: neither by the menu and the commands, nor in
/// what the two windows about a person are told.
#[tokio::test]
async fn what_may_be_done_is_not_known_before_the_power_levels_are_here() {
    use crate::matrix::spaces::fake;

    let bob = || {
        let content = serde_json::json!({ "membership": "join" });
        fake::state("m.room.member", "@bob:localhost", content)
    };
    let content = serde_json::json!({ "users": { fake::ME: 100 } });
    let levels = fake::state("m.room.power_levels", "", content);
    let server = fake::Server::answering(
        serde_json::json!({ "join": {
            "!new:localhost": fake::joined(false, vec![bob()]),
            "!known:localhost": fake::joined(false, vec![bob(), levels]),
        } }),
        Box::new(|request| {
            let body = r#"{"errcode":"M_UNKNOWN","error":"broken"}"#;
            let state = request.path.contains("/state/");
            state.then(|| fake::Reply::Status(400, body.to_owned()))
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
    for (id, known) in [("!new:localhost", false), ("!known:localhost", true)] {
        let room = client.get_room(&RoomId::parse(id).unwrap()).unwrap();
        let power = power_for_room(&room).await;
        assert_eq!(power.levels_known, known, "{id}");
        let own = client.user_id().map(|own| own.as_str());
        assert_eq!(power.can_kick_user(own, "@bob:localhost"), known, "{id}");

        let profile = crate::matrix::people::tests::profile_in(&client, "@bob:localhost", id).await;
        assert_eq!(profile.permissions_pending, !known, "{id}");
        let member = profile.room_member.member().expect("a member");
        assert_eq!(member.removable && member.role_editable, known, "{id}");
        assert_eq!(member.removable || member.bannable, known, "{id}");

        manager.handle(ManageCmd::Info { room_id: id.into() });
        let details = loop {
            match next_manage(&mut received).await {
                ManageEvent::Info { room_id, result } if room_id == id => {
                    break result.unwrap();
                }
                _ => {}
            }
        };
        assert_eq!(details.permissions_pending, !known, "{id}");
    }
    manager.stop();
}

const CHAT: &str = "!chat:localhost";

/// Gives `changes` of whether [`CHAT`] is a direct chat to the worker, all at once, and
/// says what came of each. Bob and Carol are in it, and Dave is invited.
async fn marked_direct(
    synced: Option<serde_json::Value>,
    now: crate::matrix::spaces::fake::Reply,
    changes: &[bool],
) -> (Vec<serde_json::Value>, Vec<Result<(), String>>) {
    use crate::matrix::own_lists::testing::Account;
    use crate::matrix::spaces::fake;

    let member = |user: &str, membership: &str| {
        let content = serde_json::json!({ "membership": membership });
        fake::state("m.room.member", user, content)
    };
    let more = vec![
        member("@bob:localhost", "join"),
        member("@carol:localhost", "join"),
        member("@dave:localhost", "invite"),
        member("@erin:localhost", "leave"),
    ];
    let rooms = serde_json::json!({ "join": { CHAT: fake::joined(false, more) } });
    let account = Account::new("m.direct", rooms, synced, now).await;
    let client = fake::client(&account.server).await;
    let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
    for &direct in changes {
        manager.handle(ManageCmd::SetDirect {
            room_id: CHAT.to_owned(),
            direct,
        });
    }
    let mut told = Vec::new();
    while told.len() < changes.len() {
        if let ManageEvent::Done { result, .. } = next_manage(&mut received).await {
            told.push(result);
        }
    }
    manager.stop();
    (account.sent(), told)
}

/// Another device has made a chat since the last sync, or no sync has brought the list yet,
/// as just after a login: what is on it stays.
#[tokio::test]
async fn marking_a_direct_chat_keeps_the_others() {
    use crate::matrix::spaces::fake::Reply;

    let now = serde_json::json!({
        "@bob:localhost": ["!old:localhost"], "@frank:localhost": ["!frank:localhost"],
    });
    let behind = serde_json::json!({ "@bob:localhost": ["!old:localhost"] });
    for synced in [None, Some(behind)] {
        let list = Reply::Json(now.to_string());
        let (sent, told) = marked_direct(synced.clone(), list, &[true]).await;
        assert_eq!(told, [Ok(())]);
        let expected = serde_json::json!({
            "@bob:localhost": ["!old:localhost", CHAT],
            "@carol:localhost": [CHAT],
            "@dave:localhost": [CHAT],
            "@frank:localhost": ["!frank:localhost"],
        });
        assert_eq!(sent, [expected], "after a sync with {synced:?}");
    }
    // And the other way round.
    let mut marked = now.clone();
    marked["@bob:localhost"] = serde_json::json!(["!old:localhost", CHAT]);
    marked["@erin:localhost"] = serde_json::json!([CHAT]);
    let list = Reply::Json(marked.to_string());
    let behind = serde_json::json!({ "@erin:localhost": [CHAT] });
    let (sent, told) = marked_direct(Some(behind), list, &[false]).await;
    assert_eq!(told, [Ok(())]);
    assert_eq!(sent, [now]);
}

#[tokio::test]
async fn the_list_of_direct_chats_is_left_alone_if_it_cannot_be_read() {
    for (answer, why) in crate::matrix::own_lists::testing::no_list() {
        let (sent, told) = marked_direct(None, answer, &[true]).await;
        let [Err(said)] = &*told else {
            panic!("{why}: {told:?}");
        };
        assert!(
            said.starts_with("Could not update the direct-chat setting: ") && said.contains(why),
            "{said}"
        );
        assert_eq!(sent, Vec::<serde_json::Value>::new(), "{why}");
    }
}

/// A direct chat is one with somebody: with nobody else there is nothing to put on the list.
#[tokio::test]
async fn a_room_with_nobody_else_in_it_cannot_be_marked_as_a_direct_chat() {
    use crate::matrix::own_lists::testing::{Account, none_there};
    use crate::matrix::spaces::fake;

    let left = serde_json::json!({ "membership": "leave" });
    let left = fake::state("m.room.member", "@bob:localhost", left);
    let alone = fake::joined(false, vec![left]);
    let rooms = serde_json::json!({ "join": { CHAT: alone } });
    let account = Account::new("m.direct", rooms, None, none_there()).await;
    let client = fake::client(&account.server).await;
    let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
    manager.handle(ManageCmd::SetDirect {
        room_id: CHAT.to_owned(),
        direct: true,
    });
    let event = next_manage(&mut received).await;
    let ManageEvent::Done { result, .. } = event else {
        panic!("no answer to the change");
    };
    assert_eq!(result, Err(ALONE.to_owned()));
    assert_eq!(account.sent(), Vec::<serde_json::Value>::new());
    manager.stop();
}

/// Bob was invited a moment ago, and Carol went, but no sync has told of it: the store's list
/// counts as whole, and has neither. If the server does not say who is in the room, or sends
/// what is no list, that of the store has to do.
#[tokio::test]
async fn a_chat_is_a_direct_one_with_whoever_is_in_it_by_the_server() {
    use std::sync::{Arc, Mutex};

    use crate::matrix::spaces::fake::{self, Reply};

    let member = |user: &str, membership: &str| {
        let content = serde_json::json!({ "membership": membership });
        fake::state("m.room.member", user, content)
    };
    let list = |people: &[(&str, &str)]| {
        let people = people.iter().map(|(user, membership)| {
            let mut event = member(user, membership);
            event["room_id"] = CHAT.into();
            event
        });
        let chunk: Vec<_> = people.collect();
        Reply::Json(serde_json::json!({ "chunk": chunk }).to_string())
    };
    let (bob, carol) = ("@bob:localhost", "@carol:localhost");
    let before = [(fake::ME, "join"), (carol, "join")];
    let now = [(fake::ME, "join"), (carol, "leave"), (bob, "invite")];
    let broken = r#"{"errcode":"M_UNKNOWN","error":"broken"}"#.to_owned();
    for (answer, with) in [
        (list(&now), bob),
        (Reply::Status(400, broken), carol),
        (list(&[(bob, "join")]), carol),
    ] {
        let members = Arc::new(Mutex::new(list(&before)));
        let says = members.clone();
        let server = fake::Server::answering(
            serde_json::json!({ "join": { CHAT: fake::joined(false, Vec::new()) } }),
            Box::new(move |request| {
                let asked = request.path.ends_with("/members");
                asked.then(|| says.lock().unwrap().clone())
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let room = client.get_room(CHAT.try_into().unwrap()).unwrap();
        room.sync_members().await.unwrap();
        assert!(room.are_members_synced());
        *members.lock().unwrap() = answer;

        let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
        manager.handle(ManageCmd::SetDirect {
            room_id: CHAT.to_owned(),
            direct: true,
        });
        let ManageEvent::Done { result, .. } = next_manage(&mut received).await else {
            panic!("no answer to the change");
        };
        assert_eq!(result, Ok(()));
        let requests = server.requests();
        let sent = requests.iter().filter(|request| request.method == "PUT");
        let sent: Vec<serde_json::Value> = sent
            .filter(|request| request.path.ends_with("/account_data/m.direct"))
            .map(|request| serde_json::from_str(&request.body).unwrap())
            .collect();
        assert_eq!(sent, [serde_json::json!({ with: [CHAT] })]);
        // The room's key goes on: its list did not count as missing in between.
        assert!(room.are_members_synced());
        manager.stop();
    }
}

/// Nothing was sent by then, so there is nothing that is not known.
#[tokio::test]
async fn a_direct_chat_is_not_marked_if_nobody_says_who_is_in_the_room() {
    use crate::matrix::spaces::fake;

    let members = |request: &fake::Request| request.path.ends_with("/members");
    let server = fake::Server::answering(
        serde_json::json!({ "join": { CHAT: fake::joined(false, Vec::new()) } }),
        Box::new(move |request| members(request).then_some(fake::Reply::Never)),
    )
    .await;
    let client = fake::waiting_client(&server).await;
    let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
    let command = ManageCmd::SetDirect {
        room_id: CHAT.to_owned(),
        direct: true,
    };
    let (event, took) = unanswered(&server, &mut manager, &mut received, command, members).await;
    assert_eq!(
        told(event),
        "Could not update the direct-chat setting: the server did not answer in time"
    );
    assert!(took < Duration::from_secs(62), "{took:?}");
    manager.stop();
}

/// How [`CHAT`], a direct chat with Bob, is there before it is left.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Before {
    In,
    Invited,
}

/// Has the worker leave [`CHAT`] on a server whose list of direct chats is `now`.
async fn left_a_direct_chat(
    before: Before,
    now: crate::matrix::spaces::fake::Reply,
) -> (
    crate::matrix::own_lists::testing::Account,
    Client,
    Result<(), String>,
) {
    use crate::matrix::own_lists::testing::{Account, invitations};
    use crate::matrix::spaces::fake;

    let rooms = match before {
        Before::In => serde_json::json!({ "join": { CHAT: fake::joined(false, Vec::new()) } }),
        Before::Invited => invitations(&[CHAT], true),
    };
    let account = Account::new("m.direct", rooms, Some(behind()), now).await;
    let patience = Some(Duration::from_secs(1));
    let (client, inside) = fake::own_client(&account.server, patience).await;
    let room = client.get_room(CHAT.try_into().unwrap()).unwrap();
    assert_eq!(room.direct_targets_length(), 1);
    let (manager, mut received) = commands(&client, &LeftRooms::default()).await;
    let mut manager = manager.with_crypto(inside);
    manager.handle(ManageCmd::Leave {
        room_id: CHAT.to_owned(),
    });
    let told = loop {
        if let ManageEvent::Left { result, .. } = next_manage(&mut received).await {
            break result;
        }
    };
    manager.stop();
    (account, client, told)
}

/// The direct chats that the last sync told of.
fn behind() -> serde_json::Value {
    serde_json::json!({ "@bob:localhost": [CHAT], "@carol:localhost": ["!carol:localhost"] })
}

/// Those that the server has by now: another device has made one with Dave.
fn with_dave() -> serde_json::Value {
    let mut now = behind();
    now["@dave:localhost"] = serde_json::json!(["!dave:localhost"]);
    now
}

fn asked(account: &crate::matrix::own_lists::testing::Account, what: &str) -> bool {
    let mut requests = account.server.requests().into_iter();
    requests.any(|request| request.method == "POST" && request.path.ends_with(what))
}

#[tokio::test]
async fn a_direct_chat_that_is_left_or_declined_goes_from_the_list_and_the_others_stay() {
    use crate::matrix::spaces::fake::Reply;

    for before in [Before::In, Before::Invited] {
        let now = Reply::Json(with_dave().to_string());
        let (account, _client, told) = left_a_direct_chat(before, now).await;
        assert_eq!(told, Ok(()), "{before:?}");
        let mut expected = with_dave();
        expected.as_object_mut().unwrap().remove("@bob:localhost");
        assert_eq!(account.sent(), [expected], "{before:?}");
        assert!(asked(&account, "/forget"), "{before:?}");
    }
}

#[tokio::test]
async fn a_direct_chat_that_is_left_leaves_a_list_alone_that_cannot_be_read() {
    for before in [Before::In, Before::Invited] {
        for odd in crate::matrix::own_lists::testing::unreadable() {
            let (account, _client, told) = left_a_direct_chat(before, odd).await;
            assert_eq!(told, Ok(()), "{before:?}");
            assert!(asked(&account, "/forget"), "{before:?}");
            assert_eq!(account.sent(), Vec::<serde_json::Value>::new());
        }
    }
}

/// The room is left and forgotten all the same, and nobody else goes from the list for it.
#[tokio::test]
async fn a_direct_chat_is_left_or_declined_and_forgotten_also_without_the_list() {
    use matrix_sdk_base::store::RoomLoadSettings;

    let mut answers = crate::matrix::own_lists::testing::no_answer();
    answers.push(crate::matrix::own_lists::testing::too_long());
    for before in [Before::In, Before::Invited] {
        for answer in answers.clone() {
            let (account, client, told) = left_a_direct_chat(before, answer).await;
            assert_eq!(told, Ok(()), "{before:?}");
            assert!(asked(&account, "/leave"), "{before:?}");
            assert!(asked(&account, "/forget"), "{before:?}");
            assert_eq!(account.sent(), Vec::<serde_json::Value>::new());
            let stored = client.state_store();
            let stored = stored.get_room_infos(&RoomLoadSettings::default()).await;
            assert_eq!(stored.unwrap().len(), 0, "{before:?}: rooms in the store");
        }
    }
}

const LEVELS: &str = "m.room.power_levels";

/// A server whose sync told of `synced` as the levels of `!room:localhost`, and which now
/// has `now`, as long as nobody sends others. What it has when it is asked is a moment on
/// its way.
async fn with_levels(
    synced: serde_json::Value,
    now: serde_json::Value,
) -> crate::matrix::spaces::fake::Server {
    use crate::matrix::spaces::fake;

    let now = std::sync::Mutex::new(now.to_string());
    let levels = fake::state(LEVELS, "", synced);
    fake::Server::answering(
        serde_json::json!({ "join": {
            "!room:localhost": fake::joined(false, vec![levels]),
        } }),
        Box::new(move |request| {
            if !request.path.contains("/state/m.room.power_levels") {
                return None;
            }
            let mut now = now.lock().unwrap();
            if request.method == "PUT" {
                now.clone_from(&request.body);
                return None;
            }
            Some(fake::Reply::Late(now.clone()))
        }),
    )
    .await
}

fn set_role(user_id: &str, level: i64) -> ManageCmd {
    ManageCmd::SetRole {
        request: 1,
        room_id: "!room:localhost".to_owned(),
        user_id: user_id.to_owned(),
        level,
    }
}

/// What came of a change to a role or to the permissions.
async fn answered(received: &mut crate::matrix::MatrixEventRx) -> Result<(), String> {
    loop {
        if let ManageEvent::StepDone { result, .. } | ManageEvent::Done { result, .. } =
            next_manage(received).await
        {
            return result;
        }
    }
}

/// The window was opened with `shown`, and saved with `change` made in it.
fn set_permissions(shown: RoomPermissions, change: impl FnOnce(&mut RoomPermissions)) -> ManageCmd {
    let mut edit = PermissionsEdit::of(shown);
    change(&mut edit.next);
    ManageCmd::SetPermissions {
        room_id: "!room:localhost".to_owned(),
        edit,
    }
}

/// Somebody else has changed the levels since the last sync: that stays, and so does what
/// this client knows nothing of.
#[tokio::test]
async fn a_role_is_changed_in_what_the_server_has_and_nothing_else_is() {
    use crate::matrix::spaces::fake;

    let synced = serde_json::json!({ "users": { fake::ME: 100, "@bob:localhost": 100 } });
    let now = serde_json::json!({
        "users": { fake::ME: 100, "@carol:localhost": 75, "@dave:localhost": "50" },
        "users_default": 10,
        "ban": 60,
        "events": { "m.room.name": 80 },
        "notifications": { "room": 50, "org.example.all": 90 },
        "org.example.kept": { "a": [1] },
    });
    let server = with_levels(synced, now.clone()).await;
    let client = fake::client(&server).await;
    let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;

    manager.handle(set_role("@erin:localhost", 50));
    assert_eq!(answered(&mut received).await, Ok(()));
    let mut expected = now.clone();
    expected["users"]["@erin:localhost"] = 50.into();
    let sent = server.sent_state("!room:localhost");
    assert_eq!(sent, [(LEVELS.to_owned(), String::new(), expected)]);

    // The level that everybody has needs no entry.
    manager.handle(set_role("@erin:localhost", 10));
    assert_eq!(answered(&mut received).await, Ok(()));
    let sent = server.sent_state("!room:localhost");
    assert_eq!(sent.last().unwrap().2, now);
    manager.stop();
}

/// Another admin has changed one of them, and somebody's role, since the window was opened.
#[tokio::test]
async fn only_the_permissions_that_were_changed_are_changed_in_what_the_server_has() {
    use crate::matrix::spaces::fake;

    let synced = serde_json::json!({ "users": { fake::ME: 100, "@bob:localhost": 100 } });
    let now = serde_json::json!({
        "users": { fake::ME: 100, "@carol:localhost": 75, "@dave:localhost": "50" },
        "users_default": 10,
        "ban": 75,
        "redact": 25,
        "events": { "m.room.message": 20, "m.room.name": 80 },
        "org.example.kept": { "a": [1] },
    });
    let server = with_levels(synced, now.clone()).await;
    let client = fake::client(&server).await;
    let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
    let opened = RoomPermissions::default();

    manager.handle(set_permissions(opened, |permissions| {
        permissions.invite = 50;
        // One that the other admin changed as well.
        permissions.redact = 100;
    }));
    assert_eq!(answered(&mut received).await, Ok(()));
    let mut expected = now;
    expected["invite"] = 50.into();
    expected["redact"] = 100.into();
    let sent = server.sent_state("!room:localhost");
    assert_eq!(sent, [(LEVELS.to_owned(), String::new(), expected.clone())]);

    // Nothing is left to do for one that has the value already.
    manager.handle(set_permissions(opened, |permissions| permissions.ban = 75));
    assert_eq!(answered(&mut received).await, Ok(()));
    assert_eq!(server.sent_state("!room:localhost").len(), 1);

    // The level for messages is the one that everything sent has, and no longer their own.
    manager.handle(set_permissions(opened, |permissions| {
        permissions.send_messages = 50;
    }));
    assert_eq!(answered(&mut received).await, Ok(()));
    expected["events_default"] = 50.into();
    expected["events"] = serde_json::json!({ "m.room.name": 80 });
    let sent = server.sent_state("!room:localhost");
    assert_eq!(sent.last().unwrap().2, expected);
    manager.stop();
}

#[tokio::test]
async fn roles_and_permissions_changed_at_once_in_a_room_all_hold() {
    use crate::matrix::spaces::fake;

    let levels = serde_json::json!({ "users": { fake::ME: 100 } });
    let server = with_levels(levels.clone(), levels).await;
    let client = fake::client(&server).await;
    let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
    for (who, level) in [("@bob:localhost", 50), ("@carol:localhost", 75)] {
        manager.handle(set_role(who, level));
    }
    let opened = RoomPermissions::default();
    manager.handle(set_permissions(opened, |permissions| permissions.kick = 75));
    for _ in 0..3 {
        assert_eq!(answered(&mut received).await, Ok(()));
    }
    let sent = server.sent_state("!room:localhost");
    let expected = serde_json::json!({
        fake::ME: 100, "@bob:localhost": 50, "@carol:localhost": 75,
    });
    let last = &sent.last().unwrap().2;
    assert_eq!(last["users"], expected);
    assert_eq!(last["kick"], 75);
    manager.stop();
}

#[tokio::test]
async fn a_room_left_here_is_joined_for_real() {
    let room = room_id!("!again:localhost");
    let server = Server {
        joined: vec![room.as_str()],
        ..Server::default()
    };
    let seen = server.seen.clone();
    let client = server.client().await;
    let asked_to_join = || {
        seen.lock()
            .unwrap()
            .iter()
            .any(|path| path.contains("/join/"))
    };
    let left = LeftRooms::default();
    // In it: simply shown.
    assert_eq!(
        join(&client, &left, &DirectChats::default(), room.as_str(), &[]).await,
        Ok(room.to_string())
    );
    assert!(!asked_to_join());
    // Left here, though it looks joined: the server is asked.
    left.mark(room);
    assert_eq!(
        join(&client, &left, &DirectChats::default(), room.as_str(), &[]).await,
        Ok(room.to_string())
    );
    assert!(asked_to_join());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_info_of_a_room_we_are_no_longer_in_is_told_so() {
    use super::super::spaces::fake;
    let server = fake::Server::start(serde_json::json!({ "leave": {
        "!gone:localhost": fake::left(true),
    } }))
    .await;
    let client = fake::client(&server).await;
    let settings = client.notification_settings().await;
    let space_service = Arc::new(SpaceService::new(client.clone()).await);
    let (events, mut received) = crate::matrix::matrix_event_channel();
    let (_refresh, changes) = watch::channel(0u64);
    tokio::time::timeout(
        Duration::from_secs(10),
        watch(
            client,
            "!gone:localhost".into(),
            events,
            changes,
            Default::default(),
            settings,
            LeftRooms::default(),
            space_service,
            Door::default(),
        ),
    )
    .await
    .expect("the watch went on");
    assert!(matches!(
        received.try_recv(),
        Ok(MatrixEvent::Manage(ManageEvent::Gone { room_id })) if room_id == "!gone:localhost"
    ));
}

/// A room just joined that no sync has brought since. Joined from an invitation
/// the sync brought, the stored list (the invitation's) and the counts disagree and
/// the server is asked. Joined without one (the sync had not told of the invitation
/// yet, or the room was joined by its address), the counts say that nobody is in it
/// and no member of it is stored, which agree, yet we are in it: the server is asked
/// too, rather than an empty room shown until a sync brings the room.
#[tokio::test(flavor = "multi_thread")]
async fn the_info_of_a_room_just_joined_asks_the_server_for_its_members() {
    use super::super::spaces::fake;
    const ASKED: &str = "!asked:localhost";
    const NEW: &str = "!new:localhost";
    // What the server says of the room: Bob and us, joined.
    fn members(room: &str) -> String {
        let member = |user: &str| {
            serde_json::json!({
                "type": "m.room.member",
                "state_key": user,
                "sender": user,
                "event_id": format!("$join{}{}", room.len(), user.len()),
                "origin_server_ts": 1,
                "room_id": room,
                "content": { "membership": "join" },
            })
        };
        serde_json::json!({ "chunk": [member("@bob:localhost"), member(fake::ME)] }).to_string()
    }
    let server = fake::Server::answering(
        serde_json::json!({ "invite": { ASKED: fake::invited(false) } }),
        Box::new(move |request| {
            let room = [ASKED, NEW]
                .into_iter()
                .find(|room| request.path.contains(room))?;
            if request.method == "POST" && request.path.contains("/join") {
                Some(fake::Reply::Json(
                    serde_json::json!({ "room_id": room }).to_string(),
                ))
            } else if request.path.ends_with("/members") {
                Some(fake::Reply::Json(members(room)))
            } else {
                None
            }
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let settings = client.notification_settings().await;
    let space_service = Arc::new(SpaceService::new(client.clone()).await);
    for room_id in [ASKED, NEW] {
        // Joined as `ManageCmd::Join` joins, and no sync since.
        assert_eq!(
            join(
                &client,
                &LeftRooms::default(),
                &DirectChats::default(),
                room_id,
                &[]
            )
            .await,
            Ok(room_id.to_owned())
        );
        let room = client
            .get_room(<&RoomId>::try_from(room_id).unwrap())
            .unwrap();
        assert_eq!(room.state(), RoomState::Joined);
        assert_eq!(
            (room.joined_members_count(), room.invited_members_count()),
            (0, 0)
        );
        let (events, mut received) = crate::matrix::matrix_event_channel();
        let (_refresh, changes) = watch::channel(0u64);
        let watcher = tokio::spawn(watch(
            client.clone(),
            room_id.into(),
            events,
            changes,
            Default::default(),
            settings.clone(),
            LeftRooms::default(),
            space_service.clone(),
            Door::default(),
        ));
        let details = tokio::time::timeout(
            Duration::from_secs(10),
            info(&mut received, room_id, |d| {
                !d.members_loading && d.joined == 2
            }),
        )
        .await
        .expect("the members of the room were not asked for");
        watcher.abort();
        assert_eq!((details.joined, details.invited), (2, 0));
        assert_eq!(details.members.len(), 2);
        assert!(details.members.iter().any(|m| m.own && !m.invited));
        let asked = format!("/rooms/{room_id}/members");
        assert!(
            server
                .requests()
                .iter()
                .any(|request| request.path.ends_with(&asked))
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_info_of_a_room_left_here_that_looks_joined_is_told_it_is_gone() {
    use super::super::spaces::fake;
    let server = fake::Server::start(serde_json::json!({ "join": {
        "!gone:localhost": fake::joined(true, vec![]),
    } }))
    .await;
    let client = fake::client(&server).await;
    let settings = client.notification_settings().await;
    let space_service = Arc::new(SpaceService::new(client.clone()).await);
    let (events, mut received) = crate::matrix::matrix_event_channel();
    let (_refresh, changes) = watch::channel(0u64);
    let left = LeftRooms::default();
    left.mark(room_id!("!gone:localhost"));
    tokio::time::timeout(
        Duration::from_secs(10),
        watch(
            client,
            "!gone:localhost".into(),
            events,
            changes,
            Default::default(),
            settings,
            left,
            space_service,
            Door::default(),
        ),
    )
    .await
    .expect("the watch went on");
    assert!(matches!(
        received.try_recv(),
        Ok(MatrixEvent::Manage(ManageEvent::Gone { room_id })) if room_id == "!gone:localhost"
    ));
}

#[test]
fn roles_come_from_power_levels() {
    assert_eq!(role(UserPowerLevel::Infinite), MemberRole::Owner);
    assert_eq!(role(UserPowerLevel::Int(100.into())), MemberRole::Admin);
    assert_eq!(role(UserPowerLevel::Int(50.into())), MemberRole::Moderator);
    assert_eq!(role(UserPowerLevel::Int(49.into())), MemberRole::User);
    assert_eq!(role(UserPowerLevel::Int((-1).into())), MemberRole::User);
    assert!(MemberRole::Owner > MemberRole::Admin && MemberRole::Admin > MemberRole::User);
}

#[test]
fn debug_output_names_nobody() {
    let command = ManageCmd::Create {
        request: 0,
        name: "Secret plans".into(),
        topic: Some("the heist".into()),
        alias: None,
        encrypted: true,
    };
    let text = format!("{command:?}");
    assert!(!text.contains("Secret") && !text.contains("heist"));
    let command = ManageCmd::Invite {
        request: 7,
        room_id: "!r:example.org".into(),
        user_id: "@bob:example.org".into(),
        share: true,
        despite: None,
    };
    assert!(!format!("{command:?}").contains("bob"));
    // Not even which room; tests can still ask for that.
    assert_eq!(format!("{command:?}"), "Invite(share: true)");
    assert_eq!(command.describe(), "Invite(!r:example.org, share: true)");
    // Nor which identity somebody has: only that there was something to say about it.
    let changed = || Doubt::Changed(super::super::IdentityKey::for_test("bobs secret key"));
    let command = ManageCmd::Invite {
        request: 7,
        room_id: "!r:example.org".into(),
        user_id: "@bob:example.org".into(),
        share: true,
        despite: Some(changed()),
    };
    assert_eq!(
        format!("{command:?}"),
        "Invite(share: true, despite: Changed(IdentityKey))"
    );
    let command = ManageCmd::CheckPerson {
        request: 3,
        room_id: "!secret:example.org".into(),
        user_id: "@bob:example.org".into(),
    };
    assert_eq!(format!("{command:?}"), "CheckPerson(request 3)");
    let event = ManageEvent::PersonChecked {
        request: 3,
        doubt: Some(changed()),
    };
    assert_eq!(
        format!("{event:?}"),
        "PersonChecked(request 3, Some(Changed(IdentityKey)))"
    );
    let command = ManageCmd::PastMessages {
        request: 2,
        room_id: "!secret:example.org".into(),
    };
    assert_eq!(format!("{command:?}"), "PastMessages(request 2)");
    // Who was invited where, and what the server said, stay out as well.
    let event = ManageEvent::Invited {
        request: 7,
        room_id: "!secret:example.org".into(),
        user_id: "@bob:example.org".into(),
        change: Change::Invite,
        result: Err(InviteFailed {
            text: "Not invited. bob is secret".into(),
            look: false,
            sharing: true,
            doubt: Some(changed()),
            to_be_read: true,
        }),
    };
    assert_eq!(
        format!("{event:?}"),
        "Invited(Invite, Err(InviteFailed(sharing: true, Changed(IdentityKey))))"
    );
    let command = ManageCmd::Join {
        request: 0,
        target: "#secret:example.org".into(),
        via: Vec::new(),
    };
    assert!(!format!("{command:?}").contains("secret"));
    let command = ManageCmd::AcceptKnock {
        request: 3,
        room_id: "!r:example.org".into(),
        user_id: "@bob:example.org".into(),
        share: true,
        despite: Some(changed()),
    };
    assert_eq!(
        format!("{command:?}"),
        "AcceptKnock(share: true, despite: Changed(IdentityKey))"
    );
    let command = ManageCmd::DeclineKnock {
        request: 1,
        room_id: "!r:example.org".into(),
        user_id: "@bob:example.org".into(),
    };
    assert!(!format!("{command:?}").contains("bob"));
    let command = ManageCmd::BanKnock {
        request: 1,
        room_id: "!r:example.org".into(),
        user_id: "@bob:example.org".into(),
        reason: Some("secret reason".into()),
    };
    let text = format!("{command:?}");
    assert!(!text.contains("bob") && !text.contains("secret"));
    let req = RoomKnockRequest {
        user_id: "@bob:example.org".into(),
        name: "Secret Bob".into(),
        reason: Some("the heist".into()),
        acceptable: true,
        declinable: true,
        bannable: false,
    };
    let text = format!("{req:?}");
    assert!(!text.contains("bob") && !text.contains("Secret") && !text.contains("heist"));
    let details = RoomDetails {
        name: "Secret plans".into(),
        topic: "the heist".into(),
        knock_requests: vec![req],
        ..RoomDetails::default()
    };
    let event = ManageEvent::Info {
        room_id: "!r:example.org".into(),
        result: Ok(Box::new(details)),
    };
    let text = format!("{event:?}");
    assert!(!text.contains("Secret") && !text.contains("heist"));
    let event = ManageEvent::Opened {
        request: 1,
        result: Err("Could not join #secret:example.org".into()),
    };
    assert!(!format!("{event:?}").contains("secret"));
    // Following a tombstone and upgrading: which request, never which room.
    let command = ManageCmd::FollowTombstone {
        request: 3,
        room_id: "!secret:example.org".into(),
    };
    assert_eq!(format!("{command:?}"), "FollowTombstone(request 3)");
    assert_eq!(
        command.describe(),
        "FollowTombstone(request 3, !secret:example.org)"
    );
    let command = ManageCmd::Upgrade {
        request: 4,
        room_id: "!secret:example.org".into(),
    };
    assert_eq!(format!("{command:?}"), "Upgrade(request 4)");
    let details = RoomDetails {
        tombstoned: true,
        version: Some("secret-version".into()),
        ..RoomDetails::default()
    };
    assert!(!format!("{details:?}").contains("secret"));
}

pub(super) async fn next_manage(events: &mut crate::matrix::MatrixEventRx) -> ManageEvent {
    let wait = async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Manage(event) => return event,
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(60), wait)
        .await
        .expect("timed out waiting for the answer")
}

async fn opened(events: &mut crate::matrix::MatrixEventRx) -> Result<String, String> {
    loop {
        if let ManageEvent::Opened { result, .. } = next_manage(events).await {
            return result;
        }
    }
}

/// The answer to a request for a direct chat that was not to be made: the room
/// of the chat there is, or `None`.
async fn looked_for_chat(events: &mut crate::matrix::MatrixEventRx, wanted: u64) -> Option<String> {
    loop {
        match next_manage(events).await {
            ManageEvent::NoDirectChat { request, .. } if request == wanted => return None,
            ManageEvent::Opened { request, result } if request == wanted => {
                return Some(result.unwrap());
            }
            _ => {}
        }
    }
}

async fn left(events: &mut crate::matrix::MatrixEventRx, wanted: &str) {
    loop {
        if let ManageEvent::Left {
            room_id, result, ..
        } = next_manage(events).await
            && room_id == wanted
        {
            result.unwrap();
            return;
        }
    }
}

async fn done(events: &mut crate::matrix::MatrixEventRx, wanted: Change) {
    loop {
        match next_manage(events).await {
            ManageEvent::Done { change, result, .. }
            | ManageEvent::StepDone { change, result, .. }
                if change == wanted =>
            {
                return result.unwrap();
            }
            ManageEvent::Invited { change, result, .. } if change == wanted => {
                result.unwrap();
                return;
            }
            _ => {}
        }
    }
}

/// Details of `room_id`, once they satisfy `ready`.
async fn info(
    events: &mut crate::matrix::MatrixEventRx,
    room_id: &str,
    ready: impl Fn(&RoomDetails) -> bool,
) -> RoomDetails {
    loop {
        if let ManageEvent::Info {
            room_id: about,
            result,
        } = next_manage(events).await
            && about == room_id
        {
            let details = result.unwrap();
            if ready(&details) {
                return *details;
            }
        }
    }
}

/// The whole life of a room against a local homeserver: create, invite bob, bob
/// joins, he shows up with the right role, rename, favourite, notifications, a
/// direct chat (reused the second time), joining by address, readable errors,
/// removing bob, then leave and forget.
/// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_room_from_creation_to_forgetting() {
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let root = std::env::temp_dir().join(format!("matrix-rat-manage-{}", std::process::id()));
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
    let manage = |command: ManageCmd| handle.send(MatrixCmd::Manage(command));
    let own = loop {
        match events.recv().await.expect("worker stopped") {
            MatrixEvent::LoggedIn { user_id } => break user_id,
            MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
            _ => {}
        }
    };

    let bob = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    bob.matrix_auth()
        .login_username("bob", "bobpass")
        .initial_device_display_name("matrix-rat manage test")
        .send()
        .await
        .unwrap();
    let bob_id = bob.user_id().unwrap().to_string();

    // Readable errors: a room that does not exist, a user id that is our own.
    let server = own.split_once(':').unwrap().1.to_owned();
    manage(ManageCmd::Join {
        request: 0,
        target: format!("#matrix-rat-no-such-room-{}:{server}", std::process::id()),
        via: Vec::new(),
    });
    let err = opened(&mut events).await.unwrap_err();
    assert!(err.starts_with("Could not join: not found"), "{err}");
    manage(ManageCmd::DirectChat {
        request: 0,
        create: true,
        user_id: own.clone(),
    });
    assert!(opened(&mut events).await.unwrap_err().contains("your own"));

    // A private room: encrypted, and we are its admin (or owner).
    let tag = std::process::id();
    manage(ManageCmd::Create {
        request: 0,
        name: format!("matrix-rat manage test {tag}"),
        topic: Some("made by a test\u{1b}[31m".into()),
        alias: None,
        encrypted: true,
    });
    let room_id = opened(&mut events).await.unwrap();
    manage(ManageCmd::Info {
        room_id: room_id.clone(),
    });
    // The first answers may come before the sync has brought the room's state, and
    // that comes in pieces: the name can be there before the topic.
    let details = info(&mut events, &room_id, |d| {
        d.name.contains("manage test")
            && !d.topic.is_empty()
            && d.encrypted == Some(true)
            && d.members.len() == 1
            && d.can_invite
            && d.can_rename
            && d.can_set_topic
    })
    .await;
    assert_eq!(details.name, format!("matrix-rat manage test {tag}"));
    // What the server stored is shown without its escape character.
    assert_eq!(details.topic, "made by a test[31m");
    assert_eq!(details.encrypted, Some(true));
    assert!(!details.direct);
    assert!(details.can_rename && details.can_set_topic && details.can_invite);
    let me = &details.members[0];
    assert!(me.own && !me.removable && me.user_id == own);
    assert!(me.role >= MemberRole::Admin, "{:?}", me.role);

    // Invite bob: he is listed as invited, after us.
    manage(ManageCmd::Invite {
        request: 1,
        room_id: room_id.clone(),
        user_id: bob_id.clone(),
        share: true,
        despite: None,
    });
    done(&mut events, Change::Invite).await;
    let details = info(&mut events, &room_id, |d| d.members.len() == 2).await;
    let listed = &details.members[1];
    assert!(listed.user_id == bob_id && listed.invited && listed.removable);
    assert_eq!(listed.role, MemberRole::User);
    assert_eq!((details.joined, details.invited), (1, 1));

    // Bob joins with a plain client: joined now, still an ordinary member.
    bob.sync_once(SyncSettings::default()).await.unwrap();
    bob.join_room_by_id(<&RoomId>::try_from(room_id.as_str()).unwrap())
        .await
        .unwrap();
    let details = info(&mut events, &room_id, |d| {
        d.members.len() == 2 && d.members.iter().all(|m| !m.invited)
    })
    .await;
    assert_eq!((details.joined, details.invited), (2, 0));
    assert_eq!(details.members[1].role, MemberRole::User);
    assert!(details.members[0].own);

    // Name, topic, favourite, notifications.
    manage(ManageCmd::SetName {
        room_id: room_id.clone(),
        name: format!("matrix-rat renamed {tag}"),
    });
    done(&mut events, Change::Name).await;
    manage(ManageCmd::SetTopic {
        room_id: room_id.clone(),
        topic: "a new topic".into(),
    });
    done(&mut events, Change::Topic).await;
    manage(ManageCmd::SetFavourite {
        room_id: room_id.clone(),
        on: true,
    });
    done(&mut events, Change::Favourite(true)).await;
    manage(ManageCmd::SetNotify {
        room_id: room_id.clone(),
        level: NotifyLevel::Mute,
    });
    done(&mut events, Change::Notify).await;
    manage(ManageCmd::Info {
        room_id: room_id.clone(),
    });
    let details = info(&mut events, &room_id, |d| {
        // Shown when the test fails: which of the changes did not arrive.
        eprintln!(
            "details: favourite={} topic={} name={} notify={:?} loading={} members={}",
            d.favourite,
            d.topic == "a new topic",
            d.name.contains("renamed"),
            d.notify,
            d.members_loading,
            d.members.len()
        );
        d.favourite
            && d.topic == "a new topic"
            && d.name.contains("renamed")
            && d.notify == Some(NotifyLevel::Mute)
            && !d.members_loading
    })
    .await;
    assert_eq!(details.members.len(), 2);
    manage(ManageCmd::SetNotify {
        room_id: room_id.clone(),
        level: NotifyLevel::Mentions,
    });
    done(&mut events, Change::Notify).await;
    manage(ManageCmd::Info {
        room_id: room_id.clone(),
    });
    info(&mut events, &room_id, |d| {
        d.notify == Some(NotifyLevel::Mentions)
    })
    .await;

    // Joining a room we are in already just shows it.
    manage(ManageCmd::Join {
        request: 0,
        target: room_id.clone(),
        via: Vec::new(),
    });
    assert_eq!(opened(&mut events).await.unwrap(), room_id);

    // Looking for a chat makes none: nothing with a stranger, and with bob only
    // what earlier runs may have left behind (invitations of his are declined
    // here, so that the rest starts from nothing).
    manage(ManageCmd::DirectChat {
        request: 41,
        create: false,
        user_id: format!("@matrix-rat-nobody-{tag}:{server}"),
    });
    assert!(looked_for_chat(&mut events, 41).await.is_none());
    for _ in 0..20 {
        manage(ManageCmd::DirectChat {
            request: 42,
            create: false,
            user_id: bob_id.clone(),
        });
        let Some(stale) = looked_for_chat(&mut events, 42).await else {
            break;
        };
        manage(ManageCmd::Leave {
            room_id: stale.clone(),
        });
        left(&mut events, &stale).await;
    }
    // Bob invites us to a chat: that is the chat with him, not a reason for a
    // second one. It is found without being asked to make anything.
    let own_id = UserId::parse(&own).unwrap();
    let from_bob = bob.create_dm(&own_id).await.unwrap();
    let wait = async {
        loop {
            manage(ManageCmd::DirectChat {
                request: 43,
                create: false,
                user_id: bob_id.clone(),
            });
            if let Some(found) = looked_for_chat(&mut events, 43).await {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    let found = tokio::time::timeout(Duration::from_secs(30), wait)
        .await
        .expect("the invitation from bob was not found");
    assert_eq!(found, from_bob.room_id().as_str());
    // Declined; then there is no chat again.
    manage(ManageCmd::Leave {
        room_id: found.clone(),
    });
    left(&mut events, &found).await;
    let _ = from_bob.leave().await;
    let _ = from_bob.forget().await;
    manage(ManageCmd::DirectChat {
        request: 44,
        create: false,
        user_id: bob_id.clone(),
    });
    assert!(looked_for_chat(&mut events, 44).await.is_none());

    // A direct chat with bob: created once (encrypted, direct), reused afterwards.
    manage(ManageCmd::DirectChat {
        request: 0,
        create: true,
        user_id: bob_id.clone(),
    });
    let chat = opened(&mut events).await.unwrap();
    assert_ne!(chat, room_id);
    manage(ManageCmd::Info {
        room_id: chat.clone(),
    });
    // (The state comes in pieces: that it is direct can be known before that it is
    // encrypted.)
    let details = info(&mut events, &chat, |d| d.direct && d.encrypted.is_some()).await;
    assert_eq!(details.encrypted, Some(true));
    manage(ManageCmd::DirectChat {
        request: 45,
        create: false,
        user_id: bob_id.clone(),
    });
    assert_eq!(looked_for_chat(&mut events, 45).await, Some(chat.clone()));

    // A public room is found and joined by its address.
    let alias = format!("matrix-rat-manage-{tag}");
    manage(ManageCmd::Create {
        request: 0,
        name: format!("matrix-rat public test {tag}"),
        topic: None,
        alias: Some(alias.clone()),
        encrypted: false,
    });
    let public = opened(&mut events).await.unwrap();
    bob.join_room_by_id_or_alias(
        <&RoomOrAliasId>::try_from(format!("#{alias}:{server}").as_str()).unwrap(),
        &[],
    )
    .await
    .unwrap();
    manage(ManageCmd::Info {
        room_id: public.clone(),
    });
    // `server_members` can report both members before Sliding Sync delivers
    // the room's alias state event, so wait for synced state too.
    let details = info(&mut events, &public, |d| d.joined == 2 && d.alias.is_some()).await;
    assert_eq!(details.alias, Some(format!("#{alias}:{server}")));
    assert_eq!(details.encrypted, Some(false));
    // The address is taken now.
    manage(ManageCmd::Create {
        request: 0,
        name: "matrix-rat duplicate".into(),
        topic: None,
        alias: Some(alias.clone()),
        encrypted: false,
    });
    let err = opened(&mut events).await.unwrap_err();
    assert!(err.contains("already taken"), "{err}");

    // Remove bob from the first room.
    manage(ManageCmd::Info {
        room_id: room_id.clone(),
    });
    manage(ManageCmd::Kick {
        request: 1,
        room_id: room_id.clone(),
        user_id: bob_id.clone(),
        reason: None,
    });
    done(&mut events, Change::Kick).await;
    let details = info(&mut events, &room_id, |d| d.members.len() == 1).await;
    assert!(details.members[0].own);

    // Leave and forget all three; they are gone from the client afterwards.
    manage(ManageCmd::StopInfo);
    for id in [&room_id, &chat, &public] {
        manage(ManageCmd::Leave {
            room_id: id.clone(),
        });
        loop {
            if let ManageEvent::Left {
                room_id, result, ..
            } = next_manage(&mut events).await
            {
                assert_eq!(&room_id, id);
                result.unwrap();
                break;
            }
        }
    }
    // Forgotten rooms cannot be looked at any more.
    manage(ManageCmd::Info {
        room_id: room_id.clone(),
    });
    // (An answer from before the leaving may still be on its way, and the client
    // may know the room for a moment longer: what counts is that the looking
    // fails in the end.)
    let mut asked_again = 0;
    loop {
        if let ManageEvent::Info {
            room_id: about,
            result,
        } = next_manage(&mut events).await
            && about == room_id
        {
            if result.is_err() {
                break;
            }
            assert!(asked_again < 2, "a forgotten room can still be looked at");
            asked_again += 1;
            tokio::time::sleep(Duration::from_secs(2)).await;
            manage(ManageCmd::Info {
                room_id: room_id.clone(),
            });
        }
    }

    // Bob tidies up too.
    bob.sync_once(SyncSettings::default()).await.unwrap();
    for id in [&room_id, &chat, &public] {
        if let Some(room) = bob.get_room(<&RoomId>::try_from(id.as_str()).unwrap()) {
            let _ = room.leave().await;
            let _ = room.forget().await;
        }
    }
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = bob.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}

fn entry(name: &str, invited: bool) -> Entry {
    Entry {
        user: UserId::parse(format!("@{}:example.org", name.to_lowercase())).unwrap(),
        name: name.to_owned(),
        display_name: Some(name.to_owned()),
        status: if invited {
            EntryStatus::Invited
        } else {
            EntryStatus::Joined
        },
    }
}

#[test]
fn the_member_list_is_only_asked_for_when_it_helps() {
    let minute = Some(Duration::from_secs(1));
    // As long as the room says: nothing to do, whatever happened before.
    assert_eq!(plan(true, (5, 1), Some((5, 1)), minute), Plan::Fine);
    // Behind: ask, at once in a small room, also right after having asked.
    assert_eq!(plan(false, (5, 1), None, None), Plan::Ask);
    assert_eq!(plan(false, (5, 1), None, minute), Plan::Ask);
    // Asking did not help for these counts: not again until they change.
    assert_eq!(plan(false, (5, 1), Some((5, 1)), None), Plan::GaveUp);
    assert_eq!(plan(false, (6, 1), Some((5, 1)), None), Plan::Ask);
    // A large room: the first time at once, then spaced out, with the rest of
    // the wait handed back so that the look is not forgotten.
    assert_eq!(plan(false, (LARGE_ROOM + 1, 0), None, None), Plan::Ask);
    assert_eq!(
        plan(
            false,
            (LARGE_ROOM + 1, 0),
            None,
            Some(Duration::from_secs(20))
        ),
        Plan::Wait(LARGE_ROOM_REFETCH - Duration::from_secs(20))
    );
    assert_eq!(
        plan(false, (LARGE_ROOM + 1, 0), None, Some(LARGE_ROOM_REFETCH)),
        Plan::Ask
    );
    // Too many to list: never asked for.
    assert_eq!(plan(false, (MAX_MEMBERS, 1), None, None), Plan::TooLarge);
    assert_eq!(plan(false, (MAX_MEMBERS, 0), None, None), Plan::Ask);
}

#[test]
fn lists_are_compared_with_the_rooms_counts() {
    let mut banned = entry("d", false);
    banned.status = EntryStatus::Banned;
    let entries = [
        entry("a", false),
        entry("b", false),
        entry("c", true),
        banned,
    ];
    assert!(entries_agree(&entries, (2, 1)));
    assert!(!entries_agree(&entries, (3, 0)));
    assert!(!entries_agree(&entries, (2, 0)));
    assert!(entries_agree(&[], (0, 0)));
}

#[test]
fn refresh_signal_only_wakes_the_watched_room() {
    let refresh = Refresh::new();
    let mut rx = refresh.watch("!watched:example.org");
    assert!(!rx.has_changed().unwrap());

    bump_refresh(&refresh, "!other:example.org");
    assert!(!rx.has_changed().unwrap());

    bump_refresh(&refresh, "!watched:example.org");
    assert!(rx.has_changed().unwrap());
    let _ = rx.borrow_and_update();

    refresh.clear();
    bump_refresh(&refresh, "!watched:example.org");
    assert!(!rx.has_changed().unwrap());
}

#[test]
fn complete_member_list_overrides_stale_summary_counts() {
    let own = UserId::parse("@me:example.org").unwrap();
    let mut banned = entry("mallory", false);
    banned.status = EntryStatus::Banned;
    let mut list = MemberList {
        entries: vec![entry("alice", false), entry("bob", false), banned],
        complete: true,
        ..MemberList::default()
    };

    // Complete list: header counts come from the list, excluding banned users.
    let mut details = RoomDetails {
        joined: 1,
        invited: 1,
        ..RoomDetails::default()
    };
    list.apply(&mut details, None, &own, None);
    assert_eq!((details.joined, details.invited), (2, 0));

    // Still loading, partial, or incomplete: keep the room summary's counts.
    let mut loading = RoomDetails {
        joined: 1,
        invited: 1,
        members_loading: true,
        ..RoomDetails::default()
    };
    list.apply(&mut loading, None, &own, None);
    assert_eq!((loading.joined, loading.invited), (1, 1));

    let mut partial = RoomDetails {
        joined: 25_000,
        invited: 3,
        members_partial: true,
        ..RoomDetails::default()
    };
    list.apply(&mut partial, None, &own, None);
    assert_eq!((partial.joined, partial.invited), (25_000, 3));

    list.complete = false;
    let mut incomplete = RoomDetails {
        joined: 1,
        invited: 1,
        ..RoomDetails::default()
    };
    list.apply(&mut incomplete, None, &own, None);
    assert_eq!((incomplete.joined, incomplete.invited), (1, 1));
}

#[test]
fn member_list_apply_fills_own_display_name_from_fetched_members_when_uncached() {
    let own = UserId::parse("@me:example.org").unwrap();

    // Fetched joined entry with a display name fills uncached own_display_name.
    let mut list = MemberList {
        entries: vec![Entry {
            user: own.clone(),
            name: "Alice In Room".to_owned(),
            display_name: Some("Alice In Room".to_owned()),
            status: EntryStatus::Joined,
        }],
        ..MemberList::default()
    };
    let mut details = RoomDetails::default();
    list.apply(&mut details, None, &own, None);
    assert_eq!(details.own_display_name.as_deref(), Some("Alice In Room"));

    // Localpart-only entry (display_name: None) leaves own_display_name as None.
    let mut localpart_only = MemberList {
        entries: vec![Entry {
            user: own.clone(),
            name: "me".to_owned(),
            display_name: None,
            status: EntryStatus::Joined,
        }],
        ..MemberList::default()
    };
    let mut details_none = RoomDetails::default();
    localpart_only.apply(&mut details_none, None, &own, None);
    assert_eq!(details_none.own_display_name, None);

    // Explicitly cleared own_name (Some(None)) keeps own_display_name as None even if Entry had Old.
    let mut cleared_list = MemberList {
        entries: vec![Entry {
            user: own.clone(),
            name: "Old".to_owned(),
            display_name: Some("Old".to_owned()),
            status: EntryStatus::Joined,
        }],
        ..MemberList::default()
    };
    let mut details_cleared = RoomDetails::default();
    cleared_list.apply(&mut details_cleared, None, &own, Some(None));
    assert_eq!(details_cleared.own_display_name, None);
    assert_eq!(cleared_list.entries[0].display_name, None);
    assert_eq!(cleared_list.entries[0].name, "me");
}

#[test]
fn members_are_ordered_and_made_safe() {
    let own = UserId::parse("@me:example.org").unwrap();
    let mut entries = vec![
        entry("zed", true),
        entry("Bob", false),
        entry("alice", false),
        entry("Me", false),
    ];
    entries[1].name = "Bob\u{1b}[31m".into();
    // No power levels known: everyone is an ordinary member, nobody removable.
    let shown = present(&entries, None, &own);
    let names: Vec<&str> = shown.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["alice", "Bob[31m", "Me", "zed"]);
    assert!(shown[3].invited && shown[2].own);
    assert!(
        shown
            .iter()
            .all(|m| !m.removable && m.role == MemberRole::User)
    );

    // The list for the screen is only rebuilt when the people changed.
    let mut list = MemberList {
        entries,
        ..MemberList::default()
    };
    assert!(**list.present(None, &own) == shown);
    Arc::make_mut(&mut list.shown)[0].name = "kept".into();
    assert_eq!(list.present(None, &own)[0].name, "kept");
    list.entries.pop();
    assert_eq!(list.present(None, &own).len(), 3);
    // As many people as the room has, but not us: not the list of a room we are in.
    assert!(!list.agrees((2, 1), &own));
    list.entries.push(entry("Me", false));
    assert!(list.agrees((3, 1), &own));
    assert!(!list.agrees((2, 1), &own));
}

/// The member list is made again only when what it shows can differ. Power levels
/// read anew but the same are the same (they are compared as values, not by their
/// debug text made on every look at the room), and while the list stays, the
/// details watcher neither copies nor compares the people to tell it.
#[test]
fn the_member_list_is_made_again_only_for_other_power_levels() {
    use matrix_sdk::ruma::events::room::power_levels::{
        RoomPowerLevelsEventContent, RoomPowerLevelsSource,
    };
    use matrix_sdk::ruma::room_version_rules::AuthorizationRules;
    use std::collections::BTreeMap;

    let own = UserId::parse("@me:example.org").unwrap();
    let bob = UserId::parse("@bob:example.org").unwrap();
    let levels = |bobs: i32| {
        let mut content = RoomPowerLevelsEventContent::new(&AuthorizationRules::V11);
        content.users = BTreeMap::from([(bob.clone(), Int::from(bobs))]);
        RoomPowerLevels::new(
            RoomPowerLevelsSource::Original(content),
            &AuthorizationRules::V11,
            [],
        )
    };
    let mut list = MemberList {
        entries: vec![entry("bob", false), entry("Me", false)],
        ..MemberList::default()
    };
    let first = list.present(Some(&levels(50)), &own).clone();
    let again = list.present(Some(&levels(50)), &own).clone();
    assert!(
        Arc::ptr_eq(&first, &again),
        "the same levels: not made again"
    );
    let promoted = list.present(Some(&levels(100)), &own).clone();
    assert!(!Arc::ptr_eq(&first, &promoted));
    assert!(
        promoted
            .iter()
            .any(|m| m.name == "bob" && m.role == MemberRole::Admin)
    );
    let unknown = list.present(None, &own).clone();
    assert!(!Arc::ptr_eq(&promoted, &unknown));

    // What was sent stays sent while nothing changed; the list goes with it.
    let mut sent = Sent::default();
    let details = RoomDetails::default();
    assert!(sent.differs(&details, &unknown));
    assert!(sent.take(&details, &unknown).members == *unknown);
    assert!(!sent.differs(&details, &unknown));
    // The same people made again: nothing new to tell either.
    let remade = Arc::new(unknown.to_vec());
    assert!(!sent.differs(&details, &remade));
    assert!(sent.differs(&details, &promoted));
    let renamed = RoomDetails {
        name: "renamed".into(),
        ..RoomDetails::default()
    };
    assert!(sent.differs(&renamed, &unknown));
}

#[test]
fn errors_in_words() {
    let other = || "something else".to_owned();
    let said = || Some("You are not invited".to_owned());
    assert_eq!(
        explain_kind(Some(&ErrorKind::NotFound), None, false, other),
        "not found"
    );
    assert_eq!(
        explain_kind(Some(&ErrorKind::Forbidden), said(), false, other),
        "not allowed (You are not invited)"
    );
    assert_eq!(
        explain_kind(Some(&ErrorKind::RoomInUse), said(), false, other),
        "that address is already taken"
    );
    assert_eq!(
        explain_kind(Some(&ErrorKind::Unknown), None, false, other),
        "the server refused"
    );
    assert_eq!(
        explain_kind(Some(&ErrorKind::Unknown), said(), false, other),
        "You are not invited"
    );
    assert_eq!(
        explain_kind(None, None, true, other),
        "the server could not be reached"
    );
    assert_eq!(explain_kind(None, None, false, other), "something else");
    // Notification settings: words of our own, nothing quoted.
    for err in [
        NotificationSettingsError::UnableToSavePushRules,
        NotificationSettingsError::UnableToUpdatePushRule,
        NotificationSettingsError::RuleNotFound("!secret:example.org".into()),
        NotificationSettingsError::InvalidParameter("!secret:example.org".into()),
    ] {
        let text = explain_notify(&err);
        assert!(!text.contains("secret") && !text.contains('`'), "{text}");
    }
}

#[test]
fn servers_in_a_join_request() {
    let via: Vec<String> = [
        "a.org", "a.org", "b.org", "c.org", "d.org", "e.org", "f.org",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    assert_eq!(
        via_names(&via),
        ["a.org", "b.org", "c.org", "d.org", "e.org"]
    );
    assert_eq!(VIA_MAX, crate::manage::VIA_MAX);
}

#[tokio::test]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn low_priority_tag_syncs_and_clears_favourite() {
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let root = std::env::temp_dir().join(format!("matrix-rat-lowprio-{}", std::process::id()));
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
        username,
        password: password.into(),
    });
    loop {
        match events.recv().await.expect("worker stopped") {
            MatrixEvent::LoggedIn { .. } => break,
            MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
            _ => {}
        }
    }

    handle.send(MatrixCmd::Manage(ManageCmd::Create {
        request: 0,
        name: format!("matrix-rat lowprio {}", std::process::id()),
        topic: None,
        alias: None,
        encrypted: false,
    }));
    let room_id = opened(&mut events).await.expect("created room");

    async fn wait_category(
        events: &mut crate::matrix::MatrixEventRx,
        room_id: &str,
        wanted: super::super::RoomCategory,
    ) {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match events.recv().await.expect("worker event") {
                    MatrixEvent::Rooms(list) => {
                        if list.iter().any(|r| r.id == room_id && r.category == wanted) {
                            return;
                        }
                    }
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for room category sync");
    }

    // 1. Favourite on -> RoomCategory::Favourite & details.favourite.
    handle.send(MatrixCmd::Manage(ManageCmd::SetFavourite {
        room_id: room_id.clone(),
        on: true,
    }));
    done(&mut events, Change::Favourite(true)).await;
    wait_category(&mut events, &room_id, super::super::RoomCategory::Favourite).await;

    // 2. Low priority on -> replaces Favourite (mutually exclusive).
    handle.send(MatrixCmd::Manage(ManageCmd::SetLowPriority {
        room_id: room_id.clone(),
        on: true,
    }));
    done(&mut events, Change::LowPriority(true)).await;
    wait_category(
        &mut events,
        &room_id,
        super::super::RoomCategory::LowPriority,
    )
    .await;
    handle.send(MatrixCmd::Manage(ManageCmd::Info {
        room_id: room_id.clone(),
    }));
    let d = info(&mut events, &room_id, |d| d.low_priority && !d.favourite).await;
    assert!(d.low_priority && !d.favourite);

    // 3. Favourite on -> clears LowPriority.
    handle.send(MatrixCmd::Manage(ManageCmd::SetFavourite {
        room_id: room_id.clone(),
        on: true,
    }));
    done(&mut events, Change::Favourite(true)).await;
    wait_category(&mut events, &room_id, super::super::RoomCategory::Favourite).await;
    handle.send(MatrixCmd::Manage(ManageCmd::Info {
        room_id: room_id.clone(),
    }));
    let d = info(&mut events, &room_id, |d| d.favourite && !d.low_priority).await;
    assert!(d.favourite && !d.low_priority);

    // Clean up.
    handle.send(MatrixCmd::Manage(ManageCmd::Leave { room_id }));
    let _ = next_manage(&mut events).await;
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

/// Permissions not in the store yet (just joined) are said in words of ours, apart
/// from a real failure to read them; levels that are there are checked as they are.
#[test]
fn permissions_that_have_not_arrived_are_said_in_our_words() {
    use matrix_sdk::ruma::events::room::power_levels::{
        RoomPowerLevelsEventContent, RoomPowerLevelsSource,
    };
    use matrix_sdk::ruma::room_version_rules::AuthorizationRules;

    assert_eq!(
        levels_or_why(Err(matrix_sdk_base::Error::InsufficientData)).err(),
        Some(crate::manage::PERMISSIONS_NOT_YET.to_owned())
    );
    let broken = serde_json::from_str::<u8>("not a number").unwrap_err();
    let why = levels_or_why(Err(matrix_sdk_base::Error::DeserializationError(broken)))
        .expect_err("a failure");
    assert!(
        why.starts_with("Could not read the room's permissions"),
        "{why}"
    );
    assert_ne!(why, crate::manage::PERMISSIONS_NOT_YET);
    assert!(!why.contains("InsufficientData"), "{why}");
    let levels = RoomPowerLevels::new(
        RoomPowerLevelsSource::Original(RoomPowerLevelsEventContent::new(&AuthorizationRules::V11)),
        &AuthorizationRules::V11,
        [],
    );
    assert!(levels_or_why(Ok(levels)).is_ok());
}

/// The menu and the commands go by [`RoomPower`], the windows about a person by
/// [`build_member`]: about every step they say the same, whoever does it to whom.
#[test]
fn both_sources_of_what_is_allowed_agree_about_everybody() {
    use matrix_sdk::ruma::events::room::power_levels::{
        RoomPowerLevelsEventContent, RoomPowerLevelsSource,
    };
    use matrix_sdk::ruma::room_version_rules::AuthorizationRules;

    /// What somebody is in the room: `None` is not listed.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Rank {
        Creator,
        Level(i32),
        NotListed,
    }
    const RANKS: [Rank; 6] = [
        Rank::Creator,
        Rank::Level(100),
        Rank::Level(75),
        Rank::Level(50),
        Rank::Level(0),
        Rank::NotListed,
    ];

    let me = UserId::parse("@me:example.org").unwrap();
    let them = UserId::parse("@them:example.org").unwrap();
    let mut wrong = Vec::new();
    let mut allowed = 0;
    for (version, rules) in [(11, AuthorizationRules::V11), (12, AuthorizationRules::V12)] {
        for (kick, ban, default) in [
            (50, 50, 0),
            (50, 75, 0),
            (100, 50, 0),
            (0, 0, 0),
            (50, 50, 50),
        ] {
            for (own, theirs) in RANKS
                .iter()
                .flat_map(|own| RANKS.map(|theirs| (*own, theirs)))
            {
                let mut content = RoomPowerLevelsEventContent::new(&rules);
                (content.kick, content.ban) = (Int::from(kick), Int::from(ban));
                content.users_default = Int::from(default);
                let mut creators = Vec::new();
                for (user, rank) in [(&me, own), (&them, theirs)] {
                    match rank {
                        Rank::Creator => creators.push(user.clone()),
                        Rank::Level(level) => {
                            content.users.insert(user.clone(), Int::from(level));
                        }
                        Rank::NotListed => {}
                    }
                }
                let source = RoomPowerLevelsSource::Original(content);
                let levels = RoomPowerLevels::new(source, &rules, creators);
                let power = room_power(&levels, &me);
                for target in [&them, &me] {
                    let member = |status| build_member(target, "them", status, Some(&levels), &me);
                    let (joined, banned) =
                        (member(EntryStatus::Joined), member(EntryStatus::Banned));
                    let (me, target) = (Some(me.as_str()), target.as_str());
                    let by_power = [
                        power.can_kick_user(me, target),
                        power.can_ban_user(me, target),
                        power.can_unban_user(me, target),
                        power.can_change_role_of(me, target),
                    ];
                    let by_member = [
                        joined.removable,
                        joined.bannable,
                        banned.unbannable,
                        joined.role_editable,
                    ];
                    allowed += by_member.iter().filter(|may| **may).count();
                    if by_power != by_member {
                        wrong.push(format!(
                            "version {version}, kick {kick}, ban {ban}, default {default}, \
                             {own:?} to {theirs:?}: {by_power:?} and {by_member:?}"
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert!(allowed > 0);
}

/// What is asked before somebody gets a role says whether we can take it back: we can where
/// the room lets us change their role again once they have it.
#[test]
fn what_is_asked_before_a_role_says_whether_it_is_for_good() {
    use matrix_sdk::ruma::events::room::power_levels::{
        RoomPowerLevelsEventContent, RoomPowerLevelsSource,
    };
    use matrix_sdk::ruma::room_version_rules::AuthorizationRules;

    use crate::manage::{RoleAsks, RoleChooser};
    use crate::person::{Own, Person};

    let me = UserId::parse("@me:example.org").unwrap();
    let them = UserId::parse("@them:example.org").unwrap();
    let mut asked = std::collections::BTreeMap::new();
    for (version, rules) in [(11, AuthorizationRules::V11), (12, AuthorizationRules::V12)] {
        for (own, theirs) in [None, Some(150), Some(100), Some(75), Some(50)]
            .iter()
            .flat_map(|own| [100, 75, 50, 0].map(|theirs| (*own, theirs)))
        {
            // (`None`: the creator, who has the highest level where it is not above all.)
            let in_room = |level: i32| {
                let mut content = RoomPowerLevelsEventContent::new(&rules);
                content.users.insert(them.clone(), Int::from(level));
                // Whoever may do anything else may change roles, too.
                content
                    .events
                    .insert(TimelineEventType::RoomPowerLevels, Int::from(50));
                let mut creators = Vec::new();
                match own {
                    Some(own) => _ = content.users.insert(me.clone(), Int::from(own)),
                    None if version == 12 => creators.push(me.clone()),
                    None => _ = content.users.insert(me.clone(), Int::from(100)),
                }
                let source = RoomPowerLevelsSource::Original(content);
                let levels = RoomPowerLevels::new(source, &rules, creators);
                build_member(&them, "them", EntryStatus::Joined, Some(&levels), &me)
            };
            let member = in_room(theirs);
            if !member.role_editable {
                continue;
            }
            let creator = own.is_none() && version == 12;
            let own = Own {
                creator,
                level: own.map_or(100, i64::from),
                admins: 1,
            };
            let list = RoleChooser::new(&Person::from_member(&member, true), own);
            for &(level, _) in &list.options {
                let what = format!("version {version}, {own:?}, {theirs} to {level}");
                if level == member.power_level {
                    assert_eq!(list.asks(level), None, "{what}");
                    continue;
                }
                let then = in_room(i32::try_from(level).unwrap());
                let expected = match (then.role_editable, level >= 100) {
                    (true, false) => None,
                    (true, true) => Some(RoleAsks::Raises { for_good: false }),
                    (false, _) => Some(RoleAsks::Raises { for_good: true }),
                };
                assert_eq!(list.asks(level), expected, "{what}");
                *asked.entry(format!("{expected:?}")).or_insert(0) += 1;
            }
        }
    }
    assert_eq!(asked.len(), 3, "{asked:?}");
}

#[test]
fn knock_requests_sort_and_power_gates_per_action() {
    use matrix_sdk::ruma::events::room::power_levels::{
        RoomPowerLevelsEventContent, RoomPowerLevelsSource,
    };
    use matrix_sdk::ruma::room_version_rules::AuthorizationRules;
    use std::collections::BTreeMap;

    let alice = UserId::parse("@alice:example.org").unwrap();
    let bob = UserId::parse("@bob:example.org").unwrap();
    let carol = UserId::parse("@carol:example.org").unwrap();
    let dave = UserId::parse("@dave:example.org").unwrap();
    let regular = UserId::parse("@user:example.org").unwrap();

    let mut content = RoomPowerLevelsEventContent::new(&AuthorizationRules::V11);
    content.invite = Int::from(50);
    content.kick = Int::from(50);
    content.ban = Int::from(75);
    content.users = BTreeMap::from([
        (alice.clone(), Int::from(50)),
        (carol.clone(), Int::from(60)),
    ]);
    let levels = RoomPowerLevels::new(
        RoomPowerLevelsSource::Original(content),
        &AuthorizationRules::V11,
        [],
    );

    let mut raw = vec![
        raw_knock(
            Some(UInt::from(200u32)),
            dave.clone(),
            None,
            Some("\tplease\n\x07add me "),
        ),
        raw_knock(
            Some(UInt::from(100u32)),
            carol.clone(),
            Some("Carol"),
            Some("   "),
        ),
        raw_knock(
            Some(UInt::from(100u32)),
            bob.clone(),
            Some("Bob\x07\u{202e}"),
            Some("hello"),
        ),
    ];
    sort_raw_knocks(&mut raw);
    // Tie on timestamp 100 breaks by user_id (@bob < @carol), then @dave at 200.
    assert_eq!(
        raw.iter().map(|k| k.user.as_str()).collect::<Vec<_>>(),
        [
            "@bob:example.org",
            "@carol:example.org",
            "@dave:example.org"
        ]
    );

    let mod_view = build_knock_requests(&raw, Some(&levels), &alice);
    assert_eq!(mod_view.len(), 3);
    assert_eq!(mod_view[0].name, "Bob");
    assert_eq!(mod_view[0].reason.as_deref(), Some("hello"));
    assert!(mod_view[0].acceptable && mod_view[0].declinable && !mod_view[0].bannable);

    // Target with PL 60 >= Alice's 50 cannot be declined by Alice, though invite is still allowed.
    assert_eq!(mod_view[1].user_id, "@carol:example.org");
    assert_eq!(mod_view[1].reason, None);
    assert!(mod_view[1].acceptable && !mod_view[1].declinable && !mod_view[1].bannable);

    // Localpart fallback & control-char sanitization on dave.
    assert_eq!(mod_view[2].name, "dave");
    assert_eq!(mod_view[2].reason.as_deref(), Some("please add me"));

    // Plain member with PL 0 below invite(50)/kick(50)/ban(75) sees no actionable requests.
    assert!(build_knock_requests(&raw, Some(&levels), &regular).is_empty());

    // Oversized reason (60 KB) is bounded to Deletion::REASON_MAX display columns at ingress.
    let huge = "a".repeat(60 * 1024);
    let bounded = raw_knock(Some(UInt::from(300u32)), dave, Some("Dave"), Some(&huge));
    let kept = bounded.reason.expect("reason kept");
    assert!(
        crate::text::width(&kept) <= crate::model::Deletion::REASON_MAX,
        "reason width {} exceeded REASON_MAX",
        crate::text::width(&kept)
    );
    assert_eq!(
        crate::text::width(&kept),
        crate::model::Deletion::REASON_MAX
    );
}

#[test]
fn room_join_rule_history_and_alias_parsers() {
    use matrix_sdk::ruma::ServerName;
    use matrix_sdk::ruma::events::room::join_rules::AllowRule;

    assert_eq!(RoomJoinRule::from(JoinRule::Invite), RoomJoinRule::Invite);
    assert_eq!(RoomJoinRule::from(JoinRule::Knock), RoomJoinRule::Knock);
    assert_eq!(RoomJoinRule::from(JoinRule::Public), RoomJoinRule::Public);
    assert_eq!(RoomJoinRule::from(JoinRule::Private), RoomJoinRule::Private);
    let restricted =
        JoinRule::Restricted(matrix_sdk::ruma::events::room::join_rules::Restricted::new(
            vec![AllowRule::room_membership(
                matrix_sdk::ruma::RoomId::parse("!space:example.org").unwrap(),
            )],
        ));
    assert_eq!(RoomJoinRule::from(restricted), RoomJoinRule::Restricted);

    assert_eq!(
        RoomHistory::from(HistoryVisibility::WorldReadable).to_ruma(),
        Some(HistoryVisibility::WorldReadable)
    );
    assert_eq!(
        RoomHistory::from(HistoryVisibility::Joined),
        RoomHistory::Joined
    );

    let hs = ServerName::parse("example.org").unwrap();
    assert_eq!(
        parse_local_alias("#chat:example.org", &hs)
            .unwrap()
            .as_str(),
        "#chat:example.org"
    );
    let wrong_hs = parse_local_alias("#chat:other.org", &hs).unwrap_err();
    assert!(wrong_hs.contains("homeserver"), "{wrong_hs}");
    assert!(parse_local_alias("bad alias", &hs).is_err());

    let (main, alts) = parse_room_aliases(
        Some("#main:example.org".to_owned()),
        vec![
            "#alt1:example.org".to_owned(),
            "#main:example.org".to_owned(),
            "#alt1:example.org".to_owned(),
            "#alt2:other.org".to_owned(),
        ],
    )
    .unwrap();
    assert_eq!(main.as_ref().map(|a| a.as_str()), Some("#main:example.org"));
    assert_eq!(
        alts.iter().map(|a| a.as_str()).collect::<Vec<_>>(),
        ["#alt1:example.org", "#alt2:other.org"]
    );
}

#[test]
fn room_settings_debug_redacts_private_fields() {
    let cmds = [
        ManageCmd::SetJoinRule {
            room_id: "!secret_r:example.org".into(),
            rule: RoomJoinRule::Knock,
            add: Vec::new(),
            remove: Vec::new(),
        },
        ManageCmd::SetJoinRule {
            room_id: "!secret_r:example.org".into(),
            rule: RoomJoinRule::Restricted,
            add: vec!["!secret_added:example.org".into()],
            remove: vec!["!secret_removed:example.org".into()],
        },
        ManageCmd::SetGuestAccess {
            room_id: "!secret_r:example.org".into(),
            access: RoomGuestAccess::CanJoin,
        },
        ManageCmd::SetListed {
            room_id: "!secret_r:example.org".into(),
            listed: true,
        },
        ManageCmd::Access {
            request: 1,
            room_id: "!secret_r:example.org".into(),
        },
        ManageCmd::SetHistoryVisibility {
            room_id: "!secret_r:example.org".into(),
            visibility: RoomHistory::Joined,
        },
        ManageCmd::EnableEncryption {
            room_id: "!secret_r:example.org".into(),
        },
        ManageCmd::SetRoomAvatar {
            metadata: Metadata::Keep,
            room_id: "!secret_r:example.org".into(),
            source: std::path::PathBuf::from("/tmp/secret-room-avatar.png").into(),
        },
        ManageCmd::SetRoomAvatar {
            metadata: Metadata::Keep,
            room_id: "!secret_r:example.org".into(),
            source: crate::files::Source::Bytes {
                name: "secret-room-avatar.png".into(),
                mime: "image/png".into(),
                data: b"secret bytes".to_vec().into(),
                video: None,
                small: None,
            },
        },
        ManageCmd::RemoveRoomAvatar {
            room_id: "!secret_r:example.org".into(),
        },
        ManageCmd::SetAddresses {
            room_id: "!secret_r:example.org".into(),
            canonical: Some("#secret-main:example.org".into()),
            alt_aliases: vec!["#secret-alt:example.org".into()],
        },
        ManageCmd::CreateLocalAlias {
            room_id: "!secret_r:example.org".into(),
            alias: "#secret-local:example.org".into(),
        },
        ManageCmd::DeleteLocalAlias {
            room_id: "!secret_r:example.org".into(),
            alias: "#secret-local:example.org".into(),
        },
        ManageCmd::SetDirect {
            room_id: "!secret_r:example.org".into(),
            direct: true,
        },
        ManageCmd::SetPermissions {
            room_id: "!secret_r:example.org".into(),
            edit: PermissionsEdit::default(),
        },
    ];
    let details = RoomDetails {
        name: "SecretRoom".into(),
        topic: "SecretTopic".into(),
        avatar_url: Some("mxc://example.org/secret-mxc".into()),
        canonical_alias: Some("#secret-main:example.org".into()),
        alt_aliases: vec!["#secret-alt:example.org".into()],
        local_aliases: vec!["#secret-local:example.org".into()],
        own_homeserver: Some("secret-hs.org".into()),
        in_spaces: vec![
            "SecretParentSpace".into(),
            "!secret_space:example.org".into(),
        ],
        allow: RoomAllow {
            spaces: vec![super::super::access::AllowedSpace {
                id: "!secret_allowed:example.org".into(),
                name: Some("SecretAllowedSpace".into()),
            }],
            others: 2,
            locked: None,
        },
        retention: Some(RoomRetention {
            min_lifetime: Some(Duration::from_secs(3600)),
            max_lifetime: Some(Duration::from_secs(86400)),
        }),
        ..RoomDetails::default()
    };
    let cmds_dbg = format!("{cmds:?}");
    for secret in [
        "secret-room-avatar",
        "secret bytes",
        "secret-main",
        "secret-alt",
        "secret-local",
        "secret_r",
        "secret_added",
        "secret_removed",
    ] {
        assert!(!cmds_dbg.contains(secret), "{secret} leaked in {cmds_dbg}");
    }
    let details_dbg = format!("{details:?}");
    for secret in [
        "secret-main",
        "secret-alt",
        "secret-local",
        "SecretRoom",
        "SecretTopic",
        "secret-mxc",
        "secret-hs",
        "SecretParentSpace",
        "!secret_space:example.org",
        "secret_allowed",
        "SecretAllowedSpace",
    ] {
        assert!(
            !details_dbg.contains(secret),
            "{secret} leaked in {details_dbg}"
        );
    }
    assert!(details_dbg.contains("2 spaces"), "{details_dbg}");
    assert!(
        details_dbg.contains("RoomAllow(1 spaces, 2 others, locked: None)"),
        "{details_dbg}"
    );
    assert!(details_dbg.contains("retention: Some("), "{details_dbg}");
    assert!(
        RoomRetention {
            min_lifetime: None,
            max_lifetime: None,
        }
        .is_empty()
    );
    assert!(
        !RoomRetention {
            min_lifetime: Some(Duration::from_secs(1)),
            max_lifetime: None,
        }
        .is_empty()
    );
}

#[test]
fn parse_member_events_separates_members_and_knocks() {
    let raw_events: Vec<Raw<RoomMemberEvent>> = [
        r#"{"type":"m.room.member","state_key":"@alice:example.org","sender":"@alice:example.org","event_id":"$e1","origin_server_ts":100,"room_id":"!r:example.org","content":{"membership":"join","displayname":"Alice"}}"#,
        r#"{"type":"m.room.member","state_key":"@bob:example.org","sender":"@bob:example.org","event_id":"$e2","origin_server_ts":250,"room_id":"!r:example.org","content":{"membership":"knock","displayname":"Bob\u0007","reason":"  let me in  "}}"#,
        r#"{"type":"m.room.member","state_key":"@carol:example.org","sender":"@carol:example.org","event_id":"$e3","origin_server_ts":150,"room_id":"!r:example.org","content":{"membership":"knock"}}"#,
        r#"{"type":"m.room.member","state_key":"@dave:example.org","sender":"@alice:example.org","event_id":"$e4","origin_server_ts":300,"room_id":"!r:example.org","content":{"membership":"ban"}}"#,
        r#"{"type":"m.room.member","state_key":"@eve:example.org","sender":"@eve:example.org","event_id":"$e5","origin_server_ts":350,"room_id":"!r:example.org","content":{"membership":"leave"}}"#,
        r#"{"not":"a valid member event"}"#,
    ]
    .into_iter()
    .map(|s| serde_json::from_str(s).unwrap())
    .collect();

    let parsed = parse_member_events(&raw_events);
    assert_eq!(parsed.entries.len(), 2);
    assert_eq!(parsed.entries[0].user, "@alice:example.org");
    assert!(matches!(parsed.entries[0].status, EntryStatus::Joined));
    assert_eq!(parsed.entries[1].user, "@dave:example.org");
    assert!(matches!(parsed.entries[1].status, EntryStatus::Banned));

    assert_eq!(parsed.knocks.len(), 2);
    // Sorted oldest timestamp first (@carol at 150, then @bob at 250).
    assert_eq!(parsed.knocks[0].user, "@carol:example.org");
    assert_eq!(parsed.knocks[0].name, "carol");
    assert_eq!(parsed.knocks[0].reason, None);
    assert_eq!(parsed.knocks[1].user, "@bob:example.org");
    assert_eq!(parsed.knocks[1].name, "Bob");
    assert_eq!(parsed.knocks[1].reason.as_deref(), Some("let me in"));
}

pub(in crate::matrix) struct ServerWorker {
    pub(in crate::matrix) root: std::path::PathBuf,
    pub(in crate::matrix) handle: crate::matrix::MatrixHandle,
    pub(in crate::matrix) events: crate::matrix::MatrixEventRx,
    pub(in crate::matrix) user_id: String,
}

impl ServerWorker {
    pub(in crate::matrix) async fn login(
        tag: &str,
        homeserver: &str,
        username: &str,
        password: &str,
    ) -> Self {
        let root = crate::matrix::test_folder(&format!("srv-{tag}"));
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
        Self {
            root,
            handle,
            events,
            user_id,
        }
    }

    pub(in crate::matrix) fn manage(&self, cmd: ManageCmd) {
        self.handle.send(MatrixCmd::Manage(cmd));
    }

    pub(in crate::matrix) async fn cleanup(mut self, room_ids: &[String]) {
        self.manage(ManageCmd::StopInfo);
        for room_id in room_ids {
            self.manage(ManageCmd::Leave {
                room_id: room_id.clone(),
            });
            let _ = tokio::time::timeout(Duration::from_secs(15), async {
                while let Some(ev) = self.events.recv().await {
                    if matches!(
                        ev,
                        MatrixEvent::Manage(ManageEvent::Left { room_id: id, .. })
                            if id == *room_id
                    ) {
                        break;
                    }
                }
            })
            .await;
        }
        self.handle.send(MatrixCmd::Logout);
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(ev) = self.events.recv().await {
                if matches!(ev, MatrixEvent::NeedLogin { .. }) {
                    break;
                }
            }
        })
        .await;
        self.handle.send(MatrixCmd::Shutdown);
        while self.events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub(in crate::matrix) fn test_server_and_accounts() -> (String, String, String, String, String) {
    let hs = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let alice_user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let alice_pass = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let bob_user = std::env::var("MATRIX_RAT_TEST_USER2").unwrap_or_else(|_| "bob".to_owned());
    let bob_pass =
        std::env::var("MATRIX_RAT_TEST_PASSWORD2").unwrap_or_else(|_| "bobpass".to_owned());
    (hs, alice_user, alice_pass, bob_user, bob_pass)
}

async fn wait_knocked(events: &mut crate::matrix::MatrixEventRx, wanted_req: u64) {
    loop {
        if let ManageEvent::Knocked { request, result } = next_manage(events).await
            && request == wanted_req
        {
            result.expect("knock failed");
            return;
        }
    }
}

/// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
/// `MATRIX_RAT_TEST_PASSWORD`): Alice sets knock join rule, Bob previews
/// and knocks with a reason, Alice sees the request and accepts it, and
/// Bob joins the room.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn knock_room_bob_knocks_alice_sees_and_accepts() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
    let mut alice = ServerWorker::login("knock-alice", &hs, &alice_user, &alice_pass).await;
    let mut bob = ServerWorker::login("knock-bob", &hs, &bob_user, &bob_pass).await;
    let mut cleanup_rooms = Vec::new();
    let bob_id = bob.user_id.clone();

    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        alice.manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat knock {tag}"),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let room_id = opened(&mut alice.events).await.unwrap();
        cleanup_rooms.push(room_id.clone());

        alice.manage(ManageCmd::SetJoinRule {
            room_id: room_id.clone(),
            rule: RoomJoinRule::Knock,
            add: Vec::new(),
            remove: Vec::new(),
        });
        done(&mut alice.events, Change::JoinRule).await;

        alice.manage(ManageCmd::Info {
            room_id: room_id.clone(),
        });
        info(&mut alice.events, &room_id, |d| {
            d.join_rule == Some(RoomJoinRule::Knock)
        })
        .await;

        let server = alice
            .user_id
            .split_once(':')
            .map(|(_, s)| s.to_owned())
            .unwrap();
        bob.manage(ManageCmd::Preview {
            request: 10,
            target: room_id.clone(),
            via: vec![server.clone()],
        });
        let preview = loop {
            if let ManageEvent::Preview {
                request: 10,
                result,
            } = next_manage(&mut bob.events).await
            {
                break result.expect("preview knock room");
            }
        };
        assert_eq!(
            preview.join_rule,
            super::super::directory::PreviewJoinRule::Knock
        );

        bob.manage(ManageCmd::Knock {
            request: 11,
            target: room_id.clone(),
            via: vec![server.clone()],
            reason: Some("let me in please".into()),
        });
        wait_knocked(&mut bob.events, 11).await;

        let details = info(&mut alice.events, &room_id, |d| {
            d.knock_requests.iter().any(|k| k.user_id == bob_id)
        })
        .await;
        let knock = details
            .knock_requests
            .iter()
            .find(|k| k.user_id == bob_id)
            .unwrap();
        assert_eq!(knock.reason.as_deref(), Some("let me in please"));

        alice.manage(ManageCmd::AcceptKnock {
            request: 13,
            room_id: room_id.clone(),
            user_id: bob_id.clone(),
            share: true,
            despite: None,
        });
        done(&mut alice.events, Change::AcceptKnock).await;

        bob.manage(ManageCmd::Join {
            request: 12,
            target: room_id.clone(),
            via: vec![server],
        });
        let joined = opened(&mut bob.events).await.unwrap();
        assert_eq!(joined, room_id);

        info(&mut alice.events, &room_id, |d| {
            d.joined == 2 && d.knock_requests.is_empty()
        })
        .await;
    })
    .catch_unwind()
    .await;

    bob.cleanup(&cleanup_rooms).await;
    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

/// A room picture from bytes in memory (the browser's, web phase 2 step 8): bytes
/// that are no picture are refused by the worker too, a picture is set (the
/// room's details show it, its content is what was given) and removed again.
/// Setup as for the other end-to-end tests.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_room_picture_from_bytes_is_set_and_removed() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;
    use matrix_sdk::media::{MediaFormat, MediaRequestParameters};
    use matrix_sdk::ruma::OwnedMxcUri;
    use matrix_sdk::ruma::events::room::MediaSource;

    use crate::files::Source;

    let (hs, alice_user, alice_pass, _, _) = test_server_and_accounts();
    let mut alice = ServerWorker::login("picture-bytes", &hs, &alice_user, &alice_pass).await;
    let mut cleanup_rooms = Vec::new();
    let bytes = |name: &str, data: &[u8]| Source::Bytes {
        name: name.to_owned(),
        mime: "image/png".to_owned(),
        data: data.into(),
        video: None,
        small: None,
    };

    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        alice.manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat picture {tag}"),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let room_id = opened(&mut alice.events).await.unwrap();
        cleanup_rooms.push(room_id.clone());

        // Called a picture, typed as one by the browser, and none: refused.
        alice.manage(ManageCmd::SetRoomAvatar {
            metadata: Metadata::Keep,
            room_id: room_id.clone(),
            source: bytes("crest.png", b"no picture at all"),
        });
        let refused = loop {
            if let ManageEvent::Done {
                change: Change::RoomAvatar,
                result,
                ..
            } = next_manage(&mut alice.events).await
            {
                break result.expect_err("bytes that are no picture were taken");
            }
        };
        assert_eq!(refused, "crest.png is not a supported image");

        let mut png = Vec::new();
        crate::images::demo_picture(48, 30)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        alice.manage(ManageCmd::SetRoomAvatar {
            metadata: Metadata::Keep,
            room_id: room_id.clone(),
            source: bytes("Pictures/crest.png", &png),
        });
        done(&mut alice.events, Change::RoomAvatar).await;
        alice.manage(ManageCmd::Info {
            room_id: room_id.clone(),
        });
        let details = info(&mut alice.events, &room_id, |d| d.avatar_url.is_some()).await;
        // What the server holds is what was given.
        let mxc = details.avatar_url.unwrap();
        let checker = matrix_sdk::Client::builder()
            .homeserver_url(&hs)
            .build()
            .await
            .unwrap();
        checker
            .matrix_auth()
            .login_username(&alice_user, &alice_pass)
            .initial_device_display_name("matrix-rat picture test")
            .send()
            .await
            .unwrap();
        let request = MediaRequestParameters {
            source: MediaSource::Plain(OwnedMxcUri::from(mxc)),
            format: MediaFormat::File,
        };
        let held = checker.media().get_media_content(&request, false).await;
        let _ = checker.logout().await;
        assert_eq!(held.expect("the room picture could not be fetched"), png);

        alice.manage(ManageCmd::RemoveRoomAvatar {
            room_id: room_id.clone(),
        });
        done(&mut alice.events, Change::RemoveRoomAvatar).await;
        info(&mut alice.events, &room_id, |d| d.avatar_url.is_none()).await;
    })
    .catch_unwind()
    .await;

    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

/// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
/// `MATRIX_RAT_TEST_PASSWORD`): join-rule and history-visibility changes
/// push live `ManageEvent::Info` updates to another joined member.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn room_settings_join_rule_and_history_sync_to_member() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
    let mut alice = ServerWorker::login("sync-alice", &hs, &alice_user, &alice_pass).await;
    let mut bob = ServerWorker::login("sync-bob", &hs, &bob_user, &bob_pass).await;
    let mut cleanup_rooms = Vec::new();
    let bob_id = bob.user_id.clone();

    // Shown when the test fails: what bob saw of the room each time (no ids).
    let seen = |d: &RoomDetails| {
        eprintln!(
            "bob saw: in={} joined={} invited={} members={} loading={} error={} rule={:?} history={:?}",
            d.history_visibility.is_some(),
            d.joined,
            d.invited,
            d.members.len(),
            d.members_loading,
            d.members_error.is_some(),
            d.join_rule,
            d.history_visibility,
        );
    };
    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        alice.manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat settings sync {tag}"),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let room_id = opened(&mut alice.events).await.unwrap();
        cleanup_rooms.push(room_id.clone());

        alice.manage(ManageCmd::Invite {
            request: 1,
            room_id: room_id.clone(),
            user_id: bob_id,
            share: true,
            despite: None,
        });
        done(&mut alice.events, Change::Invite).await;

        bob.manage(ManageCmd::Join {
            request: 2,
            target: room_id.clone(),
            via: Vec::new(),
        });
        assert_eq!(opened(&mut bob.events).await.unwrap(), room_id);

        bob.manage(ManageCmd::Info {
            room_id: room_id.clone(),
        });
        // Until a sync brings bob's join, his counts are (0, 0): the server's
        // member list answers that (see `MemberList::agrees`).
        info(&mut bob.events, &room_id, |d| {
            seen(d);
            d.joined == 2
        })
        .await;

        alice.manage(ManageCmd::SetJoinRule {
            room_id: room_id.clone(),
            rule: RoomJoinRule::Knock,
            add: Vec::new(),
            remove: Vec::new(),
        });
        done(&mut alice.events, Change::JoinRule).await;
        info(&mut bob.events, &room_id, |d| {
            seen(d);
            d.join_rule == Some(RoomJoinRule::Knock)
        })
        .await;

        alice.manage(ManageCmd::SetJoinRule {
            room_id: room_id.clone(),
            rule: RoomJoinRule::Public,
            add: Vec::new(),
            remove: Vec::new(),
        });
        done(&mut alice.events, Change::JoinRule).await;
        info(&mut bob.events, &room_id, |d| {
            seen(d);
            d.join_rule == Some(RoomJoinRule::Public)
        })
        .await;

        alice.manage(ManageCmd::SetHistoryVisibility {
            room_id: room_id.clone(),
            visibility: RoomHistory::Invited,
        });
        done(&mut alice.events, Change::HistoryVisibility).await;
        info(&mut bob.events, &room_id, |d| {
            seen(d);
            d.history_visibility == Some(RoomHistory::Invited)
        })
        .await;
    })
    .catch_unwind()
    .await;

    bob.cleanup(&cleanup_rooms).await;
    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

/// What the server says of the room's access, asked with `request`.
async fn access(worker: &mut ServerWorker, request: u64, room_id: &str) -> (bool, RoomGuestAccess) {
    worker.manage(ManageCmd::Access {
        request,
        room_id: room_id.to_owned(),
    });
    loop {
        if let ManageEvent::Access {
            request: about,
            room_id: room,
            listed,
            guests,
        } = next_manage(&mut worker.events).await
            && about == request
        {
            assert_eq!(room, room_id);
            return (listed.unwrap(), guests.unwrap());
        }
    }
}

/// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
/// `MATRIX_RAT_TEST_PASSWORD`): guest access is changed, and read back from the
/// server, which the sync does not tell of.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn guest_access_is_changed_and_read_back() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    let (hs, alice_user, alice_pass, ..) = test_server_and_accounts();
    let mut alice = ServerWorker::login("guests", &hs, &alice_user, &alice_pass).await;
    let mut cleanup_rooms = Vec::new();
    let outcome = AssertUnwindSafe(async {
        alice.manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat guests {}", std::process::id()),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let room_id = opened(&mut alice.events).await.unwrap();
        cleanup_rooms.push(room_id.clone());
        // A new room says something of its own: only the changes are looked at.
        for (request, guests) in [
            (2, RoomGuestAccess::Forbidden),
            (3, RoomGuestAccess::CanJoin),
            (4, RoomGuestAccess::Forbidden),
        ] {
            alice.manage(ManageCmd::SetGuestAccess {
                room_id: room_id.clone(),
                access: guests,
            });
            done(&mut alice.events, Change::GuestAccess(guests)).await;
            assert_eq!(access(&mut alice, request, &room_id).await.1, guests);
        }
    })
    .catch_unwind()
    .await;
    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

/// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
/// `MATRIX_RAT_TEST_PASSWORD`): a room is put into the server's public directory,
/// where another account finds it, and taken out again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_room_is_listed_in_the_public_directory_and_taken_off() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
    let mut alice = ServerWorker::login("listed-alice", &hs, &alice_user, &alice_pass).await;
    let mut bob = ServerWorker::login("listed-bob", &hs, &bob_user, &bob_pass).await;
    let mut cleanup_rooms = Vec::new();
    let outcome = AssertUnwindSafe(async {
        let name = format!("matrix-rat listing {}", std::process::id());
        alice.manage(ManageCmd::Create {
            request: 1,
            name: name.clone(),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let room_id = opened(&mut alice.events).await.unwrap();
        cleanup_rooms.push(room_id.clone());
        assert!(!access(&mut alice, 2, &room_id).await.0);
        for (request, listed) in [(3, true), (4, false)] {
            alice.manage(ManageCmd::SetListed {
                room_id: room_id.clone(),
                listed,
            });
            done(&mut alice.events, Change::Listed(listed)).await;
            assert_eq!(access(&mut alice, request, &room_id).await.0, listed);
            // As someone else on the server finds it, or does not: the server's search
            // may take a moment to follow.
            let mut generation = request * 1000;
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    generation += 1;
                    bob.handle.send(MatrixCmd::SearchDirectory {
                        generation,
                        query: name.clone(),
                        server: None,
                    });
                    let found = loop {
                        match bob.events.recv().await.expect("worker stopped") {
                            MatrixEvent::DirectoryResults(page)
                                if page.generation == generation =>
                            {
                                break page.rooms.iter().any(|room| room.room_id == room_id);
                            }
                            MatrixEvent::DirectoryError {
                                generation: about,
                                message,
                            } if about == generation => panic!("{message}"),
                            _ => {}
                        }
                    };
                    if found == listed {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
            })
            .await
            .expect("the directory did not follow");
        }
    })
    .catch_unwind()
    .await;
    bob.cleanup(&[]).await;
    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

/// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
/// `MATRIX_RAT_TEST_PASSWORD`): a room that lets the members of a space in is
/// joined by one of them without an invitation, which was refused before; and the
/// space is taken out of the rule again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_member_of_a_space_joins_a_room_that_lets_them_in() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
    let mut alice = ServerWorker::login("spaces-alice", &hs, &alice_user, &alice_pass).await;
    let mut bob = ServerWorker::login("spaces-bob", &hs, &bob_user, &bob_pass).await;
    let mut cleanup_rooms = Vec::new();
    let bob_id = bob.user_id.clone();
    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        alice.manage(ManageCmd::CreateSpace {
            request: 1,
            name: format!("matrix-rat members {tag}"),
            topic: None,
            alias: None,
        });
        let space_id = loop {
            if let ManageEvent::SpaceCreated { result, .. } = next_manage(&mut alice.events).await {
                break result.unwrap();
            }
        };
        cleanup_rooms.push(space_id.clone());
        alice.manage(ManageCmd::Create {
            request: 2,
            name: format!("matrix-rat for members {tag}"),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let room_id = opened(&mut alice.events).await.unwrap();
        cleanup_rooms.push(room_id.clone());

        alice.manage(ManageCmd::Invite {
            request: 1,
            room_id: space_id.clone(),
            user_id: bob_id,
            share: true,
            despite: None,
        });
        done(&mut alice.events, Change::Invite).await;
        let join = |request, target: &str| ManageCmd::Join {
            request,
            target: target.to_owned(),
            via: Vec::new(),
        };
        bob.manage(join(3, &space_id));
        assert_eq!(opened(&mut bob.events).await.as_ref(), Ok(&space_id));
        // In the space, and still not let into the room.
        bob.manage(join(4, &room_id));
        assert!(opened(&mut bob.events).await.is_err());

        alice.manage(ManageCmd::Info {
            room_id: room_id.clone(),
        });
        let before = info(&mut alice.events, &room_id, |d| {
            d.join_rule == Some(RoomJoinRule::Invite)
        })
        .await;
        assert_eq!(before.allow, RoomAllow::default());
        assert!(before.known_rules.is_some_and(|rules| rules.restricted));
        alice.manage(ManageCmd::SetJoinRule {
            room_id: room_id.clone(),
            rule: RoomJoinRule::Restricted,
            add: vec![space_id.clone()],
            remove: Vec::new(),
        });
        done(&mut alice.events, Change::JoinRule).await;
        let after = info(&mut alice.events, &room_id, |d| {
            d.join_rule == Some(RoomJoinRule::Restricted)
        })
        .await;
        assert_eq!(after.allow.spaces.len(), 1);
        assert_eq!(after.allow.spaces[0].id, space_id);
        assert!(after.allow.spaces[0].name.is_some());

        bob.manage(join(5, &room_id));
        assert_eq!(opened(&mut bob.events).await.as_ref(), Ok(&room_id));

        // Without the space the rule would name nobody.
        alice.manage(ManageCmd::SetJoinRule {
            room_id: room_id.clone(),
            rule: RoomJoinRule::Restricted,
            add: Vec::new(),
            remove: vec![space_id.clone()],
        });
        loop {
            if let ManageEvent::Done {
                change: Change::JoinRule,
                result,
                ..
            } = next_manage(&mut alice.events).await
            {
                assert_eq!(result, Err(crate::manage::NO_SPACE_CHOSEN.to_owned()));
                break;
            }
        }
    })
    .catch_unwind()
    .await;
    bob.cleanup(&cleanup_rooms).await;
    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

/// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
/// `MATRIX_RAT_TEST_PASSWORD`): enabling encryption on a fresh unencrypted
/// room succeeds and updates `RoomDetails.encrypted` to `Some(true)`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn enabling_encryption_in_fresh_room() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    let (hs, alice_user, alice_pass, _, _) = test_server_and_accounts();
    let mut alice = ServerWorker::login("enc-alice", &hs, &alice_user, &alice_pass).await;
    let mut cleanup_rooms = Vec::new();

    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        alice.manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat enc {tag}"),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let room_id = opened(&mut alice.events).await.unwrap();
        cleanup_rooms.push(room_id.clone());

        alice.manage(ManageCmd::Info {
            room_id: room_id.clone(),
        });
        let before = info(&mut alice.events, &room_id, |d| {
            d.encrypted == Some(false) && d.settings_power.can_encrypt
        })
        .await;
        assert_eq!(before.encrypted, Some(false));

        alice.manage(ManageCmd::EnableEncryption {
            room_id: room_id.clone(),
        });
        done(&mut alice.events, Change::EnableEncryption).await;

        let after = info(&mut alice.events, &room_id, |d| d.encrypted == Some(true)).await;
        assert_eq!(after.encrypted, Some(true));
    })
    .catch_unwind()
    .await;

    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn joined_ancestor_space_names_orders_dedups_and_skips_left() {
    use super::super::spaces::fake;
    use serde_json::json;

    const TOP: &str = "!top:localhost";
    const NEAR: &str = "!near:localhost";
    const DUP: &str = "!dup:localhost";
    const LEFT: &str = "!left:localhost";
    const CHILD: &str = "!child:localhost";

    let server = fake::Server::start(json!({
        "join": {
            TOP: fake::joined(true, vec![
                fake::state("m.room.name", "", json!({ "name": "Top Org" })),
                fake::state("m.space.child", NEAR, json!({ "via": ["localhost"] })),
            ]),
            NEAR: fake::joined(true, vec![
                fake::state("m.room.name", "", json!({ "name": "Team Room\u{0007}" })),
                fake::state("m.space.child", CHILD, json!({ "via": ["localhost"] })),
            ]),
            DUP: fake::joined(true, vec![
                fake::state("m.room.name", "", json!({ "name": "Team Room" })),
                fake::state("m.space.child", CHILD, json!({ "via": ["localhost"] })),
            ]),
            LEFT: fake::joined(true, vec![
                fake::state("m.room.name", "", json!({ "name": "Left Space" })),
                fake::state("m.space.child", CHILD, json!({ "via": ["localhost"] })),
            ]),
            CHILD: fake::joined(false, vec![]),
        }
    }))
    .await;
    let client = fake::client(&server).await;
    let space_service = SpaceService::new(client.clone()).await;
    let left = LeftRooms::default();
    left.mark(room_id!("!left:localhost"));

    let names =
        joined_ancestor_space_names(&client, &space_service, room_id!("!child:localhost"), &left)
            .await;
    // Direct parent "Team Room" appears before ancestor "Top Org", duplicate
    // "Team Room" is collapsed, and the space marked left is omitted.
    assert_eq!(names, vec!["Team Room", "Top Org"]);
}

/// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
/// `MATRIX_RAT_TEST_PASSWORD`): create a space and a child room, link the room
/// under the space, and verify `ManageCmd::Info` reports the space in
/// `RoomDetails.in_spaces`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn room_info_reports_joined_ancestor_spaces() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    let (hs, alice_user, alice_pass, _, _) = test_server_and_accounts();
    let mut alice = ServerWorker::login("spaces-alice", &hs, &alice_user, &alice_pass).await;
    let mut cleanup_rooms = Vec::new();

    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        let space_name = format!("matrix-rat info space {tag}");
        alice.manage(ManageCmd::CreateSpace {
            request: 1,
            name: space_name.clone(),
            topic: None,
            alias: None,
        });
        let space_id = loop {
            if let ManageEvent::SpaceCreated { request: 1, result } =
                next_manage(&mut alice.events).await
            {
                break result.expect("create space");
            }
        };
        cleanup_rooms.push(space_id.clone());

        // Wait until the sync brings the newly created space into the local store
        // so `EditSpace` sees `is_space() == true` and `RoomState::Joined`.
        alice.manage(ManageCmd::Info {
            room_id: space_id.clone(),
        });
        info(&mut alice.events, &space_id, |d| {
            d.space.is_some() && d.joined == 1
        })
        .await;

        alice.manage(ManageCmd::Create {
            request: 2,
            name: format!("matrix-rat info child {tag}"),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let child_id = opened(&mut alice.events).await.unwrap();
        cleanup_rooms.push(child_id.clone());

        alice.manage(ManageCmd::Info {
            room_id: child_id.clone(),
        });
        let initial = info(&mut alice.events, &child_id, |d| d.joined == 1).await;
        assert!(initial.in_spaces.is_empty(), "{:?}", initial.in_spaces);

        alice.manage(ManageCmd::EditSpace {
            request: 3,
            space_id: space_id.clone(),
            child_id: child_id.clone(),
            edit: SpaceEdit::Add,
        });
        loop {
            if let ManageEvent::SpaceEdited {
                request: 3, result, ..
            } = next_manage(&mut alice.events).await
            {
                result.expect("add child to space");
                break;
            }
        }

        let linked = info(&mut alice.events, &child_id, |d| {
            d.in_spaces.iter().any(|s| s == &space_name)
        })
        .await;
        assert_eq!(linked.in_spaces, vec![space_name]);
    })
    .catch_unwind()
    .await;

    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

/// The answer to the request numbered `wanted` that opens a room.
async fn answer(events: &mut crate::matrix::MatrixEventRx, wanted: u64) -> Result<String, String> {
    loop {
        if let ManageEvent::Opened { request, result } = next_manage(events).await
            && request == wanted
        {
            return result;
        }
    }
}

/// The first room list that is `ready`.
async fn rooms_until(
    events: &mut crate::matrix::MatrixEventRx,
    ready: impl Fn(&[crate::matrix::RoomSummary]) -> bool,
) -> Vec<crate::matrix::RoomSummary> {
    let wait = async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Rooms(rooms) if ready(&rooms) => return rooms,
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(60), wait)
        .await
        .expect("timed out waiting for the room list")
}

/// The rooms of `rooms` the app leaves out of its list as replaced.
fn left_out(rooms: &[crate::matrix::RoomSummary]) -> std::collections::HashSet<String> {
    crate::replaced::superseded(rooms.iter().map(|room| {
        let joined = !matches!(
            room.category,
            crate::matrix::RoomCategory::Invite | crate::matrix::RoomCategory::Knock
        );
        (room.id.as_str(), &room.lineage, joined)
    }))
}

/// Replaced rooms end to end (setup as for the other end-to-end tests): Alice makes
/// a public room and Bob joins it; Bob may not upgrade it, Alice does. Bob's old
/// room then says where it continues (the banner, with its button), and stays in
/// his list until "Go to new room" joins him to the new room, which leads back.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn an_upgraded_room_is_followed_into_its_new_room() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
    let mut alice = ServerWorker::login("upgrade-alice", &hs, &alice_user, &alice_pass).await;
    let mut bob = ServerWorker::login("upgrade-bob", &hs, &bob_user, &bob_pass).await;
    let mut cleanup_rooms = Vec::new();

    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        alice.manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat upgrade {tag}"),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let old = opened(&mut alice.events).await.unwrap();
        cleanup_rooms.push(old.clone());
        alice.manage(ManageCmd::SetJoinRule {
            room_id: old.clone(),
            rule: RoomJoinRule::Public,
            add: Vec::new(),
            remove: Vec::new(),
        });
        done(&mut alice.events, Change::JoinRule).await;
        let server = alice
            .user_id
            .split_once(':')
            .map(|(_, s)| s.to_owned())
            .unwrap();
        bob.manage(ManageCmd::Join {
            request: 2,
            target: old.clone(),
            via: vec![server],
        });
        assert_eq!(opened(&mut bob.events).await.unwrap(), old);

        // Bob may not close the room. Just after his join his client may not have
        // the room's permissions yet: that is said, and asked again until they are
        // there, so that what is checked is his rights, not the timing.
        let mut request = 100;
        let refused = loop {
            bob.manage(ManageCmd::Upgrade {
                request,
                room_id: old.clone(),
            });
            match answer(&mut bob.events, request).await {
                Err(err) if err == crate::manage::PERMISSIONS_NOT_YET && request < 130 => {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    request += 1;
                }
                other => break other,
            }
        };
        assert_eq!(refused, Err(crate::manage::NO_UPGRADE_RIGHTS.to_owned()));

        // Alice may. (Whether a new room is bridged may still be looked up, and her
        // client may not have the room's permissions yet either.)
        let mut request = 10;
        let new = loop {
            alice.manage(ManageCmd::Upgrade {
                request,
                room_id: old.clone(),
            });
            match answer(&mut alice.events, request).await {
                Ok(new) => break new,
                Err(err)
                    if (err.contains("still looking")
                        || err == crate::manage::PERMISSIONS_NOT_YET)
                        && request < 20 =>
                {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    request += 1;
                }
                Err(err) => panic!("{err}"),
            }
        };
        cleanup_rooms.push(new.clone());
        assert_ne!(new, old);

        // Bob's list: the old room says where it continues, and stays while he
        // is not in the new one.
        let rooms = rooms_until(&mut bob.events, |rooms| {
            rooms
                .iter()
                .any(|r| r.id == old && r.lineage.successor.as_deref() == Some(new.as_str()))
        })
        .await;
        let summary = rooms.iter().find(|r| r.id == old).unwrap();
        assert!(summary.lineage.tombstoned);
        let (text, go) = crate::replaced::banner(&summary.lineage, None).unwrap();
        assert!(text.contains("continues in"), "{text}");
        assert!(go);
        assert!(!left_out(&rooms).contains(&old));

        // Closed once: not again (once Alice's client knows it is closed).
        rooms_until(&mut alice.events, |rooms| {
            rooms.iter().any(|r| r.id == old && r.lineage.tombstoned)
        })
        .await;
        alice.manage(ManageCmd::Upgrade {
            request: 21,
            room_id: old.clone(),
        });
        assert_eq!(
            answer(&mut alice.events, 21).await,
            Err(crate::manage::UPGRADED_ALREADY.to_owned())
        );

        // "Go to new room": Bob joins it; then the old room leaves his list, and
        // the new one leads back.
        bob.manage(ManageCmd::FollowTombstone {
            request: 30,
            room_id: old.clone(),
        });
        assert_eq!(answer(&mut bob.events, 30).await, Ok(new.clone()));
        let rooms = rooms_until(&mut bob.events, |rooms| {
            rooms.iter().any(|r| {
                r.id == new
                    && !matches!(r.category, crate::matrix::RoomCategory::Invite)
                    && r.lineage.predecessor.as_deref() == Some(old.as_str())
            })
        })
        .await;
        assert!(left_out(&rooms).contains(&old));
        let summary = rooms.iter().find(|r| r.id == new).unwrap();
        assert!(!summary.lineage.tombstoned);
        assert!(!summary.lineage.predecessor_via.is_empty());
    })
    .catch_unwind()
    .await;

    bob.cleanup(&cleanup_rooms).await;
    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}
