//! Room bridge state (`m.bridge` and `uk.half-shot.bridge`, MSC2346) and UI-only
//! suppression of [`Shield::SenderMismatch`] for the room's own bridge bot.
//!
//! `matrix-sdk-ui 0.20.0`'s `SyncService` hardcodes `DEFAULT_REQUIRED_STATE` without
//! `m.bridge` or `uk.half-shot.bridge`, and under MSC4186 (`State::After`) `matrix-sdk-base`
//! only writes `required_state` into the room state store (not live state events arriving
//! in `timeline`). This module therefore:
//! 1. Reads any bridge state already stored locally (`room.get_state_events`).
//! 2. Fetches `m.bridge` and `uk.half-shot.bridge` lazily once per opened room via a
//!    one-shot MSC4186 sliding-sync request scoped to that room (`timeline_limit: 0`,
//!    no extensions so `to_device`/`e2ee` state is untouched).
//! 3. Follows live bridge state changes across all sync responses (`subscribe_to_all_room_updates`)
//!    using the response's `Before`/`After` ordering, and watches the crypto store's
//!    `devices_stream` so late bot device arrivals clear warnings immediately.
//!
//! Agent/MCP code (`matrix::agent`) does **not** call [`clear_known_bridge_shields`]; it
//! keeps strict sender-mismatch reporting and trust rules.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::StreamExt;
use matrix_sdk::config::RequestConfig;
use matrix_sdk::deserialized_responses::{
    AlgorithmInfo, EncryptionInfo, RawAnySyncOrStrippedState,
};
use matrix_sdk::ruma::api::client::sync::sync_events::msc4186;
use matrix_sdk::ruma::events::StateEventType;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedRoomId, OwnedUserId, RoomId, UInt, UserId};
use matrix_sdk::sync::{RoomUpdates, State as SyncState};
use matrix_sdk::{Client, Room, RoomState};
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::timeline::TimelineItem;
use serde_json::Value;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::sync::{mpsc::UnboundedSender, watch};

use super::MatrixEvent;
use super::left::LeftRooms;
use super::manage::Refresh;
use crate::model::{Message, Shield};
use crate::rt;
use crate::text::{is_blank, sanitize_line, truncate};

/// Bridge state event types (canonical first, legacy second).
const EVENT_TYPES: [&str; 2] = ["m.bridge", "uk.half-shot.bridge"];
/// Display width cap for a single bridge network label (e.g. `"Signal"`).
const NETWORK_MAX_COLS: usize = 32;
/// Maximum state events read per type in one room.
const MAX_EVENTS_PER_TYPE: usize = 64;
/// Maximum rooms kept in the per-session fetched snapshot cache.
const MAX_FETCHED_ROOMS: usize = 512;
/// Maximum rooms tracked in live overrides / store bot maps.
const MAX_LIVE_ROOMS: usize = 2048;
/// Timeout for a one-shot MSC4186 bridge-state lookup.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// Dedicated sliding-sync connection ID (<= 16 bytes per MSC4186) so lookups never
/// collide with `SyncService`'s connections.
const SLIDING_SYNC_CONN_ID: &str = "bridge-state";

/// One parsed `m.bridge` / `uk.half-shot.bridge` state event.
#[derive(Clone, PartialEq, Eq)]
struct BridgeEntry {
    bot: Option<OwnedUserId>,
    network: Option<String>,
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
struct EntryKey {
    rank: u8,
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

/// Aggregated bridge metadata for a single room.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct RoomBridge {
    /// Deduplicated bridge bot user IDs declared in the room's bridge state events.
    pub bots: Vec<OwnedUserId>,
    /// Deduplicated network names (e.g. `["Signal"]`), safe for display.
    pub networks: Vec<String>,
}

/// Hand-written: bot user IDs and network names stay out of logs.
impl fmt::Debug for RoomBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RoomBridge")
            .field("bots", &self.bots.len())
            .field("networks", &self.networks.len())
            .finish()
    }
}

type EntryMap = BTreeMap<EntryKey, Option<BridgeEntry>>;

