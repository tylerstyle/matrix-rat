//! Against a homeserver (`MATRIX_RAT_TEST_HOMESERVER`), with the accounts of the other tests.

use std::panic::AssertUnwindSafe;
use std::time::Duration;

use futures::FutureExt;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::api::client::membership::{forget_room, joined_rooms, leave_room};
use matrix_sdk::ruma::api::client::room::create_room;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedRoomId, RoomId, UserId};
use matrix_sdk::{Client, reqwest};
use serde_json::{Value, json};

use super::{CHILD, apart};
use crate::manage::PERMISSIONS_NOT_YET;
use crate::matrix::manage::tests::{
    ServerWorker, answer, next_manage, rooms_until, test_server_and_accounts,
};
use crate::matrix::manage::{ManageCmd, ManageEvent};
use crate::matrix::{RoomCategory, RoomSummary};

/// Alice's app, a second client of hers that says what the server knows, and Bob.
struct Stage {
    alice: ServerWorker,
    other: Client,
    bob: Client,
    server: String,
    /// What each made, to be left in the end.
    hers: Vec<String>,
    his: Vec<OwnedRoomId>,
}

impl Stage {
    async fn new(tag: &str) -> Self {
        let (server, alice, alice_pass, bob, bob_pass) = test_server_and_accounts();
        let login = async |user: &str, password: &str| {
            let client = Client::builder().homeserver_url(&server).build().await;
            let client = client.unwrap();
            let login = client.matrix_auth().login_username(user, password);
            let login = login.initial_device_display_name("matrix-rat leave test");
            login.send().await.unwrap();
            client
        };
        Self {
            other: login(&alice, &alice_pass).await,
            bob: login(&bob, &bob_pass).await,
            alice: ServerWorker::login(tag, &server, &alice, &alice_pass).await,
            server,
            hers: Vec::new(),
            his: Vec::new(),
        }
    }

    /// Runs `test`, and cleans up whatever came of it.
    async fn run(mut self, test: impl AsyncFnOnce(&mut Self)) {
        let outcome = AssertUnwindSafe(test(&mut self)).catch_unwind().await;
        for room in &self.his {
            let bob = &self.bob;
            let _ = bob.send(leave_room::v3::Request::new(room.clone())).await;
            let _ = bob.send(forget_room::v3::Request::new(room.clone())).await;
        }
        for client in [&self.bob, &self.other] {
            let _ = client.matrix_auth().logout().await;
        }
        self.alice.cleanup(&self.hers).await;
        if let Err(payload) = outcome {
            std::panic::resume_unwind(payload);
        }
    }

    /// Alice makes a room.
    async fn makes_a_room(&mut self, request: u64) -> String {
        self.alice.manage(ManageCmd::Create {
            request,
            name: format!("matrix-rat leaving {request} {}", std::process::id()),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let room = answer(&mut self.alice.events, request).await.unwrap();
        self.hers.push(room.clone());
        room
    }

    /// Alice leaves `room` or declines the invitation to it.
    async fn leaves(&mut self, room: &str) {
        let left = room.to_owned();
        self.alice.manage(ManageCmd::Leave { room_id: left });
        loop {
            let event = next_manage(&mut self.alice.events).await;
            if let ManageEvent::Left { room_id, result } = event
                && room_id == room
            {
                break result.unwrap();
            }
        }
    }

    /// Whether Alice is in each of `rooms`, as the server says.
    async fn is_in<const N: usize>(&self, rooms: [&str; N]) -> [bool; N] {
        let joined = self.other.send(joined_rooms::v3::Request::new()).await;
        let joined = joined.unwrap().joined_rooms;
        rooms.map(|room| joined.iter().any(|there| there.as_str() == room))
    }
}

fn is(rooms: &[RoomSummary], room: &RoomId, invited: bool) -> bool {
    rooms.iter().any(|there| {
        there.id == room.as_str() && matches!(there.category, RoomCategory::Invite) == invited
    })
}

/// Bob's two rooms each say that they continue one of Alice's rooms, and her rooms know nothing
/// of that. She declines the invitation to one, and goes into the other and leaves it: her own
/// rooms stay as they are.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn declining_or_leaving_a_room_leaves_no_other_room() {
    let test = async |stage: &mut Stage| {
        let hers = [stage.makes_a_room(1).await, stage.makes_a_room(2).await];
        let alice = <&UserId>::try_from(stage.alice.user_id.as_str());
        let alice = alice.unwrap().to_owned();
        for older in &hers {
            let mut request = create_room::v3::Request::new();
            let made = json!({ "predecessor": { "room_id": older, "event_id": "$last" } });
            request.creation_content = Some(Raw::new(&made).unwrap().cast_unchecked());
            request.invite = vec![alice.clone()];
            let made = stage.bob.send(request).await.unwrap();
            stage.his.push(made.room_id);
        }
        let his = stage.his.clone();
        let events = &mut stage.alice.events;
        rooms_until(events, |rooms| his.iter().all(|room| is(rooms, room, true))).await;
        stage.alice.manage(ManageCmd::Join {
            request: 3,
            target: his[1].to_string(),
            via: Vec::new(),
        });
        let events = &mut stage.alice.events;
        answer(events, 3).await.unwrap();
        // The new room says so in her list, too.
        let named = Some(hers[1].as_str());
        rooms_until(events, |rooms| {
            let mut rooms = rooms.iter();
            rooms.any(|room| {
                room.id == his[1].as_str() && room.lineage.predecessor.as_deref() == named
            })
        })
        .await;

        let rooms = [hers[0].as_str(), hers[1].as_str(), his[1].as_str()];
        assert_eq!(stage.is_in(rooms).await, [true, true, true], "before");
        stage.leaves(his[0].as_str()).await;
        assert_eq!(
            stage.is_in(rooms).await,
            [true, true, true],
            "after declining"
        );
        stage.leaves(his[1].as_str()).await;
        assert_eq!(
            stage.is_in(rooms).await,
            [true, true, false],
            "after leaving"
        );
    };
    Stage::new("leave-alone").await.run(test).await;
}

/// Alice upgrades a room of hers and leaves the new one: she is in neither after that.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn the_room_before_an_upgrade_goes_along_when_the_new_one_is_left() {
    let test = async |stage: &mut Stage| {
        let old = stage.makes_a_room(1).await;
        let apart = stage.makes_a_room(2).await;
        // Whether a new room is bridged may still be looked up, and her client may not have the
        // room's permissions yet.
        let mut request = 10;
        let new = loop {
            stage.alice.manage(ManageCmd::Upgrade {
                request,
                room_id: old.clone(),
            });
            match answer(&mut stage.alice.events, request).await {
                Ok(new) => break new,
                Err(err)
                    if (err.contains("still looking") || err == PERMISSIONS_NOT_YET)
                        && request < 40 =>
                {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    request += 1;
                }
                Err(err) => panic!("{err}"),
            }
        };
        stage.hers.push(new.clone());
        rooms_until(&mut stage.alice.events, |rooms| {
            let lineage = |id: &str| rooms.iter().find(|room| room.id == id).map(|r| &r.lineage);
            lineage(&new).is_some_and(|new| new.predecessor.as_deref() == Some(old.as_str()))
                && lineage(&old).is_some_and(|old| old.successor.as_deref() == Some(new.as_str()))
        })
        .await;
        let rooms = [new.as_str(), old.as_str(), apart.as_str()];
        assert_eq!(stage.is_in(rooms).await, [true, true, true], "before");
        stage.leaves(&new).await;
        assert_eq!(stage.is_in(rooms).await, [false, false, true]);
        rooms_until(&mut stage.alice.events, |rooms| {
            let there = |id: &str| rooms.iter().any(|room| room.id == id);
            there(&apart) && !there(&new) && !there(&old)
        })
        .await;
    };
    Stage::new("leave-upgraded").await.run(test).await;
}

