use matrix_sdk::ruma::UserId;

use super::{SingleMemberFetch, fetch_single_member_state};
use crate::matrix::left::testing::BOB;
use crate::matrix::manage::room as resolve_room;
use crate::matrix::people::Membership;
use crate::matrix::people::tests::{ROOM, asks_for_a_member, error, profile_in, saying_of_members};
use crate::matrix::spaces::fake::{self, Reply};

#[tokio::test]
async fn a_person_who_never_was_in_a_room_is_told_from_one_the_server_says_nothing_of() {
    let bob = <&UserId>::try_from(BOB).unwrap();
    for (answer, expected) in [
        (
            Reply::Json(r#"{"membership":"join","displayname":"Bobby"}"#.into()),
            "Bobby",
        ),
        (Reply::Json(r#"{"membership":"leave"}"#.into()), "bob"),
        (error(404, "M_NOT_FOUND", "Event not found."), "not there"),
        (error(404, "M_UNRECOGNIZED", "What?"), "not known"),
        (error(403, "M_FORBIDDEN", "Not yours."), "not known"),
        (Reply::Status(404, "gone fishing".into()), "not known"),
        (Reply::Json("{}".into()), "not known"),
        (
            Reply::Json(r#"{"membership":"join","displayname":7}"#.into()),
            "not known",
        ),
    ] {
        let server = saying_of_members(answer).await;
        let client = fake::client(&server).await;
        let room = resolve_room(&client, ROOM).unwrap();
        let said = match fetch_single_member_state(&room, bob).await {
            SingleMemberFetch::Found(member) => member.display_name,
            SingleMemberFetch::NotFound => "not there".to_owned(),
            SingleMemberFetch::Failed => "not known".to_owned(),
        };
        assert_eq!(said, expected);
        let asked = server.requests();
        let asked = asked.iter().filter(|r| asks_for_a_member(r)).count();
        assert_eq!(asked, 1);
    }
}

/// The details of a person tell three things apart: what they are in the room, that they
/// are not in it, and that nobody could say.
#[tokio::test]
async fn the_details_tell_who_is_not_in_the_room_from_what_is_not_known() {
    use crate::matrix::spaces::fake;

    const PATH: &str = "/state/m.room.member/@bob:localhost";
    let bob = |membership: &str| {
        let content = serde_json::json!({ "membership": membership });
        fake::state("m.room.member", "@bob:localhost", content)
    };
    let server = fake::Server::answering(
        serde_json::json!({
            "join": {
                "!joined:localhost": fake::joined(false, vec![bob("join")]),
                "!banned:localhost": fake::joined(false, vec![bob("ban")]),
                "!removed:localhost": fake::joined(false, vec![bob("leave")]),
                "!never:localhost": fake::joined(false, vec![]),
                "!silent:localhost": fake::joined(false, vec![]),
            },
            "invite": { "!invited:localhost": fake::invited(false) },
            "leave": { "!left:localhost": fake::left(false) },
        }),
        Box::new(|request| match request.path.as_str() {
            "/_matrix/client/v3/profile/@bob:localhost" => {
                Some(fake::Reply::Json(r#"{"displayname":"Bob"}"#.to_owned()))
            }
            path if path.ends_with(PATH) && path.contains("!never:") => {
                let body = r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#;
                Some(fake::Reply::Status(404, body.to_owned()))
            }
            path if path.ends_with(PATH) && path.contains("!silent:") => {
                let body = r#"{"errcode":"M_UNKNOWN","error":"broken"}"#;
                Some(fake::Reply::Status(400, body.to_owned()))
            }
            _ => None,
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let told = async |room: &str| {
        let profile = profile_in(&client, "@bob:localhost", room).await;
        profile.room_member
    };
    for (room, banned) in [("!joined:localhost", false), ("!banned:localhost", true)] {
        let membership = told(room).await;
        let member = membership.member().expect("a member");
        assert_eq!(member.banned, banned, "{room}");
    }
    for room in [
        "!removed:localhost",
        "!never:localhost",
        "!invited:localhost",
        "!left:localhost",
    ] {
        assert!(told(room).await == Membership::Gone, "{room}");
    }
    for room in ["!silent:localhost", "!elsewhere:localhost"] {
        assert!(told(room).await == Membership::Unknown, "{room}");
    }
}

/// The store may have somebody as they were: the server says what they are now. Where it
/// does not answer, the store's word stands.
#[tokio::test]
async fn the_details_say_what_somebody_is_in_the_room_now() {
    use crate::matrix::spaces::fake;

    const BOB: &str = "@bob:localhost";
    // The store has bob as a member with level 0 in all of them.
    const ROOMS: [&str; 5] = [
        "!promoted:localhost",
        "!admin:localhost",
        "!banned:localhost",
        "!removed:localhost",
        "!silent:localhost",
    ];
    let levels = |bob: i64| serde_json::json!({ "users": { fake::ME: 100, BOB: bob } });
    let bob = |membership: &str| serde_json::json!({ "membership": membership });
    let stored = || {
        let bob = fake::state("m.room.member", BOB, bob("join"));
        let levels = fake::state("m.room.power_levels", "", levels(0));
        fake::joined(false, vec![bob, levels])
    };
    let rooms = ROOMS.map(|room| (room.to_owned(), stored()));
    let rooms: serde_json::Map<_, _> = rooms.into_iter().collect();
    let server = fake::Server::answering(
        serde_json::json!({ "join": rooms }),
        Box::new(move |request| {
            let (room, asked) = request.path.split_once("/state/")?;
            let (membership, level) = match room.rsplit('/').next()? {
                "!promoted:localhost" => ("join", 50),
                "!admin:localhost" => ("join", 100),
                "!banned:localhost" => ("ban", 0),
                "!removed:localhost" => ("leave", 0),
                _ => {
                    let body = r#"{"errcode":"M_UNKNOWN","error":"broken"}"#;
                    return Some(fake::Reply::Status(400, body.to_owned()));
                }
            };
            let content = match asked.starts_with("m.room.power_levels") {
                true => levels(level),
                false => bob(membership),
            };
            Some(fake::Reply::Json(content.to_string()))
        }),
    )
    .await;
    let client = fake::client(&server).await;
    // Their level and whether they are banned, how many admins there are, and whether the
    // room is one of those shared with them.
    for (room, member, admins, shared) in [
        ("!promoted:localhost", Some((50, false)), 1, true),
        ("!admin:localhost", Some((100, false)), 2, true),
        ("!banned:localhost", Some((0, true)), 1, false),
        ("!removed:localhost", None, 0, false),
        ("!silent:localhost", Some((0, false)), 1, true),
    ] {
        let profile = profile_in(&client, BOB, room).await;
        let told = profile.room_member.member();
        assert_eq!(told.map(|m| (m.power_level, m.banned)), member, "{room}");
        assert_eq!(profile.admin_count, admins, "{room}");
        let mut rooms = profile.shared_rooms.iter();
        assert_eq!(rooms.any(|one| one.room_id == room), shared, "{room}");
    }
}
