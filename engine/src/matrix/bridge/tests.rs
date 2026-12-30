use super::*;
use matrix_sdk::ruma::{RoomId, owned_user_id};
use serde_json::json;

fn parse_many(events: &[Value]) -> RoomBridge {
    let mut map = EntryMap::new();
    for ev in events {
        let raw = ev.to_string();
        if let Some((key, entry)) = parse_raw_state_event(&raw) {
            map.insert(key, entry);
        }
    }
    aggregate_entries(map.values().flatten())
}

#[test]
fn parses_canonical_and_legacy_bridge_events() {
    let canonical = json!({
        "type": "m.bridge",
        "state_key": "net.maunium.signal://signal/123",
        "content": {
            "bridgebot": "@signalbot:example.org",
            "protocol": { "id": "signal", "displayname": "Signal" }
        }
    });
    let legacy = json!({
        "type": "uk.half-shot.bridge",
        "state_key": "irc://libera/#rust",
        "content": {
            "bridgebot": "@ircbot:example.org",
            "protocol": { "id": "irc", "displayname": "IRC" }
        }
    });
    let info = parse_many(&[legacy, canonical]);
    // Canonical m.bridge sorts before uk.half-shot.bridge regardless of input order.
    assert_eq!(
        info.bots,
        vec![
            owned_user_id!("@signalbot:example.org"),
            owned_user_id!("@ircbot:example.org"),
        ]
    );
    assert_eq!(info.networks, vec!["Signal", "IRC"]);
    assert!(!info.pending);
}

#[test]
fn handles_missing_empty_redacted_and_fallback_fields() {
    let fallback_id = json!({
        "type": "m.bridge",
        "state_key": "k1",
        "content": {
            "bridgebot": "@wa:example.org",
            "protocol": { "id": "whatsapp", "displayname": "   \u{200b}  " }
        }
    });
    let bot_only = json!({
        "type": "m.bridge",
        "state_key": "k2",
        "content": { "bridgebot": "@botonly:example.org" }
    });
    let network_only_bad_bot = json!({
        "type": "m.bridge",
        "state_key": "k3",
        "content": {
            "bridgebot": "not-a-user-id",
            "protocol": { "displayname": "Telegram\u{1b}[31m\nChat" }
        }
    });
    let empty = json!({
        "type": "m.bridge",
        "state_key": "k4",
        "content": {}
    });
    let unrelated = json!({
        "type": "m.room.name",
        "state_key": "",
        "content": { "name": "general" }
    });
    assert!(parse_raw_state_event(&unrelated.to_string()).is_none());
    let info = parse_many(&[fallback_id, bot_only, network_only_bad_bot, empty]);
    assert_eq!(
        info.bots,
        vec![
            owned_user_id!("@wa:example.org"),
            owned_user_id!("@botonly:example.org"),
        ]
    );
    assert_eq!(info.networks, vec!["whatsapp", "Telegram[31m Chat"]);

    // Later redacted or empty event for the same (type, state_key) removes that bridge.
    let redacted = json!({
        "type": "m.bridge",
        "state_key": "k1",
        "content": {
            "bridgebot": "@wa:example.org",
            "protocol": { "displayname": "WhatsApp" }
        },
        "unsigned": { "redacted_because": { "event_id": "$r1" } }
    });
    let cleared = json!({
        "type": "m.bridge",
        "state_key": "k2",
        "content": {}
    });
    let after = parse_many(&[
        json!({
            "type": "m.bridge",
            "state_key": "k1",
            "content": {
                "bridgebot": "@wa:example.org",
                "protocol": { "displayname": "WhatsApp" }
            }
        }),
        json!({
            "type": "m.bridge",
            "state_key": "k2",
            "content": { "bridgebot": "@botonly:example.org" }
        }),
        redacted,
        cleared,
    ]);
    assert!(after.bots.is_empty());
    assert!(after.networks.is_empty());
}

#[test]
fn deduplicates_bots_and_prefers_mixed_case_network_name() {
    let id_only = json!({
        "type": "m.bridge",
        "state_key": "chan-1",
        "content": {
            "bridgebot": "@signalbot:example.org",
            "protocol": { "id": "signal" }
        }
    });
    let legacy_mixed = json!({
        "type": "uk.half-shot.bridge",
        "state_key": "chan-1",
        "content": {
            "bridgebot": "@signalbot:example.org",
            "protocol": { "id": "signal", "displayname": "Signal" }
        }
    });
    let second_channel = json!({
        "type": "m.bridge",
        "state_key": "chan-2",
        "content": {
            "bridgebot": "@signalbot2:example.org",
            "protocol": { "id": "signal", "displayname": "signal" }
        }
    });
    let info = parse_many(&[id_only, legacy_mixed, second_channel]);
    assert_eq!(
        info.bots,
        vec![
            owned_user_id!("@signalbot:example.org"),
            owned_user_id!("@signalbot2:example.org"),
        ]
    );
    assert_eq!(info.networks, vec!["Signal"]);
}

