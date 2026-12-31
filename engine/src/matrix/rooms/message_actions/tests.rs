use std::time::Duration;

use anyhow::anyhow;

use super::{Each, NOTHING_WAITS};
use crate::matrix::rooms::tests::{asks_for_older, live_timelines_of};
use crate::matrix::{MatrixCmd, MatrixEvent};

/// One part of a message is tried again or thrown away, and another one cannot be, in either order. What
/// waits behind the first goes on, and the user is told of the other.
#[test]
fn what_waits_goes_on_also_if_only_a_part_could_be_changed() {
    let not_changed = |parts: Vec<anyhow::Result<bool>>| {
        let mut each = Each::default();
        for part in parts {
            each.add(part);
        }
        let mut goes_on = false;
        let end = each.end(|| goes_on = true);
        (goes_on, end.err().map(|err| err.to_string()))
    };
    let fails = |why: &'static str| Err(anyhow!(why));
    let is_full = Some("the disk is full".to_owned());
    for (parts, expected) in [
        (vec![Ok(true), Ok(false)], (true, None)),
        (
            vec![Ok(true), fails("the disk is full")],
            (true, is_full.clone()),
        ),
        (
            vec![fails("the disk is full"), Ok(true)],
            (true, is_full.clone()),
        ),
        (
            vec![fails("the disk is full"), fails("another")],
            (false, is_full),
        ),
        (vec![Ok(false)], (false, Some(NOTHING_WAITS.to_owned()))),
        (vec![], (false, Some(NOTHING_WAITS.to_owned()))),
    ] {
        assert_eq!(not_changed(parts), expected);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn duplicate_reaction_race_against_server() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;
    use matrix_sdk::Client;
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoomRequest;
    use matrix_sdk::ruma::events::reaction::ReactionEventContent;
    use matrix_sdk::ruma::events::relation::Annotation;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    use crate::matrix::manage::tests::test_server_and_accounts;
    use crate::model::{ItemRef, SendState};

    let (hs, alice_user, alice_pass, _, _) = test_server_and_accounts();
    let make_client = |label: &str| {
        let hs = hs.clone();
        let user = alice_user.clone();
        let pass = alice_pass.clone();
        let label = label.to_owned();
        async move {
            let client = Client::builder()
                .homeserver_url(&hs)
                .build()
                .await
                .expect("build client");
            client
                .matrix_auth()
                .login_username(&user, &pass)
                .initial_device_display_name(&label)
                .send()
                .await
                .expect("login alice");
            client
        }
    };

    let alice1 = make_client("dup-rxn-alice1").await;
    let alice2 = make_client("dup-rxn-alice2").await;
    let mut created_room: Option<matrix_sdk::ruma::OwnedRoomId> = None;

    let outcome = AssertUnwindSafe(async {
        let mut req = CreateRoomRequest::new();
        req.name = Some(format!("matrix-rat dup-rxn {}", std::process::id()));
        let room1 = alice1.create_room(req).await.expect("create room");
        let room_id = room1.room_id().to_owned();
        created_room = Some(room_id.clone());

        let msg_ev = room1
            .send(RoomMessageEventContent::text_plain("race target"))
            .await
            .expect("alice1 send message")
            .response
            .event_id;

        // alice2 syncs once to see the message BEFORE alice1 reacts.
        let mut sync_token = alice2
            .sync_once(SyncSettings::default())
            .await
            .expect("alice2 initial sync")
            .next_batch;

        let (mut timelines, mut events, _watches) =
            live_timelines_of(alice2.clone(), &crate::matrix::left::LeftRooms::default());
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: room_id.to_string(),
                generation: 1,
            })
            .await;

        // Wait for alice2's timeline to show "race target". It was sent before alice2's first
        // sync, so the room can open empty.
        let mut latest_messages = Vec::new();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let event = events.recv().await.expect("the worker runs");
                if let Some(ask) = asks_for_older(&event) {
                    timelines.handle(ask).await;
                }
                if let MatrixEvent::Timeline {
                    room_id: rid,
                    messages,
                    ..
                } = event
                    && rid == room_id.as_str()
                {
                    let found = messages
                        .iter()
                        .any(|m| m.item == Some(ItemRef::Event(msg_ev.to_string())));
                    latest_messages = messages;
                    if found {
                        break;
                    }
                }
            }
        })
        .await
        .expect("alice2 sees race target");

        // Device 1 reacts 👍 on the server. Device 2 has NOT synced yet.
        room1
            .send(ReactionEventContent::new(Annotation::new(
                msg_ev.clone(),
                "👍".to_owned(),
            )))
            .await
            .expect("alice1 send 👍");

        // Device 2 races to react 👍 locally before seeing Device 1's reaction.
        timelines
            .handle(MatrixCmd::ToggleReaction {
                room_id: room_id.to_string(),
                item: ItemRef::Event(msg_ev.to_string()),
                key: "👍".to_owned(),
                shortcode: None,
            })
            .await;

        // Drain events briefly so Device 2's send queue hits the server (Tuwunel replies
        // 400 M_DUPLICATE_ANNOTATION and matrix-sdk cancels the local echo quietly;
        // Continuwuity accepts the duplicate). Either way, no failed chip or toast appears
        // and the room's send queue stays enabled.
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
        while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, events.recv()).await {
            match ev {
                MatrixEvent::Timeline {
                    room_id: rid,
                    messages,
                    ..
                } if rid == room_id.as_str() => {
                    latest_messages = messages;
                }
                MatrixEvent::ActionFailed(msg) => {
                    panic!("unexpected ActionFailed during duplicate reaction race: {msg}");
                }
                _ => {}
            }
        }
        let room2 = alice2.get_room(&room_id).expect("room2");
        assert!(
            room2.send_queue().is_enabled(),
            "send queue must stay enabled after duplicate reaction"
        );
        let phase1_msg = latest_messages
            .iter()
            .find(|m| m.item == Some(ItemRef::Event(msg_ev.to_string())))
            .expect("target message in phase 1");
        assert!(
            !phase1_msg.failed_any() && phase1_msg.reactions.iter().all(|r| !r.failed),
            "duplicate reaction must not leave a failed chip: {:?}",
            phase1_msg.reactions
        );

        // Phase 2: alice2 syncs and receives Device 1's remote 👍 reaction.
        sync_token = alice2
            .sync_once(SyncSettings::default().token(sync_token))
            .await
            .expect("alice2 sync 2")
            .next_batch;
        let deadline2 = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let ready = latest_messages.iter().any(|m| {
                m.item == Some(ItemRef::Event(msg_ev.to_string()))
                    && m.reactions
                        .iter()
                        .any(|r| r.key == "👍" && r.count == 1 && r.own && !r.failed)
            });
            if ready {
                break;
            }
            match tokio::time::timeout_at(deadline2, events.recv()).await {
                Ok(Some(MatrixEvent::Timeline {
                    room_id: rid,
                    messages,
                    ..
                })) if rid == room_id.as_str() => {
                    latest_messages = messages;
                }
                Ok(Some(MatrixEvent::ActionFailed(msg))) => {
                    panic!("unexpected ActionFailed after sync: {msg}");
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => panic!(
                    "timed out waiting for synced 👍 reaction: {:?}",
                    latest_messages
                        .iter()
                        .find(|m| m.item == Some(ItemRef::Event(msg_ev.to_string())))
                        .map(|m| &m.reactions)
                ),
            }
        }
        let phase2_msg = latest_messages
            .iter()
            .find(|m| m.item == Some(ItemRef::Event(msg_ev.to_string())))
            .expect("target message in phase 2");
        assert!(!phase2_msg.failed_any());
        assert!(room2.send_queue().is_enabled());

        // Phase 3: alice2 sends a follow-up message; the send queue must not be wedged.
        timelines
            .handle(MatrixCmd::Send {
                send: 0,
                room_id: room_id.to_string(),
                message: crate::format::Outgoing::Text {
                    plain: "after dup reaction".to_owned(),
                    html: None,
                    mentions: Default::default(),
                },
                reply_to: None,
            })
            .await;
        let mut sent_ok = false;
        for _ in 0..10 {
            let _ = alice2
                .sync_once(SyncSettings::default().token(sync_token.clone()))
                .await
                .map(|res| sync_token = res.next_batch);
            let step_end = tokio::time::Instant::now() + Duration::from_millis(500);
            while let Ok(Some(ev)) = tokio::time::timeout_at(step_end, events.recv()).await {
                if let MatrixEvent::Timeline {
                    room_id: rid,
                    messages,
                    ..
                } = ev
                    && rid == room_id.as_str()
                {
                    latest_messages = messages;
                }
            }
            if latest_messages
                .iter()
                .any(|m| m.body == "after dup reaction" && m.state == SendState::Sent && !m.held)
            {
                sent_ok = true;
                break;
            }
        }
        let followup = latest_messages
            .iter()
            .find(|m| m.body == "after dup reaction");
        let phase3_target = latest_messages
            .iter()
            .find(|m| m.item == Some(ItemRef::Event(msg_ev.to_string())));
        assert!(
            sent_ok,
            "follow-up message was blocked by duplicate reaction: followup={:?} target={:?}",
            followup.map(|m| (m.state, m.held)),
            phase3_target.map(|m| &m.reactions),
        );
        assert!(
            phase3_target.is_some_and(|m| !m.failed_any()
                && m.reactions
                    .iter()
                    .any(|r| r.key == "👍" && r.count == 1 && r.own && !r.failed)),
            "unexpected final target reactions: {:?}",
            phase3_target.map(|m| &m.reactions),
        );
    })
    .catch_unwind()
    .await;

    if let Some(rid) = created_room
        && let Some(r) = alice1.get_room(&rid)
    {
        let _ = r.leave().await;
    }
    let _ = alice1.matrix_auth().logout().await;
    let _ = alice2.matrix_auth().logout().await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}
