use matrix_sdk::ruma::owned_user_id;
use serde_json::{Value, json};

use super::{EntryMap, aggregate_entries, parse_raw_state_event};
use crate::matrix::bridge::RoomBridge;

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
