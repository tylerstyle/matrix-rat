use std::time::Duration;

use matrix_sdk::Client;
use serde_json::json;

use super::set_room_display_name;
use crate::matrix::left::testing::BOB;
use crate::matrix::people::tests::{ROOM, asks_for_a_member, error, saying_of_members};
use crate::matrix::spaces::fake::{self, Reply};

/// Our name in the room, changed; or what a user is told whose change this was.
async fn named(client: &Client, name: Option<&str>) -> Result<Option<String>, String> {
    let changed = set_room_display_name(client, ROOM, name.map(str::to_owned)).await;
    changed.map_err(|err| err.or_done("your name was changed"))
}

#[tokio::test]
async fn a_name_in_a_room_changes_nothing_else_of_our_membership() {
    let server = saying_of_members(Reply::Json(
        json!({
            "membership": "join",
            "displayname": "Alice",
            "avatar_url": "mxc://localhost/picture",
            "reason": "for the cheese",
            "join_authorised_via_users_server": BOB,
        })
        .to_string(),
    ))
    .await;
    let client = fake::client(&server).await;
    let applied = named(&client, Some("Al")).await;
    assert_eq!(applied, Ok(Some("Al".to_owned())));
    assert_eq!(
        server.sent_state(ROOM),
        [(
            "m.room.member".to_owned(),
            fake::ME.to_owned(),
            json!({
                "membership": "join",
                "displayname": "Al",
                "avatar_url": "mxc://localhost/picture",
            })
        )]
    );
}

#[tokio::test]
async fn a_name_in_a_room_is_not_sent_without_our_membership_from_the_server() {
    const COULD_NOT: &str = "Could not update your name in this room: ";
    for (answer, why) in [
        (
            error(404, "M_NOT_FOUND", "Event not found."),
            "not found (Event not found.)",
        ),
        (
            error(403, "M_FORBIDDEN", "Not yours."),
            "not allowed (Not yours.)",
        ),
        (
            Reply::Json(r#"{"membership":"leave"}"#.into()),
            "you are not in it.",
        ),
        (
            Reply::Json(r#"{"membership":7}"#.into()),
            "the data for it could not be read",
        ),
    ] {
        let server = saying_of_members(answer).await;
        let client = fake::client(&server).await;
        let said = named(&client, Some("Al")).await.unwrap_err();
        let said = said.strip_prefix(COULD_NOT).unwrap();
        assert!(said.starts_with(why), "{said}");
        assert!(server.sent_state(ROOM).is_empty());
    }
}

#[tokio::test]
async fn a_name_in_a_room_is_given_up_when_the_server_does_not_answer() {
    use crate::matrix::requests::{STEP, TOO_SLOW};

    let server = saying_of_members(Reply::Never).await;
    let client = fake::waiting_client(&server).await;
    // Nothing answers from here on: the clock goes straight to the next limit.
    tokio::time::pause();
    let began = tokio::time::Instant::now();
    let result = tokio::time::timeout(STEP * 10, named(&client, Some("Al")))
        .await
        .expect("waited for ever");
    assert_eq!(
        result,
        Err(format!(
            "Could not update your name in this room: {TOO_SLOW}"
        ))
    );
    assert!(began.elapsed() < STEP + Duration::from_secs(1));
    assert!(server.sent_state(ROOM).is_empty());
}

#[tokio::test]
async fn the_name_to_go_back_to_is_not_waited_for_for_ever() {
    use crate::matrix::requests::{STEP, TOO_SLOW};

    // Clearing a name in a room asks for the account's own first.
    let server = fake::Server::answering(
        json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
        Box::new(|request| {
            if request.path.contains("/profile/") {
                return Some(Reply::Never);
            }
            let member = || Reply::Json(r#"{"membership":"join","displayname":"Al"}"#.into());
            asks_for_a_member(request).then(member)
        }),
    )
    .await;
    let client = fake::waiting_client(&server).await;
    tokio::time::pause();
    let began = tokio::time::Instant::now();
    let result = tokio::time::timeout(STEP * 10, named(&client, None))
        .await
        .expect("waited for ever");
    assert_eq!(
        result,
        Err(format!(
            "Could not update your name in this room: {TOO_SLOW}"
        ))
    );
    assert!(began.elapsed() < STEP + Duration::from_secs(1));
    assert!(server.sent_state(ROOM).is_empty());
}

/// Clearing a name in a room puts the account's own there. Where nobody says which that is,
/// the name stays; an account without one leaves none.
#[tokio::test]
async fn a_name_in_a_room_is_cleared_only_when_the_accounts_own_is_known() {
    let own = |name: Option<&str>| {
        let mut content = json!({ "membership": "join" });
        if let Some(name) = name {
            content["displayname"] = json!(name);
        }
        content
    };
    let could_not = "Could not update your name in this room: not allowed (Not yours.)";
    for (answer, result, sent) in [
        (
            Reply::Json(r#"{"displayname":"Alice"}"#.into()),
            Ok(Some("Alice".to_owned())),
            Some(own(Some("Alice"))),
        ),
        (
            error(404, "M_NOT_FOUND", "No name."),
            Ok(None),
            Some(own(None)),
        ),
        (
            error(403, "M_FORBIDDEN", "Not yours."),
            Err(could_not.to_owned()),
            None,
        ),
    ] {
        let member = Reply::Json(r#"{"membership":"join","displayname":"Al"}"#.into());
        let server = fake::Server::answering(
            json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
            Box::new(move |request| {
                if request.path.contains("/profile/") {
                    Some(answer.clone())
                } else {
                    asks_for_a_member(request).then(|| member.clone())
                }
            }),
        )
        .await;
        let client = fake::client(&server).await;
        assert_eq!(named(&client, None).await, result);
        let went: Vec<_> = server.sent_state(ROOM);
        let went: Vec<_> = went.into_iter().map(|(_, _, content)| content).collect();
        assert_eq!(went, Vec::from_iter(sent), "{result:?}");
    }
}
