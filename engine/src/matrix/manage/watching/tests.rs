use super::{
    Entry, EntryStatus, MemberList, Plan, Sent, build_knock_requests, build_member, entries_agree,
    info_changes, joined_ancestor_space_names, parse_member_events, plan, power_for_room, present,
    raw_knock, role, room_power, sort_raw_knocks, watch,
};
use crate::matrix::MatrixEvent;
use crate::matrix::direct::Door;
use crate::matrix::left::LeftRooms;
use crate::matrix::left::testing::Server;
use crate::matrix::manage::tests::{commands, info, next_manage, unanswered};
use crate::matrix::manage::{
    LARGE_ROOM, LARGE_ROOM_REFETCH, MAX_MEMBERS, ManageCmd, ManageEvent, Manager, MemberRole,
    RoomDetails, join,
};
use crate::matrix::own_lists::DirectChats;
use matrix_sdk::RoomState;
use matrix_sdk::ruma::events::TimelineEventType;
use matrix_sdk::ruma::events::room::member::RoomMemberEvent;
use matrix_sdk::ruma::events::room::power_levels::{RoomPowerLevels, UserPowerLevel};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{Int, RoomId, UInt, UserId, room_id};
use matrix_sdk_ui::spaces::SpaceService;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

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

#[tokio::test(flavor = "multi_thread")]
async fn the_info_of_a_room_we_are_no_longer_in_is_told_so() {
    use crate::matrix::spaces::fake;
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
            Default::default(),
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
    use crate::matrix::spaces::fake;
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
            Default::default(),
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

/// The rules of a server that keeps messages for a day, wherever nothing else is said.
fn a_day() -> String {
    let day = serde_json::json!({ "max_lifetime": 86_400_000 });
    serde_json::json!({ "policies": { "*": day }, "limits": {} }).to_string()
}

/// The members, the addresses and the rules for how long messages are kept are asked for at
/// once, and each is shown when it is there, though the server never answers the others.
#[tokio::test(flavor = "multi_thread")]
async fn each_part_of_a_room_s_info_is_shown_without_the_parts_the_server_does_not_answer() {
    use crate::matrix::spaces::fake;
    const ROOM: &str = "!room:localhost";
    const PARTS: [&str; 3] = ["/members", "/aliases", "/retention/configuration"];

    for answered in PARTS {
        let server = fake::Server::answering(
            serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
            Box::new(move |request| {
                let part = PARTS
                    .into_iter()
                    .find(|part| request.path.ends_with(part))?;
                if part != answered {
                    return Some(fake::Reply::Never);
                }
                Some(fake::Reply::Json(match part {
                    "/members" => {
                        let member = |user: &str| {
                            let mut event = fake::state(
                                "m.room.member",
                                user,
                                serde_json::json!({ "membership": "join" }),
                            );
                            event["sender"] = user.into();
                            event["room_id"] = ROOM.into();
                            event
                        };
                        let members = [member(fake::ME), member("@bob:localhost")];
                        serde_json::json!({ "chunk": members }).to_string()
                    }
                    "/aliases" => serde_json::json!({ "aliases": ["#rats:localhost"] }).to_string(),
                    _ => a_day(),
                }))
            }),
        )
        .await;
        let client = fake::waiting_client(&server).await;
        let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
        manager.handle(ManageCmd::Info {
            room_id: ROOM.into(),
        });
        let there = |d: &RoomDetails| match answered {
            "/members" => d.members.iter().any(|m| m.user_id == "@bob:localhost"),
            "/aliases" => !d.local_aliases.is_empty(),
            _ => d.retention.is_some(),
        };
        let details =
            tokio::time::timeout(Duration::from_secs(30), info(&mut received, ROOM, there))
                .await
                .unwrap_or_else(|_| panic!("{answered} was answered and never shown"));
        // The others are still being asked for: none of them was given up first.
        let list_is_whole = answered == "/members";
        assert_eq!(!details.members_loading, list_is_whole, "{answered}");
        assert_eq!(details.local_aliases_error, None, "{answered}");
        manager.handle(ManageCmd::StopInfo);
    }
}

/// A server that does not know the rules for how long messages are kept is asked for them once
/// in a session, not with every look at a room.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_rules_for_keeping_messages_is_asked_for_them_once() {
    use crate::matrix::spaces::fake;
    const ROOMS: [&str; 2] = ["!one:localhost", "!two:localhost"];
    const RULES: &str = "/retention/configuration";

    let server = fake::Server::answering(
        serde_json::json!({ "join": {
            ROOMS[0]: fake::joined(false, vec![]),
            ROOMS[1]: fake::joined(false, vec![]),
        } }),
        Box::new(|request| {
            // The last to be answered, so that what came of the rules is known by then.
            if request.path.ends_with("/aliases") {
                let aliases = serde_json::json!({ "aliases": ["#rats:localhost"] });
                return Some(fake::Reply::Late(aliases.to_string()));
            }
            request.path.ends_with(RULES).then(|| {
                let unknown = serde_json::json!({ "errcode": "M_UNRECOGNIZED", "error": "No." });
                fake::Reply::Status(404, unknown.to_string())
            })
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
    for room in [ROOMS[0], ROOMS[1], ROOMS[0]] {
        manager.handle(ManageCmd::Info {
            room_id: room.into(),
        });
        let details = info(&mut received, room, |d| !d.local_aliases.is_empty()).await;
        assert_eq!(details.retention, None);
    }
    let asked = server.requests();
    let asked = asked.iter().filter(|request| request.path.ends_with(RULES));
    assert_eq!(asked.count(), 1);
}

/// A room of the space that we are not in has its name only from the server, and so has who is in
/// the space. Both were missing without a word.
#[tokio::test(flavor = "multi_thread")]
async fn the_info_of_a_space_says_without_a_network_why_names_and_members_are_missing() {
    use crate::matrix::spaces::fake;
    const SPACE: &str = "!space:localhost";
    let via = serde_json::json!({ "via": ["localhost"] });
    let child = fake::state("m.space.child", "!else:localhost", via);
    let server = fake::Server::start(serde_json::json!({ "join": {
        SPACE: fake::joined(true, vec![child]),
    } }))
    .await;
    let client = fake::client(&server).await;
    drop(server);
    let settings = client.notification_settings().await;
    let space_service = Arc::new(SpaceService::new(client.clone()).await);
    let (events, mut received) = crate::matrix::matrix_event_channel();
    let (_refresh, changes) = watch::channel(0u64);
    let watcher = tokio::spawn(watch(
        client,
        SPACE.into(),
        events,
        changes,
        Default::default(),
        settings,
        LeftRooms::default(),
        space_service,
        Door::default(),
        Default::default(),
    ));
    let names_error = |details: &RoomDetails| {
        let space = details.space.as_ref();
        space.and_then(|space| space.names_error.clone())
    };
    let details = tokio::time::timeout(
        Duration::from_secs(30),
        info(&mut received, SPACE, |details| {
            details.members_error.is_some() && names_error(details).is_some()
        }),
    )
    .await
    .expect("nothing was said of what is missing");
    watcher.abort();
    assert_eq!(
        details.members_error.as_deref(),
        Some("Could not load the member list: the server could not be reached")
    );
    assert_eq!(
        names_error(&details).as_deref(),
        Some("the server could not be reached")
    );
    // The ID stands there, as nothing better is known.
    let children = &details.space.unwrap().children;
    assert_eq!(children[0].room_id, "!else:localhost");
    assert_eq!(children[0].name, "");
}

/// The server was asked once and did not answer. When every room had its name after all, and another
/// one without came, that one had the old reason, and nobody asked for its name.
#[tokio::test(flavor = "multi_thread")]
async fn the_name_of_a_room_new_in_a_space_is_asked_for_after_one_that_did_not_come() {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use matrix_sdk::config::SyncSettings;
    use serde_json::json;

    use crate::matrix::spaces::fake::{self, Reply};

    const SPACE: &str = "!space:localhost";
    const FIRST: &str = "!a:localhost";
    const SECOND: &str = "!b:localhost";
    let child = |room: &str| fake::state("m.space.child", room, json!({ "via": ["localhost"] }));
    let name = |name: &str| fake::state("m.room.name", "", json!({ "name": name }));
    let joined = json!({ SPACE: fake::joined(true, vec![child(FIRST)]) });
    let rooms = Arc::new(Mutex::new(joined));
    let answers = Arc::new(AtomicBool::new(false));
    let (now, works, syncs) = (rooms.clone(), answers.clone(), AtomicU64::new(0));
    let server = fake::Server::answering(
        json!({}),
        Box::new(move |request| {
            if request.path.ends_with("/sync") {
                let next = format!("s{}", syncs.fetch_add(1, Ordering::SeqCst));
                let joined = now.lock().unwrap().clone();
                let body = json!({ "next_batch": next, "rooms": { "join": joined } });
                Some(Reply::Json(body.to_string()))
            } else if !request.path.ends_with("/hierarchy") {
                None
            } else if works.load(Ordering::SeqCst) {
                let second = json!({
                    "room_id": SECOND,
                    "name": "Beta",
                    "num_joined_members": 1,
                    "world_readable": false,
                    "guest_can_join": false,
                    "join_rule": "public",
                    "children_state": [],
                });
                Some(Reply::Json(json!({ "rooms": [second] }).to_string()))
            } else {
                Some(Reply::Status(400, "{}".to_owned()))
            }
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let settings = client.notification_settings().await;
    let space_service = Arc::new(SpaceService::new(client.clone()).await);
    let (events, mut received) = crate::matrix::matrix_event_channel();
    let (_refresh, changes) = watch::channel(0u64);
    let watcher = tokio::spawn(watch(
        client.clone(),
        SPACE.into(),
        events,
        changes,
        Default::default(),
        settings,
        LeftRooms::default(),
        space_service,
        Door::default(),
        Default::default(),
    ));
    let names_error = |details: &RoomDetails| {
        let space = details.space.as_ref();
        space.and_then(|space| space.names_error.clone())
    };
    let named = |details: &RoomDetails, room: &str| {
        let mut children = details.space.iter().flat_map(|space| &space.children);
        children
            .find(|child| child.room_id == room)
            .map(|child| child.name.clone())
    };
    let going = async {
        let failed = info(&mut received, SPACE, |details| {
            names_error(details).is_some()
        });
        failed.await;
        // We are in the first one now, which gives it its name.
        *rooms.lock().unwrap() = json!({
            FIRST: fake::joined(false, vec![name("Alpha")]),
            SPACE: fake::joined(true, vec![name("Ours")]),
        });
        client.sync_once(SyncSettings::default()).await.unwrap();
        let all = info(&mut received, SPACE, |details| {
            named(details, FIRST).as_deref() == Some("Alpha")
        });
        assert_eq!(names_error(&all.await), None);
        answers.store(true, Ordering::SeqCst);
        *rooms.lock().unwrap() = json!({
            SPACE: fake::joined(true, vec![child(SECOND), name("Ours again")]),
        });
        client.sync_once(SyncSettings::default()).await.unwrap();
        info(&mut received, SPACE, |details| {
            assert_eq!(names_error(details), None, "that was said of the first");
            named(details, SECOND).as_deref() == Some("Beta")
        })
        .await;
    };
    tokio::time::timeout(Duration::from_secs(30), going)
        .await
        .expect("nobody asked for the name of the second room");
    watcher.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_info_of_a_room_left_here_that_looks_joined_is_told_it_is_gone() {
    use crate::matrix::spaces::fake;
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
            Default::default(),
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

#[tokio::test(flavor = "multi_thread")]
async fn joined_ancestor_space_names_orders_dedups_and_skips_left() {
    use crate::matrix::spaces::fake;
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
