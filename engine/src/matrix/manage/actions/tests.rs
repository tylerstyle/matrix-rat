use super::{
    Chat, direct_chat, join, levels_or_why, notification_mode, noting_time, suggested_version,
    via_names,
};
use crate::matrix::MatrixEvent;
use crate::matrix::left::LeftRooms;
use crate::matrix::left::testing::{BOB, Server};
use crate::matrix::manage::tests::{commands, is_answer, next_manage, told, unanswered};
use crate::matrix::manage::{ALONE, ManageCmd, ManageEvent, Manager, NotifyLevel, VIA_MAX};
use crate::matrix::own_lists::DirectChats;
use crate::matrix::requests::STEP;
use matrix_sdk::Client;
use matrix_sdk::notification_settings::RoomNotificationMode;
use matrix_sdk::ruma::events::room::power_levels::RoomPowerLevels;
use matrix_sdk::ruma::room_id;
use matrix_sdk_ui::spaces::SpaceService;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, watch};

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
            "Could not change the notifications: the server did not answer or did not take it; \
             try again in a moment",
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
    let left = LeftRooms::default();
    assert_eq!(chat_with_bob(&client, &left).await, Some(chat.to_string()));
    // Left, and looking joined still: there is no chat with Bob (and one would be
    // made, were it asked for).
    left.mark(chat);
    assert_eq!(chat_with_bob(&client, &left).await, None);
}

/// The direct chat with Bob that is there.
async fn chat_with_bob(client: &Client, left: &LeftRooms) -> Option<String> {
    let direct = DirectChats::default();
    match direct_chat(client, left, &direct, BOB, false).await {
        Ok(Some(Chat::There(id))) => Some(id),
        Ok(None) => None,
        Ok(Some(Chat::New(..))) => panic!("one was made"),
        Err(why) => panic!("{}", why.could_not()),
    }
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
    let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
    manager.handle(ManageCmd::DirectChat {
        request: 1,
        user_id: BOB.to_owned(),
        create: true,
    });
    match next_manage(&mut received).await {
        ManageEvent::Opened { result, .. } => assert_eq!(result, Ok(inviting::ROOM.to_owned())),
        other => panic!("{other:?}"),
    }
    inviting::say(&room, "hello Bob").await;
    assert_eq!(inviting::count(&server, inviting::is_to_device), 1);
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
    let left = LeftRooms::default();
    left.mark(chat);
    assert_eq!(chat_with_bob(&client, &left).await, Some(chat.to_string()));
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

/// The user would do it a second time, or think that they are still in the room. (Each of these
/// steps ends sooner than the time a command gets in all; here a command gets less.)
#[tokio::test]
async fn a_change_is_told_as_made_though_what_follows_it_is_never_answered() {
    use crate::matrix::spaces::SpaceEdit;
    use crate::matrix::spaces::fake::{self, Reply, Request};

    type Silent = fn(&Request) -> bool;
    let leaves: Silent = |request| request.path.ends_with("/forget");
    let edits: Silent = |request| request.path.contains("/state/m.space.parent/");
    let starts: Silent = |request| request.path.ends_with("/members");
    let commands_and_silent = [
        (
            ManageCmd::Leave {
                room_id: CHAT.to_owned(),
            },
            leaves,
        ),
        (
            ManageCmd::EditSpace {
                request: 1,
                space_id: "!space:localhost".to_owned(),
                child_id: CHAT.to_owned(),
                edit: SpaceEdit::Add,
            },
            edits,
        ),
        (
            ManageCmd::DirectChat {
                request: 2,
                user_id: BOB.to_owned(),
                create: true,
            },
            starts,
        ),
    ];
    let mut all = Vec::new();
    for (command, silent) in commands_and_silent {
        let name = command.name();
        let rooms = serde_json::json!({ "join": {
            CHAT: fake::joined(false, Vec::new()),
            "!space:localhost": fake::joined(true, Vec::new()),
        } });
        let answer = move |request: &Request| {
            if request.path.ends_with("/createRoom") {
                let room = serde_json::json!({ "room_id": "!new:localhost" });
                return Some(Reply::Json(room.to_string()));
            }
            silent(request).then_some(Reply::Never)
        };
        let server = fake::Server::answering(rooms, Box::new(answer)).await;
        let (client, inside) = fake::own_client(&server, None).await;
        let (manager, mut received) = commands(&client, &LeftRooms::default()).await;
        let mut manager = manager.with_crypto(inside);
        manager.task_budget = Duration::from_secs(10);
        let (event, _) = unanswered(&server, &mut manager, &mut received, command, silent).await;
        let result = match event {
            ManageEvent::Left { result, .. } | ManageEvent::SpaceEdited { result, .. } => result,
            ManageEvent::Opened { result, .. } => result.map(|_| ()),
            other => panic!("{other:?}"),
        };
        all.extend(result.err().map(|why| (name, why)));
        manager.stop();
    }
    assert!(all.is_empty(), "told as failed: {all:?}");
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

/// A command's future lies on the worker's stack as it begins, more than once. The SDK's joining is
/// some 5.6 KB, but whatever takes it by value and waits for it holds it twice, and so does the next
/// one around that: without the heap this one was 22 KB, and with one step more 40 KB.
#[tokio::test]
async fn joining_a_room_is_a_small_future() {
    const BUDGET: usize = 8 * 1024;
    // Only measured: nothing is polled, so nothing is asked of the server.
    let client = Client::builder().homeserver_url("http://127.0.0.1:1");
    let client = client.build().await.unwrap();
    let (left, direct) = (LeftRooms::default(), DirectChats::default());
    let size = std::mem::size_of_val(&join(&client, &left, &direct, "!a:localhost", &[]));
    assert!(
        size <= BUDGET,
        "{size} bytes: is the SDK's joining on the heap?"
    );
}
