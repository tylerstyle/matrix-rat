use matrix_sdk::ruma::{UserId, room_id};

use super::{fetch_user_profile, find_member_avatar, find_member_profile};
use crate::matrix::direct::Door;
use crate::matrix::left::LeftRooms;
use crate::matrix::left::testing::{BOB, BOB_PICTURE, Server};
use crate::matrix::people::Membership;
use crate::matrix::people::in_room::{OnServer, context_room_info};
use crate::matrix::people::own_names::OwnRoomNames;
use crate::matrix::people::own_profile::load_own_profile;
use crate::matrix::people::shared_checks::{MemberSyncCooldown, SharedRoomChecks};
use crate::matrix::people::shared_rooms::collect_shared_rooms;
use crate::matrix::spaces::fake::{self, Reply};

#[tokio::test]
async fn a_room_left_here_is_not_a_room_shared_with_anyone() {
    let room = room_id!("!gone:localhost");
    let client = Server {
        joined: vec![room.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let bob = <&UserId>::try_from(BOB).unwrap();
    let door = Door::default();
    let cooldown = MemberSyncCooldown::default();
    let checks = SharedRoomChecks::default();
    let names = OwnRoomNames::default();
    let left = LeftRooms::default();
    let shared = collect_shared_rooms(&client, &left, bob, None, &cooldown, &checks).await;
    assert_eq!(shared.rooms.len(), 1);
    let (name, avatar) = find_member_profile(&client, &left, &checks, bob, None).await;
    assert_eq!(name.as_deref(), Some("bob"));
    assert_eq!(avatar.as_deref(), Some(BOB_PICTURE));
    assert_eq!(
        find_member_avatar(&client, &left, &checks, bob, None)
            .await
            .as_deref(),
        Some(BOB_PICTURE)
    );
    let in_room = find_member_avatar(&client, &left, &checks, bob, Some(room.as_str())).await;
    assert_eq!(in_room.as_deref(), Some(BOB_PICTURE));
    let own = load_own_profile(&client, &left, &names).await;
    assert!(own.room_names.contains_key(room.as_str()));
    let now = OnServer::default();
    let context = context_room_info(&client, &left, room.as_str(), bob, now, &names, &door).await;
    assert!(context.shared_room.is_some());

    left.mark(room);
    let shared = collect_shared_rooms(&client, &left, bob, None, &cooldown, &checks).await;
    assert!(shared.rooms.is_empty());
    assert!(!shared.incomplete, "nothing left to ask about either");
    assert_eq!(
        find_member_profile(&client, &left, &checks, bob, None).await,
        (None, None)
    );
    assert_eq!(
        find_member_avatar(&client, &left, &checks, bob, None).await,
        None
    );
    let in_room = find_member_avatar(&client, &left, &checks, bob, Some(room.as_str())).await;
    assert_eq!(in_room, None);
    let own = load_own_profile(&client, &left, &names).await;
    assert!(own.room_names.is_empty());
    let now = OnServer::default();
    let context = context_room_info(&client, &left, room.as_str(), bob, now, &names, &door).await;
    assert!(context.shared_room.is_none() && context.member == Membership::Gone);
}

/// What somebody is called in a room that they have left is not what they are called.
#[tokio::test(flavor = "multi_thread")]
async fn the_name_from_a_room_that_they_have_left_is_not_used() {
    const BOB: &str = "@bob:localhost";
    let member = |membership: &str, name: &str| {
        serde_json::json!({
            "membership": membership, "displayname": name, "avatar_url": "mxc://localhost/bob",
        })
    };
    let was_there = fake::state("m.room.member", BOB, member("join", "Old Bob"));
    let is_there = fake::state("m.room.member", BOB, member("join", "Bob"));
    let rooms = serde_json::json!({
        "!a_left:localhost": fake::joined(false, vec![was_there]),
        "!still:localhost": fake::joined(false, vec![is_there]),
    });
    for (still, name) in [("join", Some("New Bob")), ("leave", None)] {
        let server = fake::Server::answering(
            serde_json::json!({ "join": rooms }),
            Box::new(move |request| {
                let (room, _) = request.path.split_once("/state/m.room.member/")?;
                let now = match room.rsplit('/').next()? {
                    "!still:localhost" => still,
                    _ => "leave",
                };
                Some(Reply::Json(member(now, "New Bob").to_string()))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let left = LeftRooms::default();
        let cooldown = MemberSyncCooldown::default();
        let checks = SharedRoomChecks::default();
        let target = <&UserId>::try_from(BOB).unwrap();
        let found = collect_shared_rooms(&client, &left, target, None, &cooldown, &checks).await;
        assert_eq!(found.member_name.as_deref(), name, "{still}");
        // Nor is it where nothing else has a name: not as the server is asked, and not
        // while its answer is remembered.
        let names = OwnRoomNames::default();
        for checks in [SharedRoomChecks::default(), checks] {
            let look = fetch_user_profile(&client, &left, BOB, None, &names, &cooldown, &checks);
            let profile = look.await.unwrap();
            assert_eq!(profile.display_name.as_deref(), name, "{still}");
            assert_eq!(profile.avatar.is_some(), name.is_some(), "{still}");
        }
    }
}

/// The same once the store knows that they have left. But in the room that they are looked up
/// in, their messages have the name and the picture that they had there.
#[tokio::test(flavor = "multi_thread")]
async fn somebody_who_left_has_the_name_from_there_only_where_they_are_looked_up_there() {
    const BOB: &str = "@bob:localhost";
    const PICTURE: &str = "mxc://localhost/bob";
    for membership in ["leave", "ban"] {
        let gone = serde_json::json!({
            "membership": membership, "displayname": "Old Bob", "avatar_url": PICTURE,
        });
        let left_it = fake::state("m.room.member", BOB, gone);
        let rooms = serde_json::json!({
            "!a_left:localhost": fake::joined(false, vec![left_it]),
        });
        let server = fake::Server::start(serde_json::json!({ "join": rooms })).await;
        let client = fake::client(&server).await;
        let left = LeftRooms::default();
        let names = OwnRoomNames::default();
        let cooldown = MemberSyncCooldown::default();
        for (room, known) in [(None, false), (Some("!a_left:localhost"), true)] {
            let checks = SharedRoomChecks::default();
            let look = fetch_user_profile(&client, &left, BOB, room, &names, &cooldown, &checks);
            let profile = look.await.unwrap();
            let name = known.then_some("Old Bob");
            assert_eq!(profile.display_name.as_deref(), name, "{membership}");
            let picture = known.then_some(PICTURE);
            assert_eq!(profile.avatar.as_deref(), picture, "{membership}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_user_profile_uses_shared_room_member_name_when_remote_profile_is_empty() {
    use crate::matrix::spaces::fake;

    let server = fake::Server::answering(
        serde_json::json!({ "join": {
            "!shared:localhost": fake::joined(false, vec![]),
        } }),
        Box::new(|req| {
            if req.method == "GET" && req.path == "/_matrix/client/v3/profile/@bob:localhost" {
                Some(fake::Reply::Json("{}".to_owned()))
            } else if req.method == "GET"
                && req.path
                    == "/_matrix/client/v3/rooms/!shared:localhost/state/m.room.member/@bob:localhost"
            {
                Some(fake::Reply::Json(
                    r#"{"membership":"join","displayname":"Bob Shared"}"#.to_owned(),
                ))
            } else {
                None
            }
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    let names = OwnRoomNames::default();
    let cooldown = MemberSyncCooldown::default();
    let checks = SharedRoomChecks::default();

    let profile = fetch_user_profile(
        &client,
        &left,
        "@bob:localhost",
        None,
        &names,
        &cooldown,
        &checks,
    )
    .await
    .unwrap();
    assert_eq!(profile.display_name.as_deref(), Some("Bob Shared"));
    assert!(
        profile
            .shared_rooms
            .iter()
            .any(|r| r.room_id == "!shared:localhost")
    );
    let state_requests = || {
        server
            .requests()
            .into_iter()
            .filter(|r| r.method == "GET" && r.path.contains("/state/m.room.member/"))
            .count()
    };
    assert_eq!(state_requests(), 1);

    // Popup 2 hits SharedRoomChecks and still preserves the remembered display name.
    let profile2 = fetch_user_profile(
        &client,
        &left,
        "@bob:localhost",
        None,
        &names,
        &cooldown,
        &checks,
    )
    .await
    .unwrap();
    assert_eq!(profile2.display_name.as_deref(), Some("Bob Shared"));
    assert!(
        profile2
            .shared_rooms
            .iter()
            .any(|r| r.room_id == "!shared:localhost")
    );
    assert_eq!(state_requests(), 1);
}

#[tokio::test]
async fn fetch_user_profile_excludes_joined_spaces_from_shared_rooms() {
    use crate::matrix::spaces::fake;

    let bob_member = serde_json::json!({
        "type": "m.room.member",
        "state_key": "@bob:localhost",
        "sender": "@bob:localhost",
        "event_id": "$bob_in_space",
        "origin_server_ts": 1,
        "content": { "membership": "join", "displayname": "Bob In Space" }
    });
    let server = fake::Server::answering(
        serde_json::json!({ "join": {
            "!space:localhost": fake::joined(true, vec![bob_member]),
            "!room:localhost": fake::joined(false, vec![]),
        } }),
        Box::new(|req| {
            if req.method == "GET" && req.path == "/_matrix/client/v3/profile/@bob:localhost" {
                Some(fake::Reply::Json("{}".to_owned()))
            } else if req.method == "GET"
                && req.path
                    == "/_matrix/client/v3/rooms/!room:localhost/state/m.room.member/@bob:localhost"
            {
                Some(fake::Reply::Json(r#"{"membership":"join"}"#.to_owned()))
            } else {
                None
            }
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    let names = OwnRoomNames::default();
    let cooldown = MemberSyncCooldown::default();
    let checks = SharedRoomChecks::default();

    // M8 Pass 1: cached member in joined space contributes fallback display name,
    // while the space itself MUST NOT appear in shared_rooms.
    let profile = fetch_user_profile(
        &client,
        &left,
        "@bob:localhost",
        None,
        &names,
        &cooldown,
        &checks,
    )
    .await
    .unwrap();
    assert_eq!(profile.display_name.as_deref(), Some("Bob In Space"));
    assert!(
        profile
            .shared_rooms
            .iter()
            .all(|r| r.room_id != "!space:localhost"),
        "joined space leaked into shared_rooms: {:?}",
        profile.shared_rooms
    );
    assert!(
        profile
            .shared_rooms
            .iter()
            .any(|r| r.room_id == "!room:localhost")
    );

    // M8 context_room_info: opening a member from Space Info (`room_id = Some("!space:localhost")`)
    // MUST also exclude the space from shared_rooms.
    let from_space = fetch_user_profile(
        &client,
        &left,
        "@bob:localhost",
        Some("!space:localhost"),
        &names,
        &cooldown,
        &checks,
    )
    .await
    .unwrap();
    assert!(
        from_space
            .shared_rooms
            .iter()
            .all(|r| r.room_id != "!space:localhost"),
        "context space leaked into shared_rooms: {:?}",
        from_space.shared_rooms
    );
}
