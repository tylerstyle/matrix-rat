use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::serde::Raw;
use serde_json::json;

use crate::matrix::MatrixEvent;

/// Server-backed check proving that:
/// 1. Opening an already-bridged encrypted room whose `m.bridge` state event is older
///    than `SyncService`'s `room_list_timeline_limit` (20) retrieves `["Signal"]` via
///    the one-shot MSC4186 room subscription (not from initial room-list sync/store).
/// 2. Adding a live `uk.half-shot.bridge` event updates the room to both networks.
/// 3. Clearing the first `m.bridge` key with `{}` removes `"Signal"` while keeping the
///    second network.
#[cfg(not(target_family = "wasm"))]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn bridge_state_fetched_on_open_and_updated_live_against_server() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    use matrix_sdk::ruma::events::{AnyStateEventContent, InitialStateEvent};

    use super::super::MatrixCmd;
    use super::super::manage::tests::{ServerWorker, test_server_and_accounts};

    let (hs, alice_user, alice_pass, bob_user, _) = test_server_and_accounts();
    let helper = Client::builder().homeserver_url(&hs).build().await.unwrap();
    helper
        .matrix_auth()
        .login_username(&alice_user, &alice_pass)
        .initial_device_display_name("matrix-rat bridge test helper")
        .send()
        .await
        .unwrap();

    let server_name = helper
        .user_id()
        .expect("helper logged in")
        .server_name()
        .to_owned();
    let bob_local = bob_user
        .strip_prefix('@')
        .unwrap_or(&bob_user)
        .split(':')
        .next()
        .unwrap_or("bob");
    let bob_mxid = format!("@{bob_local}:{server_name}");

    let mut create = CreateRoom::new();
    create.name = Some(format!("matrix-rat bridge {}", std::process::id()));
    create.initial_state = vec![
        InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
    ];
    let helper_room = helper
        .create_room(create)
        .await
        .expect("create encrypted room");
    let room_id = helper_room.room_id().to_string();
    let cleanup_rooms = vec![room_id.clone()];
    let mut alice_worker: Option<ServerWorker> = None;

    let outcome = AssertUnwindSafe(async {
        helper
            .sync_once(SyncSettings::default())
            .await
            .expect("sync helper");

        let signal_raw: Raw<AnyStateEventContent> = Raw::from_json_string(
            json!({
                "bridgebot": bob_mxid,
                "protocol": { "id": "signal", "displayname": "Signal" }
            })
            .to_string(),
        )
        .unwrap();
        helper_room
            .send_state_event_raw("m.bridge", "test://signal/1", signal_raw)
            .await
            .expect("send m.bridge");

        // Push m.bridge strictly past SyncService's room_list_timeline_limit (20) so
        // initial sliding sync delivers it in neither required_state nor timeline.
        for i in 0..25 {
            helper_room
                .send(RoomMessageEventContent::text_plain(format!("pad-{i:02}")))
                .await
                .expect("send padding message");
        }

        alice_worker =
            Some(ServerWorker::login("bridge-alice", &hs, &alice_user, &alice_pass).await);
        let alice = alice_worker.as_mut().expect("worker logged in");

        // Wait for the room to appear in Rooms and for initial sync to catch up.
        // No RoomBridges(["Signal"]) may arrive before the room is opened.
        let mut saw_room = false;
        let mut caught_up = false;
        tokio::time::timeout(Duration::from_secs(30), async {
            while !(saw_room && caught_up) {
                match alice.events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms) if rooms.iter().any(|r| r.id == room_id) => {
                        saw_room = true;
                    }
                    MatrixEvent::CaughtUp => caught_up = true,
                    MatrixEvent::RoomBridges {
                        room_id: id,
                        networks,
                    } if id == room_id && !networks.is_empty() => {
                        panic!("unexpected RoomBridges before OpenRoom: {networks:?}");
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for bridged room in initial Rooms");

        async fn wait_bridges(alice: &mut ServerWorker, room_id: &str, expected: &[&str]) {
            let want: Vec<String> = expected.iter().map(|s| (*s).to_owned()).collect();
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    match alice.events.recv().await.expect("worker stopped") {
                        MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => {
                            panic!("{err}");
                        }
                        MatrixEvent::RoomBridges {
                            room_id: id,
                            networks,
                        } if id == room_id && networks == want => break,
                        _ => {}
                    }
                }
            })
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for RoomBridges({want:?})"));
        }

        // Open the room through the Worker like the app does: one-shot MSC4186 lookup
        // must return ["Signal"].
        alice.handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });
        wait_bridges(alice, &room_id, &["Signal"]).await;

        // Live update 1: add a legacy uk.half-shot.bridge channel -> both networks.
        let irc_raw: Raw<AnyStateEventContent> = Raw::from_json_string(
            json!({
                "bridgebot": bob_mxid,
                "protocol": { "id": "irc", "displayname": "IRC" }
            })
            .to_string(),
        )
        .unwrap();
        helper_room
            .send_state_event_raw("uk.half-shot.bridge", "test://irc/1", irc_raw)
            .await
            .expect("send uk.half-shot.bridge");
        wait_bridges(alice, &room_id, &["Signal", "IRC"]).await;

        // Live update 2: clear the first m.bridge key with `{}` -> only IRC remains.
        let empty_raw: Raw<AnyStateEventContent> = Raw::from_json_string("{}".to_owned()).unwrap();
        helper_room
            .send_state_event_raw("m.bridge", "test://signal/1", empty_raw)
            .await
            .expect("clear m.bridge");
        wait_bridges(alice, &room_id, &["IRC"]).await;
    })
    .catch_unwind()
    .await;

    if let Some(alice) = alice_worker {
        alice.cleanup(&cleanup_rooms).await;
    } else {
        let _ = helper_room.leave().await;
        let _ = helper_room.forget().await;
    }
    let _ = helper.matrix_auth().logout().await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}