#[test]
fn shield_suppression_covers_pending_settled_unbridged_and_other_shields() {
    let bot_keys: HashSet<String> = ["BOT_KEY_A".to_owned(), "BOT_KEY_B".to_owned()].into();
    let empty_keys = HashSet::new();

    // While the room's bridge fetch is pending, hold back SenderMismatch (no red ⚠ flash).
    assert!(should_clear_sender_mismatch(
        Some(Shield::SenderMismatch),
        None,
        &empty_keys,
        true,
    ));
    assert!(should_clear_sender_mismatch(
        Some(Shield::SenderMismatch),
        Some("UNKNOWN_YET"),
        &empty_keys,
        true,
    ));
    // Once settled: matching bridge bot device key clears SenderMismatch (ghost or own).
    assert!(should_clear_sender_mismatch(
        Some(Shield::SenderMismatch),
        Some("BOT_KEY_A"),
        &bot_keys,
        false,
    ));
    assert!(should_clear_sender_mismatch(
        Some(Shield::SenderMismatch),
        Some("BOT_KEY_B"),
        &bot_keys,
        false,
    ));
    // Once settled: unrecognised key, missing key, unbridged room, or failed fetch keeps ⚠.
    assert!(!should_clear_sender_mismatch(
        Some(Shield::SenderMismatch),
        Some("ATTACKER_KEY"),
        &bot_keys,
        false,
    ));
    assert!(!should_clear_sender_mismatch(
        Some(Shield::SenderMismatch),
        None,
        &bot_keys,
        false,
    ));
    assert!(!should_clear_sender_mismatch(
        Some(Shield::SenderMismatch),
        Some("BOT_KEY_A"),
        &empty_keys,
        false,
    ));
    // No other shield is ever cleared, whether pending or settled.
    for pending in [false, true] {
        for other in [
            None,
            Some(Shield::UnverifiedDevice),
            Some(Shield::IdentityChanged),
            Some(Shield::NotEncrypted),
            Some(Shield::Unconfirmed),
        ] {
            assert!(!should_clear_sender_mismatch(
                other,
                Some("BOT_KEY_A"),
                &bot_keys,
                pending,
            ));
        }
    }
}

#[test]
fn bot_key_cache_hits_invalidates_and_rejects_stale_epochs() {
    let states = BridgeStates::default();
    let bot_a = owned_user_id!("@signalbot:example.org");
    let bot_b = owned_user_id!("@ircbot:example.org");
    let stranger = owned_user_id!("@mallory:example.org");

    // Cold read misses both bots.
    let (keys, missing, epoch0) = states.cached_bot_keys(&[bot_a.clone(), bot_b.clone()]);
    assert!(keys.is_empty());
    assert_eq!(missing, vec![bot_a.clone(), bot_b.clone()]);

    states.store_bot_keys(bot_a.clone(), ["KEY_A".to_owned()].into(), epoch0);
    states.store_bot_keys(bot_b.clone(), ["KEY_B".to_owned()].into(), epoch0);

    // Warm read hits both without requiring crypto-store queries.
    let (keys, missing, epoch1) = states.cached_bot_keys(&[bot_a.clone(), bot_b.clone()]);
    assert!(missing.is_empty());
    assert_eq!(keys, ["KEY_A".to_owned(), "KEY_B".to_owned()].into());
    assert_eq!(epoch1, epoch0);

    // Unrelated user device update does not invalidate or request a refresh.
    assert!(!states.on_devices_updated([&stranger]));

    // Device update for bot_a invalidates bot_a only and bumps the epoch.
    assert!(states.on_devices_updated([&bot_a]));
    // A stale in-flight read captured at epoch0 must not repopulate bot_a.
    states.store_bot_keys(bot_a.clone(), ["STALE_A".to_owned()].into(), epoch0);
    let (keys, missing, epoch2) = states.cached_bot_keys(&[bot_a.clone(), bot_b.clone()]);
    assert_eq!(missing, vec![bot_a.clone()]);
    assert_eq!(keys, ["KEY_B".to_owned()].into());
    assert_ne!(epoch2, epoch0);

    // Fresh read at epoch2 stores cleanly.
    states.store_bot_keys(bot_a.clone(), ["NEW_A".to_owned()].into(), epoch2);
    let (keys, missing, _) = states.cached_bot_keys(&[bot_a.clone(), bot_b.clone()]);
    assert!(missing.is_empty());
    assert_eq!(keys, ["NEW_A".to_owned(), "KEY_B".to_owned()].into());

    // Live event removing/changing bot_a invalidates its cached keys.
    let add = json!({
        "type": "m.bridge",
        "state_key": "s1",
        "content": {
            "bridgebot": "@signalbot:example.org",
            "protocol": { "displayname": "Signal" }
        }
    })
    .to_string();
    assert!(states.apply_live_event("!r:example.org", &add));
    let (_, missing, epoch3) = states.cached_bot_keys(&[bot_a.clone(), bot_b.clone()]);
    assert_eq!(missing, vec![bot_a.clone()]);
    states.store_bot_keys(bot_a.clone(), ["NEW_A".to_owned()].into(), epoch3);

    // Lagged clears all cached bot keys and bumps lag_epoch.
    let lag0 = states.lag_epoch();
    states.clear_live();
    assert_ne!(states.lag_epoch(), lag0);
    let (keys, missing, _) = states.cached_bot_keys(&[bot_a, bot_b]);
    assert!(keys.is_empty());
    assert_eq!(missing.len(), 2);
}

