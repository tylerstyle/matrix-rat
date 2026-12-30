//! The state events that say what a room is bridged to: read from the JSON as the server or the
//! store gives it, with the bot and the name of the network taken out of it. Anybody can have
//! written them: names are cleaned and cut, and of each kind only so many are read.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState;
use matrix_sdk::ruma::events::StateEventType;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedUserId, UserId};
use serde_json::Value;

use super::RoomBridge;
use crate::text::{is_blank, sanitize_line, truncate};

/// Bridge state event types (canonical first, legacy second).
pub(super) const EVENT_TYPES: [&str; 2] = ["m.bridge", "uk.half-shot.bridge"];

/// Display width cap for a single bridge network label (e.g. `"Signal"`).
const NETWORK_MAX_COLS: usize = 32;

/// Maximum state events read per type in one room.
pub(super) const MAX_EVENTS_PER_TYPE: usize = 64;

/// One parsed `m.bridge` / `uk.half-shot.bridge` state event.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct BridgeEntry {
    pub(super) bot: Option<OwnedUserId>,
    pub(super) network: Option<String>,
}

/// Hand-written: bot user IDs and network names stay out of logs.
impl fmt::Debug for BridgeEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BridgeEntry")
            .field("has_bot", &self.bot.is_some())
            .field("has_network", &self.network.is_some())
            .finish()
    }
}

/// Sort key placing `m.bridge` before `uk.half-shot.bridge`, then ordering by `state_key`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct EntryKey {
    pub(super) rank: u8,
    kind: String,
    state_key: String,
}

impl EntryKey {
    fn new(kind: &str, state_key: String) -> Option<Self> {
        let rank = match kind {
            "m.bridge" => 0,
            "uk.half-shot.bridge" => 1,
            _ => return None,
        };
        Some(Self {
            rank,
            kind: kind.to_owned(),
            state_key,
        })
    }
}

pub(super) type EntryMap = BTreeMap<EntryKey, Option<BridgeEntry>>;

/// Fast type pre-filter so non-bridge events skip full JSON parsing.
pub(super) fn is_bridge_event<T>(raw: &Raw<T>) -> bool {
    matches!(
        raw.get_field::<String>("type").ok().flatten().as_deref(),
        Some("m.bridge" | "uk.half-shot.bridge")
    )
}

/// Sanitizes, trims, validates, and truncates a protocol name for display.
fn clean_network(raw: Option<&str>) -> Option<String> {
    let sanitized = sanitize_line(raw?);
    let trimmed = sanitized.trim();
    if is_blank(trimmed) {
        return None;
    }
    Some(truncate(trimmed, NETWORK_MAX_COLS))
}

/// Parses a single raw state event JSON string.
///
/// Returns `None` if the event is not `m.bridge` / `uk.half-shot.bridge` or lacks a
/// `state_key`. Returns `Some((key, None))` when the event was redacted, cleared (`{}`),
/// or carries neither a valid `bridgebot` user ID nor a usable `protocol` name.
pub(super) fn parse_raw_state_event(raw_json: &str) -> Option<(EntryKey, Option<BridgeEntry>)> {
    let val: Value = serde_json::from_str(raw_json).ok()?;
    let kind = val.get("type")?.as_str()?;
    let state_key = val.get("state_key")?.as_str()?.to_owned();
    let key = EntryKey::new(kind, state_key)?;
    let redacted = val
        .get("unsigned")
        .and_then(|u| u.get("redacted_because"))
        .is_some_and(|v| !v.is_null());
    if redacted {
        return Some((key, None));
    }
    let Some(content) = val.get("content").and_then(Value::as_object) else {
        return Some((key, None));
    };
    let bot = content
        .get("bridgebot")
        .and_then(Value::as_str)
        .and_then(|s| UserId::parse(s).ok());
    let network = content
        .get("protocol")
        .and_then(Value::as_object)
        .and_then(|proto| {
            clean_network(proto.get("displayname").and_then(Value::as_str))
                .or_else(|| clean_network(proto.get("id").and_then(Value::as_str)))
        });
    if bot.is_none() && network.is_none() {
        return Some((key, None));
    }
    Some((key, Some(BridgeEntry { bot, network })))
}

/// Deduplicates bots (exact) and network labels (case-insensitive, preferring mixed-case
/// labels over all-lowercase `protocol.id` fallbacks) in deterministic input order.
pub(super) fn aggregate_entries<'a>(
    entries: impl IntoIterator<Item = &'a BridgeEntry>,
) -> RoomBridge {
    let mut bots = Vec::new();
    let mut seen_bots = HashSet::new();
    let mut networks: Vec<String> = Vec::new();
    let mut seen_nets: HashMap<String, usize> = HashMap::new();
    for entry in entries {
        if let Some(bot) = &entry.bot
            && seen_bots.insert(bot.clone())
        {
            bots.push(bot.clone());
        }
        if let Some(net) = &entry.network {
            let lower = net.to_lowercase();
            if let Some(&idx) = seen_nets.get(&lower) {
                if networks[idx] == lower && *net != lower {
                    networks[idx] = net.clone();
                }
            } else {
                seen_nets.insert(lower, networks.len());
                networks.push(net.clone());
            }
        }
    }
    RoomBridge {
        bots,
        networks,
        pending: false,
    }
}

/// Reads `m.bridge` and `uk.half-shot.bridge` events from the room's local state store
/// only (no network request).
pub(super) async fn load_from_store(room: &Room) -> EntryMap {
    let mut map = EntryMap::new();
    for kind in EVENT_TYPES {
        let events = match room.get_state_events(StateEventType::from(kind)).await {
            Ok(events) => events,
            Err(err) => {
                tracing::debug!(
                    why = %crate::logsafe::kind(&err),
                    "could not read bridge state from store"
                );
                continue;
            }
        };
        for raw in events.into_iter().take(MAX_EVENTS_PER_TYPE) {
            let raw_json = match &raw {
                RawAnySyncOrStrippedState::Sync(r) => r.json().get(),
                RawAnySyncOrStrippedState::Stripped(r) => r.json().get(),
            };
            if let Some((key, entry)) = parse_raw_state_event(raw_json) {
                map.insert(key, entry);
            }
        }
    }
    map
}

#[cfg(test)]
mod tests;