#[derive(Default)]
struct Cache {
    /// Rooms already looked up via one-shot MSC4186 (or already populated in `state_store`).
    fetched: HashMap<String, EntryMap>,
    fetched_order: VecDeque<String>,
    /// Rooms whose one-shot MSC4186 lookup is currently running.
    in_flight: HashSet<String>,
    /// Live state event overrides received from sync responses (take precedence over `fetched`
    /// and `state_store`). A `None` value records an unbridged or redacted state event.
    live: HashMap<String, EntryMap>,
    live_order: VecDeque<String>,
    /// Bots discovered from the SDK's local state store, kept so `devices_stream` updates
    /// also trigger refreshes for rooms loaded purely from store (e.g. sync v2).
    store_bots: HashMap<String, Vec<OwnedUserId>>,
    store_bots_order: VecDeque<String>,
}

impl Cache {
    fn record_fetched(&mut self, room_id: &str, entries: EntryMap) {
        if !self.fetched.contains_key(room_id) {
            while self.fetched.len() >= MAX_FETCHED_ROOMS {
                let Some(oldest) = self.fetched_order.pop_front() else {
                    break;
                };
                self.fetched.remove(&oldest);
            }
            self.fetched_order.push_back(room_id.to_owned());
        }
        self.fetched.insert(room_id.to_owned(), entries);
    }

    fn record_store_bots(&mut self, room_id: &str, bots: Vec<OwnedUserId>) {
        if bots.is_empty() {
            if self.store_bots.remove(room_id).is_some() {
                self.store_bots_order.retain(|id| id != room_id);
            }
            return;
        }
        if !self.store_bots.contains_key(room_id) {
            while self.store_bots.len() >= MAX_LIVE_ROOMS {
                let Some(oldest) = self.store_bots_order.pop_front() else {
                    break;
                };
                self.store_bots.remove(&oldest);
            }
            self.store_bots_order.push_back(room_id.to_owned());
        }
        self.store_bots.insert(room_id.to_owned(), bots);
    }

    fn record_live(&mut self, room_id: &str, key: EntryKey, entry: Option<BridgeEntry>) -> bool {
        if !self.live.contains_key(room_id) {
            while self.live.len() >= MAX_LIVE_ROOMS {
                let Some(oldest) = self.live_order.pop_front() else {
                    break;
                };
                self.live.remove(&oldest);
            }
            self.live_order.push_back(room_id.to_owned());
        }
        let map = self.live.entry(room_id.to_owned()).or_default();
        let cap = MAX_EVENTS_PER_TYPE * EVENT_TYPES.len();
        if map.len() >= cap && !map.contains_key(&key) {
            return false;
        }
        map.insert(key, entry.clone()) != Some(entry)
    }

    fn merged(&self, room_id: &str, store: &EntryMap) -> RoomBridge {
        let mut combined = store.clone();
        if let Some(fetched) = self.fetched.get(room_id) {
            for (k, v) in fetched {
                combined.insert(k.clone(), v.clone());
            }
        }
        if let Some(live) = self.live.get(room_id) {
            for (k, v) in live {
                combined.insert(k.clone(), v.clone());
            }
        }
        aggregate_entries(combined.values().flatten())
    }
}

/// Per-session cache of room bridge state across `state_store`, one-shot MSC4186 lookups,
/// and live sync updates.
#[derive(Clone, Default)]
pub(super) struct BridgeStates(Arc<Mutex<Cache>>);

/// Hand-written: room IDs, bot IDs, and network names stay out of logs.
impl fmt::Debug for BridgeStates {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cache = self.lock();
        f.debug_struct("BridgeStates")
            .field("fetched", &cache.fetched.len())
            .field("in_flight", &cache.in_flight.len())
            .field("live", &cache.live.len())
            .field("store_bots", &cache.store_bots.len())
            .finish()
    }
}

struct InFlightGuard {
    cache: Arc<Mutex<Cache>>,
    room_id: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .in_flight
            .remove(&self.room_id);
    }
}

impl BridgeStates {
    fn lock(&self) -> MutexGuard<'_, Cache> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reads the room's current bridge state from the local store plus any fetched/live
    /// entries. Never sends a network request.
    pub(super) async fn for_room(&self, room: &Room) -> RoomBridge {
        let store = load_from_store(room).await;
        let store_bots: Vec<OwnedUserId> = store
            .values()
            .flatten()
            .filter_map(|e| e.bot.clone())
            .collect();
        let room_id = room.room_id().as_str();
        let mut cache = self.lock();
        cache.record_store_bots(room_id, store_bots);
        cache.merged(room_id, &store)
    }