#[test]
fn live_override_adds_unbridges_and_redacts_debug() {
    let states = BridgeStates::default();
    let bot = owned_user_id!("@signalbot:example.org");
    let other = owned_user_id!("@mallory:example.org");
    let add = json!({
        "type": "m.bridge",
        "state_key": "s1",
        "content": {
            "bridgebot": "@signalbot:example.org",
            "protocol": { "displayname": "Signal" }
        }
    })
    .to_string();
    assert!(states.apply_live_event("!r:example.org", &add));
    assert!(!states.apply_live_event("!r:example.org", &add));
    assert!(states.on_devices_updated([&bot]));
    assert!(!states.on_devices_updated([&other]));

    let merged = states.lock().merged("!r:example.org", &EntryMap::new());
    assert_eq!(merged.bots, vec![bot.clone()]);
    assert_eq!(merged.networks, vec!["Signal"]);

    // Unbridging replaces the entry with None and drops the bot.
    let remove = json!({
        "type": "m.bridge",
        "state_key": "s1",
        "content": {}
    })
    .to_string();
    assert!(states.apply_live_event("!r:example.org", &remove));
    assert!(!states.on_devices_updated([&bot]));
    let merged = states.lock().merged("!r:example.org", &EntryMap::new());
    assert!(merged.bots.is_empty());
    assert!(merged.networks.is_empty());

    // Debug redaction: zero room IDs, user IDs, keys, or network names leak.
    let entry = BridgeEntry {
        bot: Some(bot.clone()),
        network: Some("SignalSecret".into()),
    };
    let room_bridge = RoomBridge {
        bots: vec![bot.clone()],
        networks: vec!["SignalSecret".into()],
        pending: false,
    };
    let epoch = states.lock().bot_key_epoch;
    states.store_bot_keys(bot, ["SECRET_CURVE25519_KEY".to_owned()].into(), epoch);
    for text in [
        format!("{entry:?}"),
        format!("{room_bridge:?}"),
        format!("{states:?}"),
    ] {
        for secret in [
            "example.org",
            "signalbot",
            "SignalSecret",
            "!r:",
            "SECRET_CURVE25519_KEY",
        ] {
            assert!(!text.contains(secret), "{secret} leaked in {text}");
        }
    }
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test]
async fn for_room_reads_state_store_without_network_requests() {
    use super::super::spaces::fake;
    let room_id = "!bridged:example.org";
    let rooms = json!({
        "join": {
            room_id: fake::joined(
                false,
                vec![
                    fake::state(
                        "m.bridge",
                        "sig-1",
                        json!({
                            "bridgebot": "@signalbot:example.org",
                            "protocol": { "id": "signal", "displayname": "Signal" }
                        }),
                    ),
                    fake::state(
                        "uk.half-shot.bridge",
                        "irc-1",
                        json!({
                            "bridgebot": "@ircbot:example.org",
                            "protocol": { "id": "irc", "displayname": "IRC" }
                        }),
                    ),
                ],
            )
        }
    });
    let server = fake::Server::start(rooms).await;
    let client = fake::client(&server).await;
    let before = server.requests().len();

    let room = client
        .get_room(&RoomId::parse(room_id).unwrap())
        .expect("room synced");
    let states = BridgeStates::default();
    let info = states.for_room(&room).await;
    assert_eq!(server.requests().len(), before);
    assert!(!info.pending);
    assert_eq!(
        info.bots,
        vec![
            owned_user_id!("@signalbot:example.org"),
            owned_user_id!("@ircbot:example.org"),
        ]
    );
    assert_eq!(info.networks, vec!["Signal", "IRC"]);
    assert!(states.on_devices_updated([&owned_user_id!("@signalbot:example.org")]));

    // Live unbridge event overrides the state-store entry cleanly.
    let unbridge = json!({
        "type": "m.bridge",
        "state_key": "sig-1",
        "content": {}
    })
    .to_string();
    assert!(states.apply_live_event(room_id, &unbridge));
    let updated = states.for_room(&room).await;
    assert_eq!(updated.bots, vec![owned_user_id!("@ircbot:example.org")]);
    assert_eq!(updated.networks, vec!["IRC"]);
    assert_eq!(server.requests().len(), before);
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fetcher_serializes_coalesces_suppresses_while_pending_and_fails_closed() {
    use std::sync::Condvar;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::spaces::fake;

    let r_bridged = "!bridged:localhost";
    let r_plain = "!plain:localhost";
    let r_fail = "!fail:localhost";
    let rooms = json!({
        "join": {
            r_bridged: fake::joined(false, vec![]),
            r_plain: fake::joined(false, vec![]),
            r_fail: fake::joined(false, vec![]),
        }
    });

    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let msc4186_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let active_c = active.clone();
    let max_c = max_active.clone();
    let bodies_c = msc4186_bodies.clone();
    let gate_c = gate.clone();

    let server = fake::Server::answering(
        rooms,
        Box::new(move |req| {
            if req.path == "/_matrix/client/versions" {
                return Some(fake::Reply::Json(
                    json!({
                        "versions": ["v1.11"],
                        "unstable_features": { "org.matrix.simplified_msc3575": true }
                    })
                    .to_string(),
                ));
            }
            if req.method == "POST"
                && req.path == "/_matrix/client/unstable/org.matrix.simplified_msc3575/sync"
            {
                let now = active_c.fetch_add(1, Ordering::SeqCst) + 1;
                max_c.fetch_max(now, Ordering::SeqCst);
                let (lock, cv) = &*gate_c;
                let mut released = lock.lock().unwrap();
                while !*released {
                    let (guard, timeout) =
                        cv.wait_timeout(released, Duration::from_secs(5)).unwrap();
                    released = guard;
                    if timeout.timed_out() {
                        break;
                    }
                }
                drop(released);
                std::thread::sleep(Duration::from_millis(20));
                let body: Value = serde_json::from_str(&req.body).unwrap();
                bodies_c.lock().unwrap().push(body.clone());
                let subs = body["room_subscriptions"].as_object().unwrap();
                let reply = if subs.contains_key(r_bridged) {
                    fake::Reply::Json(
                        json!({
                            "pos": "p1",
                            "rooms": {
                                r_bridged: {
                                    "initial": true,
                                    "required_state": [
                                        fake::state(
                                            "m.bridge",
                                            "test://signal/1",
                                            json!({
                                                "bridgebot": "@signalbot:localhost",
                                                "protocol": { "id": "signal", "displayname": "Signal" }
                                            }),
                                        )
                                    ]
                                }
                            }
                        })
                        .to_string(),
                    )
                } else if subs.contains_key(r_plain) {
                    fake::Reply::Json(
                        json!({
                            "pos": "p2",
                            "rooms": { r_plain: { "initial": true, "required_state": [] } }
                        })
                        .to_string(),
                    )
                } else {
                    fake::Reply::Status(
                        500,
                        json!({ "errcode": "M_UNKNOWN", "error": "server error" }).to_string(),
                    )
                };
                active_c.fetch_sub(1, Ordering::SeqCst);
                return Some(reply);
            }
            None
        }),
    )
    .await;

    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let own_refresh = Arc::new(watch::Sender::new(0u64));
    let mut own_rx = own_refresh.subscribe();
    let states = BridgeStates::default();
    let mut tasks = rt::JoinSet::new();
    let fetcher = states.start_fetcher(client.clone(), left, tx, own_refresh.clone(), &mut tasks);

    // Queue 3 rooms rapidly plus a duplicate request for r_bridged while the server
    // holds the first response behind `gate`.
    fetcher.request(r_bridged);
    fetcher.request(r_plain);
    fetcher.request(r_fail);
    fetcher.request(r_bridged);

    // Synchronously pending before HTTP completes -> clear_known_bridge_shields stays quiet.
    let plain_room = client.get_room(&RoomId::parse(r_plain).unwrap()).unwrap();
    let pending_info = states.for_room(&plain_room).await;
    assert!(pending_info.pending);
    let mut msgs = vec![
        Message {
            id: "m1".into(),
            shield: Some(Shield::SenderMismatch),
            ..Message::default()
        },
        Message {
            id: "m2".into(),
            shield: Some(Shield::UnverifiedDevice),
            ..Message::default()
        },
    ];
    clear_known_bridge_shields(
        &plain_room,
        &mut msgs,
        &Vector::new(),
        &pending_info,
        &states,
    )
    .await;
    assert_eq!(msgs[0].shield, None, "pending room must not flash ⚠");
    assert_eq!(
        msgs[1].shield,
        Some(Shield::UnverifiedDevice),
        "pending must never hide other shields"
    );

    // Release the mock server so the serialized worker drains all 3 rooms.
    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }

    // Wait until all 3 serialized fetches settle.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let _ = own_rx.borrow_and_update();
            let done = {
                let cache = states.lock();
                cache.pending.is_empty() && cache.queue.is_empty()
            };
            if done {
                break;
            }
            own_rx.changed().await.unwrap();
        }
    })
    .await
    .expect("fetches settled");

    // M2: strictly serialized on the single shared conn_id, duplicate coalesced.
    assert_eq!(max_active.load(Ordering::SeqCst), 1);
    let bodies = msc4186_bodies.lock().unwrap().clone();
    assert_eq!(bodies.len(), 3, "duplicate room request must coalesce");
    for body in &bodies {
        assert_eq!(body["conn_id"], SLIDING_SYNC_CONN_ID);
        assert!(body.get("extensions").is_none());
        assert!(body.get("lists").is_none());
        let sub = body["room_subscriptions"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap();
        assert_eq!(sub["timeline_limit"], 0);
        let req_state = sub["required_state"].as_array().unwrap();
        assert!(req_state.contains(&json!(["m.bridge", "*"])));
        assert!(req_state.contains(&json!(["uk.half-shot.bridge", "*"])));
    }

    // Settled bridged room reports Signal + bot and emitted RoomBridges.
    let bridged_room = client.get_room(&RoomId::parse(r_bridged).unwrap()).unwrap();
    let bridged_info = states.for_room(&bridged_room).await;
    assert!(!bridged_info.pending);
    assert_eq!(bridged_info.networks, vec!["Signal"]);
    assert_eq!(
        bridged_info.bots,
        vec![owned_user_id!("@signalbot:localhost")]
    );
    let mut saw_signal = false;
    while let Ok(ev) = rx.try_recv() {
        if let MatrixEvent::RoomBridges { room_id, networks } = ev
            && room_id == r_bridged
            && networks == vec!["Signal".to_owned()]
        {
            saw_signal = true;
        }
    }
    assert!(saw_signal, "expected RoomBridges([Signal]) event");

    // Settled plain (unbridged) room fails closed (keeps ⚠).
    let settled_plain = states.for_room(&plain_room).await;
    assert!(!settled_plain.pending);
    assert!(settled_plain.bots.is_empty());
    let mut plain_msgs = vec![Message {
        id: "m1".into(),
        shield: Some(Shield::SenderMismatch),
        ..Message::default()
    }];
    clear_known_bridge_shields(
        &plain_room,
        &mut plain_msgs,
        &Vector::new(),
        &settled_plain,
        &states,
    )
    .await;
    assert_eq!(plain_msgs[0].shield, Some(Shield::SenderMismatch));

    // Failed lookup fails closed (pending == false, keeps ⚠) and stays uncached for retry.
    let fail_room = client.get_room(&RoomId::parse(r_fail).unwrap()).unwrap();
    let settled_fail = states.for_room(&fail_room).await;
    assert!(!settled_fail.pending);
    assert!(!states.lock().fetched.contains_key(r_fail));
    let mut fail_msgs = vec![Message {
        id: "m1".into(),
        shield: Some(Shield::SenderMismatch),
        ..Message::default()
    }];
    clear_known_bridge_shields(
        &fail_room,
        &mut fail_msgs,
        &Vector::new(),
        &settled_fail,
        &states,
    )
    .await;
    assert_eq!(fail_msgs[0].shield, Some(Shield::SenderMismatch));

    tasks.abort_all();
}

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

