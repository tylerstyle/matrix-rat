use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use matrix_sdk::ruma::RoomId;
use matrix_sdk::{Client, Room, RoomState};
use serde_json::{Value, json};

use super::join;
use crate::matrix::invite::tests::{BOB, ROOM, count, error, is_members};
use crate::matrix::invited;
use crate::matrix::own_lists::DirectChats;
use crate::matrix::spaces::fake::{self, Reply};

/// An invitation to a direct chat, on a server that lets us in and then refuses the note
/// that it is one.
async fn invited_to_a_chat(join: Option<(u16, &'static str)>) -> (fake::Server, Client, Room) {
    let stripped = |kind: &str, key: &str, content: Value| json!({ "type": kind, "state_key": key, "sender": BOB, "content": content });
    let server = fake::Server::answering(
        json!({ "invite": { ROOM: { "invite_state": { "events": [
            stripped("m.room.create", "", json!({ "creator": BOB, "room_version": "10" })),
            stripped("m.room.member", BOB, json!({ "membership": "join" })),
            stripped(
                "m.room.member",
                fake::ME,
                json!({ "membership": "invite", "is_direct": true }),
            ),
        ] } } } }),
        Box::new(move |request| {
            if request.method == "PUT" && request.path.contains("/account_data/") {
                return Some(error(400, "M_UNKNOWN"));
            }
            if is_members(request) {
                return Some(Reply::Json(json!({ "chunk": [] }).to_string()));
            }
            (request.method == "POST" && request.path.contains("/join")).then(|| match join {
                Some((status, errcode)) => error(status, errcode),
                None => Reply::Json(json!({ "room_id": ROOM }).to_string()),
            })
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
    assert_eq!(room.state(), RoomState::Invited);
    (server, client, room)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_accepted_is_no_failure_when_only_what_follows_fails() {
    let (server, _client, room) = invited_to_a_chat(None).await;
    let direct = DirectChats::default();
    assert!(matches!(join(&room, &direct).await, Ok(Ok(()))));
    assert_eq!(room.state(), RoomState::Joined);
    // What followed did fail: else this test shows nothing.
    assert!(
        count(&server, |r| r.method == "PUT"
            && r.path.contains("/account_data/"))
            > 0
    );
    // The same by the room's address.
    let (_server, client, _room) = invited_to_a_chat(None).await;
    let left = crate::matrix::left::LeftRooms::default();
    assert_eq!(
        crate::matrix::manage::join(&client, &left, &direct, ROOM, &[])
            .await
            .map_err(crate::matrix::manage::Failed::could_not),
        Ok(ROOM.to_owned())
    );
    // One that is refused is a failure as before.
    let (_server, _client, room) = invited_to_a_chat(Some((403, "M_FORBIDDEN"))).await;
    assert!(matches!(join(&room, &direct).await, Ok(Err(_))));
}

/// The SDK has a room among the invitations before it can say who invited. Nobody gets in in
/// between, by the invitation or by the room's address: the keys to past messages are taken from
/// whoever invited, if that is known by then.
#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_is_accepted_once_it_says_who_it_is_from() {
    for by_address in [false, true] {
        let syncs = AtomicUsize::new(0);
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                if request.path.ends_with("/sync") {
                    let sync = syncs.fetch_add(1, Ordering::SeqCst);
                    let mut invited = fake::invited(false);
                    let events = invited["invite_state"]["events"].as_array_mut().unwrap();
                    events.push(json!({
                        "type": "m.room.member", "state_key": BOB, "sender": BOB,
                        "content": { "membership": "join" },
                    }));
                    if sync == 0 {
                        events.retain(|event| event["state_key"] != fake::ME);
                    }
                    let rooms = json!({ "invite": { ROOM: invited } });
                    let news = json!({ "next_batch": format!("s{sync}"), "rooms": rooms });
                    return Some(Reply::Json(news.to_string()));
                }
                (request.method == "POST" && request.path.contains("/join"))
                    .then(|| Reply::Json(json!({ "room_id": ROOM }).to_string()))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
        assert_eq!(room.state(), RoomState::Invited);
        assert!(invited::read_one(&room).await.is_none());

        let direct = DirectChats::default();
        let accept = async {
            if by_address {
                let left = crate::matrix::left::LeftRooms::default();
                let joined = crate::matrix::manage::join(&client, &left, &direct, ROOM, &[]);
                assert!(joined.await.is_ok());
            } else {
                assert!(matches!(join(&room, &direct).await, Ok(Ok(()))));
            }
        };
        let hear = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let asked = count(&server, |r| r.path.contains("/join"));
            assert_eq!(asked, 0, "by address: {by_address}");
            client.sync_once(Default::default()).await.unwrap();
        };
        tokio::join!(accept, hear);
        assert_eq!(room.state(), RoomState::Joined);
        let from = client.get_pending_key_bundle_details_for_room(room.room_id());
        assert!(from.await.unwrap().is_some(), "by address: {by_address}");
    }
}

/// An invitation that never says who it is from is waited for only so long.
#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_that_cannot_be_read_holds_nobody_up_for_long() {
    let mut nameless = fake::invited(false);
    let events = nameless["invite_state"]["events"].as_array_mut().unwrap();
    events.retain(|event| event["state_key"] != fake::ME);
    let server = fake::Server::start(json!({ "invite": { ROOM: nameless } })).await;
    let client = fake::client(&server).await;
    let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
    assert!(invited::read_one(&room).await.is_none());
    let wait = invited::readable(&room, Duration::from_millis(50));
    let long = Duration::from_secs(20);
    assert!(tokio::time::timeout(long, wait).await.is_ok());
}