    /// Records a live `m.bridge` / `uk.half-shot.bridge` event from sync; returns `true`
    /// when the stored override changed.
    fn apply_live_event(&self, room_id: &str, raw_json: &str) -> bool {
        let Some((key, entry)) = parse_raw_state_event(raw_json) else {
            return false;
        };
        self.lock().record_live(room_id, key, entry)
    }

    /// Drops cached entries for a room (called when the room is left).
    fn remove(&self, room_id: &str) -> bool {
        let mut cache = self.lock();
        let mut removed = false;
        if cache.fetched.remove(room_id).is_some() {
            cache.fetched_order.retain(|id| id != room_id);
            removed = true;
        }
        if cache.live.remove(room_id).is_some() {
            cache.live_order.retain(|id| id != room_id);
            removed = true;
        }
        if cache.store_bots.remove(room_id).is_some() {
            cache.store_bots_order.retain(|id| id != room_id);
            removed = true;
        }
        removed
    }

    /// Clears live overrides and fetched flags after missed sync responses (`Lagged`) so
    /// subsequent opens re-fetch fresh state.
    fn clear_live(&self) {
        let mut cache = self.lock();
        cache.live.clear();
        cache.live_order.clear();
        cache.fetched.clear();
        cache.fetched_order.clear();
    }

    /// Whether any user in `users` matches a currently known bridge bot in any room.
    pub(super) fn touches_known_bot<'a>(
        &self,
        users: impl IntoIterator<Item = &'a OwnedUserId>,
    ) -> bool {
        let cache = self.lock();
        for user in users {
            let in_fetched = cache.fetched.values().any(|entries| {
                entries
                    .values()
                    .flatten()
                    .any(|e| e.bot.as_ref() == Some(user))
            });
            if in_fetched {
                return true;
            }
            let in_live = cache.live.values().any(|entries| {
                entries
                    .values()
                    .flatten()
                    .any(|e| e.bot.as_ref() == Some(user))
            });
            if in_live {
                return true;
            }
            if cache.store_bots.values().any(|bots| bots.contains(user)) {
                return true;
            }
        }
        false
    }

    /// Lazily fetches `m.bridge` and `uk.half-shot.bridge` once per joined room when the
    /// local state store has none yet (working around `SyncService`'s fixed
    /// `DEFAULT_REQUIRED_STATE`). Transient errors leave the room uncached so reopening
    /// retries.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn ensure_fetched(
        &self,
        room_id: &str,
        client: &Client,
        left: &LeftRooms,
        events: &UnboundedSender<MatrixEvent>,
        own_refresh: &Arc<watch::Sender<u64>>,
        refresh: &Arc<Refresh>,
        fetches: &mut rt::JoinSet<()>,
    ) {
        while fetches.try_join_next().is_some() {}
        let Ok(owned_room_id) = RoomId::parse(room_id) else {
            return;
        };
        let Some(room) = client.get_room(&owned_room_id) else {
            return;
        };
        if room.state() != RoomState::Joined || left.gone(&room) {
            return;
        }
        {
            let mut cache = self.lock();
            if cache.fetched.contains_key(room_id) || !cache.in_flight.insert(room_id.to_owned()) {
                return;
            }
        }
        let states = self.clone();
        let client = client.clone();
        let left = left.clone();
        let events = events.clone();
        let own_refresh = own_refresh.clone();
        let refresh = refresh.clone();
        let room_key = room_id.to_owned();
        fetches.spawn(async move {
            let _guard = InFlightGuard {
                cache: states.0.clone(),
                room_id: room_key.clone(),
            };
            let store = load_from_store(&room).await;
            if !store.is_empty() {
                let store_bots: Vec<OwnedUserId> = store
                    .values()
                    .flatten()
                    .filter_map(|e| e.bot.clone())
                    .collect();
                let merged = {
                    let mut cache = states.lock();
                    cache.record_store_bots(&room_key, store_bots);
                    cache.record_fetched(&room_key, EntryMap::new());
                    cache.merged(&room_key, &store)
                };
                if !merged.networks.is_empty() {
                    let _ = events.send(MatrixEvent::RoomBridges {
                        room_id: room_key,
                        networks: merged.networks,
                    });
                }
                return;
            }
            let req = build_bridge_state_request(owned_room_id.clone());
            let config = RequestConfig::new().disable_retry().timeout(FETCH_TIMEOUT);
            let answer =
                rt::timeout(FETCH_TIMEOUT, client.send(req).with_request_config(config)).await;
            match answer {
                Ok(Ok(response)) => {
                    if room.state() != RoomState::Joined || left.gone(&room) {
                        return;
                    }
                    let mut parsed = EntryMap::new();
                    let mut counts = [0usize; EVENT_TYPES.len()];
                    if let Some(synced) = response.rooms.get(&owned_room_id) {
                        for raw in &synced.required_state {
                            if !is_bridge_event(raw) {
                                continue;
                            }
                            if let Some((key, entry)) = parse_raw_state_event(raw.json().get()) {
                                let slot = usize::from(key.rank);
                                if counts[slot] >= MAX_EVENTS_PER_TYPE && !parsed.contains_key(&key)
                                {
                                    continue;
                                }
                                if parsed.insert(key, entry).is_none() {
                                    counts[slot] += 1;
                                }
                            }
                        }
                    }
                    let (before, after) = {
                        let mut cache = states.lock();
                        let before = cache.merged(&room_key, &store);
                        cache.record_fetched(&room_key, parsed);
                        let after = cache.merged(&room_key, &store);
                        (before, after)
                    };
                    if before != after {
                        let _ = events.send(MatrixEvent::RoomBridges {
                            room_id: room_key.clone(),
                            networks: after.networks,
                        });
                        super::manage::bump_refresh(&refresh, &room_key);
                        own_refresh.send_modify(|n| *n = n.wrapping_add(1));
                    }
                }
                Ok(Err(err)) => {
                    tracing::debug!(
                        why = %crate::logsafe::kind(&err),
                        "could not fetch bridge state"
                    );
                }
                Err(_) => {
                    tracing::debug!("timed out fetching bridge state");
                }
            }
        });
    }
}

