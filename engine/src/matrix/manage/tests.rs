mod server;

use super::actions::explain_notify;
use super::*;
use crate::matrix::access::RoomGuestAccess;
use crate::matrix::invite::PastShared;
use crate::matrix::left::LeftRooms;
use crate::matrix::left::testing::Server;
use crate::matrix::spaces::SpaceEdit;
use crate::matrix::{MatrixCmd, spawn};
use crate::paths::Paths;
use matrix_sdk::ruma::events::room::history_visibility::HistoryVisibility;
use matrix_sdk::ruma::events::room::join_rules::JoinRule;
use matrix_sdk::ruma::room_id;
use matrix_sdk::{NotificationSettingsError, RoomState};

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
    manager.answer(
        "manage::test_hold",
        Limit::asks(TASK_BUDGET),
        |result| ManageEvent::Opened { request: 1, result },
        "unexpected",
        async move {
            let _held = held;
            std::future::pending::<Result<String, Failed>>().await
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

/// The popup that waits for a command is told when the command panics.
#[tokio::test]
async fn a_command_that_panics_is_answered_with_its_failure() {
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
    manager.answer(
        "manage::join",
        Limit::changes(TASK_BUDGET, "you joined the room"),
        |result| ManageEvent::Opened {
            request: 55,
            result,
        },
        "Could not join the room.",
        async { panic!("a secret name") as Result<String, Failed> },
    );
    let ev = tokio::time::timeout(Duration::from_secs(2), received.recv())
        .await
        .expect("timed out waiting for manage fallback")
        .expect("events closed");
    assert!(matches!(
        ev,
        MatrixEvent::Manage(ManageEvent::Opened {
            request: 55,
            result: Err(text),
        }) if text == "Could not join the room."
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
        manager.answer(
            "manage::direct_chat",
            limit,
            |result| ManageEvent::Opened {
                request: 56,
                result,
            },
            "Could not open the chat.",
            std::future::pending::<Result<String, Failed>>(),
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

/// The change is made by then, and the user would do it a second time.
#[tokio::test]
async fn a_change_that_was_made_is_told_so_whatever_becomes_of_what_follows_it() {
    let client = crate::matrix::left::testing::Server::default()
        .client()
        .await;
    let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
    manager.task_budget = Duration::from_millis(200);
    let stuck: futures::future::BoxFuture<'static, ()> = Box::pin(std::future::pending());
    let panics: futures::future::BoxFuture<'static, ()> =
        Box::pin(async { panic!("a secret name") });
    for rest in [stuck, panics] {
        manager.answer_then(
            "manage::leave",
            "manage::after_leaving",
            Limit::changes(TASK_BUDGET, "you left the room"),
            |result| ManageEvent::Opened {
                request: 57,
                result,
            },
            "Could not leave the room.",
            async move { Ok::<_, Failed>(("!left:localhost".to_owned(), rest)) },
        );
        let event = tokio::time::timeout(Duration::from_secs(5), received.recv())
            .await
            .expect("the popup would wait for ever");
        assert!(matches!(
            event,
            Some(MatrixEvent::Manage(ManageEvent::Opened {
                request: 57,
                result: Ok(_)
            }))
        ));
    }
    assert!(received.try_recv().is_err(), "told once");
}

/// The room commands of a session with `client`, and what they answer.
pub(in crate::matrix) async fn commands(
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
pub(super) fn is_answer(event: &ManageEvent) -> bool {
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

pub(in crate::matrix) async fn next_manage(
    events: &mut crate::matrix::MatrixEventRx,
) -> ManageEvent {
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

pub(super) async fn left(events: &mut crate::matrix::MatrixEventRx, wanted: &str) {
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
pub(super) async fn info(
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

/// The info does not wait for what the store says, which may take long, and the app is told.
#[tokio::test]
async fn the_open_info_looks_again_after_a_change_of_rights_though_they_are_never_read() {
    use crate::matrix::spaces::fake;

    const ROOM: &str = "!room:localhost";
    let rooms = serde_json::json!({ "join": { ROOM: fake::joined(false, Vec::new()) } });
    let server = fake::Server::start(rooms).await;
    let client = fake::client(&server).await;
    let room = client.get_room(ROOM.try_into().unwrap()).unwrap();
    let (events, mut received) = crate::matrix::matrix_event_channel();
    let refresh = Refresh::new();
    let mut looks = refresh.watch(ROOM);
    drop(rights_changed(&refresh, events.clone(), room.clone()));
    assert!(looks.has_changed().unwrap());
    assert!(received.try_recv().is_err());

    let _ = looks.borrow_and_update();
    rights_changed(&refresh, events, room).await;
    assert!(looks.has_changed().unwrap());
    assert!(matches!(
        received.try_recv(),
        Ok(MatrixEvent::RoomPower { room_id, .. }) if room_id == ROOM
    ));
}

#[tokio::test]
async fn a_changed_role_and_changed_permissions_have_the_open_info_look_again() {
    use crate::matrix::spaces::fake;

    let levels = serde_json::json!({ "users": { fake::ME: 100, "@bob:localhost": 0 } });
    let server = with_levels(levels.clone(), levels).await;
    let client = fake::client(&server).await;
    let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
    let mut looks = manager.refresh.watch("!room:localhost");
    let permissions = set_permissions(RoomPermissions::default(), |next| next.invite = 50);
    for command in [set_role("@bob:localhost", 50), permissions] {
        let name = command.name();
        manager.handle(command);
        assert_eq!(answered(&mut received).await, Ok(()), "{name}");
        assert!(looks.has_changed().unwrap(), "{name}");
        let _ = looks.borrow_and_update();
    }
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

/// The answer to the request numbered `wanted` that opens a room.
pub(super) async fn answer(
    events: &mut crate::matrix::MatrixEventRx,
    wanted: u64,
) -> Result<String, String> {
    loop {
        if let ManageEvent::Opened { request, result } = next_manage(events).await
            && request == wanted
        {
            return result;
        }
    }
}