/// Bob makes a room that says that it came after itself, and invites `whom`.
async fn a_room_after_itself(server: &str, bob: &Client, whom: &str) -> OwnedRoomId {
    let of = bob.user_id().unwrap().server_name();
    let started = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis();
    let local = format!("ring{started}");
    let room = format!("!{local}:{of}");
    // Continuwuity wants to be told the whole id, Tuwunel the part before the server.
    let mut said = Vec::new();
    for asked in [&room, &local] {
        let body = json!({
            "room_id": asked,
            // (In later versions nobody chooses a room's id.)
            "room_version": "11",
            "creation_content": { "predecessor": { "room_id": room, "event_id": "$last" } },
            "invite": [whom],
        });
        let request = reqwest::Client::new()
            .post(format!("{server}/_matrix/client/v3/createRoom"))
            .bearer_auth(bob.access_token().unwrap())
            .header("Content-Type", "application/json")
            .body(body.to_string());
        let made = request.send().await.unwrap().text().await.unwrap();
        let made: Value = serde_json::from_str(&made).unwrap();
        if made["room_id"] == room.as_str() {
            return room.as_str().try_into().unwrap();
        }
        said.push(made);
    }
    panic!("no room with an id that was asked for: {said:?}");
}

/// Does nothing unless [`apart`] asks for it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn child_that_declines_an_invitation_to_a_room_after_itself() {
    if std::env::var(CHILD).as_deref() != Ok("server") {
        return;
    }
    let test = async |stage: &mut Stage| {
        let alice = stage.alice.user_id.clone();
        let room = a_room_after_itself(&stage.server, &stage.bob, &alice).await;
        stage.his.push(room.clone());
        rooms_until(&mut stage.alice.events, |rooms| is(rooms, &room, true)).await;
        let invited = async |stage: &Stage| {
            let settings = SyncSettings::default().timeout(Duration::ZERO);
            stage.other.sync_once(settings).await.unwrap();
            let mut rooms = stage.other.invited_rooms().into_iter();
            rooms.find(|there| there.room_id() == room)
        };
        let before = invited(stage).await.expect("she is invited");
        let named = before.predecessor_room().map(|before| before.room_id);
        assert_eq!(named.as_ref(), Some(&room), "what the invitation says");
        stage.leaves(room.as_str()).await;
        assert!(invited(stage).await.is_none(), "she is still invited");
        println!("declined;");
    };
    Stage::new("leave-ring").await.run(test).await;
}

#[tokio::test]
#[ignore = "needs a local homeserver"]
async fn an_invitation_to_a_room_after_itself_is_declined() {
    let child = "matrix::manage::leaving::tests::server::\
                 child_that_declines_an_invitation_to_a_room_after_itself";
    let said = apart(child, "server", Duration::from_secs(90)).await;
    assert!(said.contains("declined;"), "{said}");
}