/// Builds a one-shot MSC4186 request asking only for `m.bridge` and
/// `uk.half-shot.bridge` state in `room_id` (no lists, no timeline, no extensions).
fn build_bridge_state_request(room_id: OwnedRoomId) -> msc4186::Request {
    let mut sub = msc4186::request::RoomSubscription::default();
    sub.required_state = EVENT_TYPES
        .iter()
        .map(|kind| (StateEventType::from(*kind), "*".to_owned()))
        .collect();
    sub.timeline_limit = UInt::from(0u32);
    let mut req = msc4186::Request::new();
    req.conn_id = Some(SLIDING_SYNC_CONN_ID.to_owned());
    req.timeout = Some(Duration::ZERO);
    req.room_subscriptions.insert(room_id, sub);
    req
}

/// Fast type pre-filter so non-bridge events skip full JSON parsing.
fn is_bridge_event<T>(raw: &Raw<T>) -> bool {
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
fn parse_raw_state_event(raw_json: &str) -> Option<(EntryKey, Option<BridgeEntry>)> {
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
fn aggregate_entries<'a>(entries: impl IntoIterator<Item = &'a BridgeEntry>) -> RoomBridge {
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
    RoomBridge { bots, networks }
}

/// Reads `m.bridge` and `uk.half-shot.bridge` events from the room's local state store
/// only (no network request).
async fn load_from_store(room: &Room) -> EntryMap {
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

/// Follows bridge state events in every sync response in the response's own state order
/// (`Before`: state then timeline; `After`: timeline then state).
pub(super) async fn follow_bridges(
    mut updates: broadcast::Receiver<RoomUpdates>,
    client: Client,
    left: LeftRooms,
    bridges: BridgeStates,
    events: UnboundedSender<MatrixEvent>,
    refresh: Arc<Refresh>,
    own_refresh: Arc<watch::Sender<u64>>,
) {
    loop {
        let rooms = match updates.recv().await {
            Ok(rooms) => rooms,
            Err(RecvError::Lagged(_)) => {
                bridges.clear_live();
                super::manage::bump_watched(&refresh);
                own_refresh.send_modify(|n| *n = n.wrapping_add(1));
                continue;
            }
            Err(RecvError::Closed) => break,
        };
        let mut changed_rooms: Vec<OwnedRoomId> = Vec::new();
        let mut left_changed = false;
        for (room_id, update) in &rooms.joined {
            let id = room_id.as_str();
            let mut changed = false;
            match &update.state {
                SyncState::Before(state_events) => {
                    for raw in state_events {
                        if is_bridge_event(raw) {
                            changed |= bridges.apply_live_event(id, raw.json().get());
                        }
                    }
                    for ev in &update.timeline.events {
                        let raw = ev.raw();
                        if is_bridge_event(raw) {
                            changed |= bridges.apply_live_event(id, raw.json().get());
                        }
                    }
                }
                SyncState::After(state_events) => {
                    for ev in &update.timeline.events {
                        let raw = ev.raw();
                        if is_bridge_event(raw) {
                            changed |= bridges.apply_live_event(id, raw.json().get());
                        }
                    }
                    for raw in state_events {
                        if is_bridge_event(raw) {
                            changed |= bridges.apply_live_event(id, raw.json().get());
                        }
                    }
                }
            }
            if changed {
                changed_rooms.push(room_id.clone());
            }
        }
        for room_id in rooms.left.keys() {
            if bridges.remove(room_id.as_str()) {
                left_changed = true;
                let _ = events.send(MatrixEvent::RoomBridges {
                    room_id: room_id.to_string(),
                    networks: Vec::new(),
                });
            }
        }
        for room_id in &changed_rooms {
            if let Some(room) = client.get_room(room_id)
                && room.state() == RoomState::Joined
                && !left.gone(&room)
            {
                let info = bridges.for_room(&room).await;
                let _ = events.send(MatrixEvent::RoomBridges {
                    room_id: room_id.to_string(),
                    networks: info.networks,
                });
            }
            super::manage::bump_refresh(&refresh, room_id.as_str());
        }
        if left_changed || !changed_rooms.is_empty() {
            own_refresh.send_modify(|n| *n = n.wrapping_add(1));
        }
    }
}

/// Re-renders open timelines when the crypto store learns of a new or updated device for
/// any currently known bridge bot (e.g. a late `/keys/query` or bot key rotation).
pub(super) async fn follow_bot_devices(
    client: Client,
    bridges: BridgeStates,
    own_refresh: Arc<watch::Sender<u64>>,
) {
    let Ok(stream) = client.encryption().devices_stream().await else {
        return;
    };
    let mut stream = std::pin::pin!(stream);
    while let Some(updates) = stream.next().await {
        if bridges.touches_known_bot(updates.new.keys().chain(updates.changed.keys())) {
            own_refresh.send_modify(|n| *n = n.wrapping_add(1));
        }
    }
}

/// Extracts the base64 Curve25519 key of the device that created the Megolm session.
fn megolm_curve25519_key(info: &EncryptionInfo) -> Option<&str> {
    match &info.algorithm_info {
        AlgorithmInfo::MegolmV1AesSha2 { curve25519_key, .. } if !curve25519_key.is_empty() => {
            Some(curve25519_key.as_str())
        }
        AlgorithmInfo::MegolmV1AesSha2 { .. } | AlgorithmInfo::OlmV1Curve25519AesSha2 { .. } => {
            None
        }
    }
}

/// Pure decision: clears [`Shield::SenderMismatch`] only when the Megolm session's
/// Curve25519 key belongs to one of the room's bridge bot devices. All other shields stay
/// untouched.
fn should_clear_sender_mismatch(
    shield: Option<Shield>,
    megolm_key: Option<&str>,
    bot_keys: &HashSet<String>,
) -> bool {
    matches!(shield, Some(Shield::SenderMismatch))
        && megolm_key.is_some_and(|key| bot_keys.contains(key))
}

/// Clears [`Shield::SenderMismatch`] on interactive timeline `messages` whose Megolm
/// session key belongs to a non-blacklisted device of one of `bridge.bots`, read strictly
/// from the local crypto store (no network requests).
///
/// Covers both ghost users and double-puppeted own messages sent via the bridge.
/// Messages encrypted by any other user/device keep [`Shield::SenderMismatch`], and all
/// other shields remain unchanged.
pub(super) async fn clear_known_bridge_shields(
    room: &Room,
    messages: &mut [Message],
    items: &Vector<Arc<TimelineItem>>,
    bridge: &RoomBridge,
) {
    if bridge.bots.is_empty()
        || !messages
            .iter()
            .any(|message| message.shield == Some(Shield::SenderMismatch))
    {
        return;
    }
    let encryption = room.client().encryption();
    let mut bot_keys = HashSet::new();
    for bot in &bridge.bots {
        let devices = match encryption.get_user_devices(bot).await {
            Ok(devices) => devices,
            Err(err) => {
                tracing::debug!(
                    why = %crate::logsafe::kind(&err),
                    "could not read bridge bot devices from crypto store"
                );
                continue;
            }
        };
        for device in devices.devices() {
            if device.is_blacklisted() {
                continue;
            }
            if let Some(key) = device.curve25519_key() {
                bot_keys.insert(key.to_base64());
            }
        }
    }
    if bot_keys.is_empty() {
        return;
    }
    let keys_by_id: HashMap<&str, &str> = items
        .iter()
        .filter_map(|item| {
            let info = item.as_event()?.encryption_info()?;
            let key = megolm_curve25519_key(info)?;
            Some((item.unique_id().0.as_str(), key))
        })
        .collect();
    for message in messages {
        let key = keys_by_id.get(message.id.as_str()).copied();
        if should_clear_sender_mismatch(message.shield, key, &bot_keys) {
            message.shield = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use matrix_sdk::ruma::owned_user_id;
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
    fn shield_suppression_decision_is_strict() {
        let bot_keys: HashSet<String> = ["BOT_KEY_A".to_owned(), "BOT_KEY_B".to_owned()].into();
        let empty_keys = HashSet::new();

        // Matching bridge bot device key clears SenderMismatch (ghost or double-puppeted own).
        assert!(should_clear_sender_mismatch(
            Some(Shield::SenderMismatch),
            Some("BOT_KEY_A"),
            &bot_keys,
        ));
        assert!(should_clear_sender_mismatch(
            Some(Shield::SenderMismatch),
            Some("BOT_KEY_B"),
            &bot_keys,
        ));
        // Unrecognised key, missing key, or unbridged room keeps SenderMismatch.
        assert!(!should_clear_sender_mismatch(
            Some(Shield::SenderMismatch),
            Some("ATTACKER_KEY"),
            &bot_keys,
        ));
        assert!(!should_clear_sender_mismatch(
            Some(Shield::SenderMismatch),
            None,
            &bot_keys,
        ));
        assert!(!should_clear_sender_mismatch(
            Some(Shield::SenderMismatch),
            Some("BOT_KEY_A"),
            &empty_keys,
        ));
        // No other shield is ever cleared, even if the key matches the bot.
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
            ));
        }
    }

    #[test]
    fn live_override_adds_unbridges_and_tracks_known_bots() {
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
        assert!(states.touches_known_bot([&bot]));
        assert!(!states.touches_known_bot([&other]));

        let merged = states.lock().merged("!r:example.org", &EntryMap::new());
        assert_eq!(merged.bots, vec![bot.clone()]);
        assert_eq!(merged.networks, vec!["Signal"]);

        // Unbridging replaces the entry with None and drops the bot from touches_known_bot.
        let remove = json!({
            "type": "m.bridge",
            "state_key": "s1",
            "content": {}
        })
        .to_string();
        assert!(states.apply_live_event("!r:example.org", &remove));
        assert!(!states.touches_known_bot([&bot]));
        let merged = states.lock().merged("!r:example.org", &EntryMap::new());
        assert!(merged.bots.is_empty());
        assert!(merged.networks.is_empty());

        // Debug redaction: zero room IDs, user IDs, or network names leak.
        let entry = BridgeEntry {
            bot: Some(bot.clone()),
            network: Some("SignalSecret".into()),
        };
        let room_bridge = RoomBridge {
            bots: vec![bot],
            networks: vec!["SignalSecret".into()],
        };
        for text in [
            format!("{entry:?}"),
            format!("{room_bridge:?}"),
            format!("{states:?}"),
        ] {
            for secret in ["example.org", "signalbot", "SignalSecret", "!r:"] {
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
        assert_eq!(
            info.bots,
            vec![
                owned_user_id!("@signalbot:example.org"),
                owned_user_id!("@ircbot:example.org"),
            ]
        );
        assert_eq!(info.networks, vec!["Signal", "IRC"]);
        assert!(states.touches_known_bot([&owned_user_id!("@signalbot:example.org")]));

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
}
