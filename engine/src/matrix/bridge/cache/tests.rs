use matrix_sdk::ruma::{RoomId, owned_user_id};
use serde_json::json;

use super::super::events::{BridgeEntry, EntryMap};
use super::BridgeStates;
use crate::matrix::bridge::RoomBridge;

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
    use crate::matrix::spaces::fake;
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