/// However a lookup ends, its room is no longer pending and the open timelines are
/// woken; one that is queued again leaves both, and one that already took the mark off
/// does not take off that of a lookup asked for since.
#[test]
fn a_lookup_that_ends_in_any_way_wakes_the_timelines() {
    const ROOM: &str = "!r1:localhost";
    let states = BridgeStates::default();
    let own_refresh = Arc::new(watch::Sender::new(0u64));
    let ended = |mark: Option<PendingMark>| {
        states.lock().pending.insert(ROOM.to_owned());
        let before = *own_refresh.borrow();
        let mut guard = PendingGuard::new(&states, &own_refresh, ROOM.to_owned());
        if let Some(mark) = mark {
            guard.mark = mark;
        }
        drop(guard);
        (
            states.lock().pending.contains(ROOM),
            *own_refresh.borrow() - before,
        )
    };
    // Early, by a panic or by an abort.
    assert_eq!(ended(None), (false, 1));
    assert_eq!(ended(Some(PendingMark::Cleared)), (true, 1));
    assert_eq!(ended(Some(PendingMark::Requeued)), (true, 0));
}

/// A4-5(a): If the bridge fetch loop panics while rooms are queued, `FetcherAliveGuard`
/// fails closed: all queued rooms' `pending` flags clear, `own_refresh` bumps so open
/// timelines stop suppressing `Shield::SenderMismatch` (`⚠`), and new `request()` calls
/// while the fetch loop is down do not set `pending = true`.
#[tokio::test]
async fn fetch_loop_panic_clears_pending_fail_closed() {
    use matrix_sdk::ruma::room_id;

    use super::super::spaces::fake;

    let server = fake::Server::start(json!({
        "join": {
            "!r1:localhost": fake::joined(false, vec![]),
            "!r2:localhost": fake::joined(false, vec![]),
            "!r3:localhost": fake::joined(false, vec![]),
        }
    }))
    .await;
    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    let states = BridgeStates::default();
    let own_refresh = Arc::new(watch::Sender::new(0u64));
    let refresh_rx = own_refresh.subscribe();
    let notify = Arc::new(Notify::new());
    let fetcher = BridgeFetcher {
        states: states.clone(),
        client: client.clone(),
        left: left.clone(),
        notify: notify.clone(),
        own_refresh: own_refresh.clone(),
    };

    // Queue two rooms before the fetch loop panics.
    fetcher.request("!r1:localhost");
    fetcher.request("!r2:localhost");
    assert!(
        states
            .for_room(&client.get_room(room_id!("!r1:localhost")).unwrap())
            .await
            .pending
    );
    assert!(
        states
            .for_room(&client.get_room(room_id!("!r2:localhost")).unwrap())
            .await
            .pending
    );

    // Simulate the fetch loop task holding `FetcherAliveGuard` and panicking.
    let s = states.clone();
    let r = own_refresh.clone();
    let handle = tokio::spawn(async move {
        let _alive = FetcherAliveGuard {
            states: s,
            own_refresh: r,
        };
        panic!("synthetic bridge fetch_loop panic");
    });
    assert!(handle.await.unwrap_err().is_panic());

    // Fail-closed: both queued rooms now report `pending == false`, queue is empty,
    // `own_refresh` was bumped, and requesting a third room does not suppress shields.
    assert!(
        !states
            .for_room(&client.get_room(room_id!("!r1:localhost")).unwrap())
            .await
            .pending
    );
    assert!(
        !states
            .for_room(&client.get_room(room_id!("!r2:localhost")).unwrap())
            .await
            .pending
    );
    assert!(refresh_rx.has_changed().unwrap());

    fetcher.request("!r3:localhost");
    assert!(
        !states
            .for_room(&client.get_room(room_id!("!r3:localhost")).unwrap())
            .await
            .pending,
        "new rooms must fail closed (pending=false) while bridge fetcher is dead"
    );

    // Marking fetcher alive again restores queueing and bumps lag_epoch.
    let prev_lag = states.lag_epoch();
    states.mark_fetcher_alive(&own_refresh);
    assert_eq!(states.lag_epoch(), prev_lag + 1);
    fetcher.request("!r3:localhost");
    assert!(
        states
            .for_room(&client.get_room(room_id!("!r3:localhost")).unwrap())
            .await
            .pending
    );
}
