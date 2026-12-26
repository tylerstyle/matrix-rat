//! Room bridge state (`m.bridge` and `uk.half-shot.bridge`, MSC2346) and UI-only
//! suppression of [`Shield::SenderMismatch`] for the room's own bridge bot.
//!
//! `matrix-sdk-ui 0.20.0`'s `SyncService` hardcodes `DEFAULT_REQUIRED_STATE` without
//! `m.bridge` or `uk.half-shot.bridge`, and under MSC4186 (`State::After`) `matrix-sdk-base`
//! only writes `required_state` into the room state store (not live state events arriving
//! in `timeline`). This module therefore:
//! 1. Reads any bridge state already stored locally (`room.get_state_events`).
//! 2. Fetches `m.bridge` and `uk.half-shot.bridge` lazily once per opened room via a
//!    single serialized worker (`BridgeFetcher`) sending one-shot MSC4186 sliding-sync
//!    requests scoped to that room (`conn_id = "bridge-state"`, `timeline_limit: 0`, no
//!    extensions so `to_device`/`e2ee` state is untouched). Duplicate requests coalesce,
//!    and the most recently opened room runs next.
//! 3. Marks `RoomBridge::pending` while a room's lookup is queued or in flight (when the
//!    local store has no bridge events yet), holding back `Shield::SenderMismatch` instead
//!    of flashing a false red `⚠` before failing closed on an unbridged, errored, or
//!    timed-out lookup.
//! 4. Follows live bridge state changes across all sync responses
//!    (`subscribe_to_all_room_updates`) using the response's `Before`/`After` ordering.
//! 5. Caches each bridge bot's non-blacklisted Curve25519 keys per bot in memory (filled
//!    lazily from the local crypto store, never the network), invalidated by
//!    `devices_stream` updates (`new`/`changed`), room bot changes, and `Lagged`.
//!    (`matrix-sdk-crypto 0.20.0`'s `DeviceUpdates` maps `new` and `changed` only and
//!    omits `DeviceChanges::deleted`; rotations/blacklisting still invalidate via
//!    `new`/`changed`, while pure deletion without replacement refreshes on bot-set
//!    change, `Lagged`, or restart.)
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
use tokio::sync::{Notify, watch};

use super::MatrixEvent;
use super::left::LeftRooms;
use crate::model::{Message, Shield};
use crate::rt;
use crate::text::{is_blank, sanitize_line, truncate};

/// Bridge state event types (canonical first, legacy second).
const EVENT_TYPES: [&str; 2] = ["m.bridge", "uk.half-shot.bridge"];
/// Display width cap for a single bridge network label (e.g. `"Signal"`).
const NETWORK_MAX_COLS: usize = 32;
/// Maximum state events read per type in one room.
const MAX_EVENTS_PER_TYPE: usize = 64;
/// Maximum rooms kept in the per-session fetched snapshot cache (and pending queue).
const MAX_FETCHED_ROOMS: usize = 512;
/// Maximum rooms tracked in live overrides / store bot maps.
const MAX_LIVE_ROOMS: usize = 2048;
/// Maximum bridge bots kept in the in-memory Curve25519 key cache.
const MAX_CACHED_BOTS: usize = 512;
/// Timeout for a one-shot MSC4186 bridge-state lookup.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// Dedicated sliding-sync connection ID (<= 16 bytes per MSC4186) serialized across all
/// bridge lookups so requests never collide with `SyncService` or each other.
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
    /// True while a one-shot MSC4186 lookup for this room is queued or in flight and the
    /// local state store had no bridge events yet.
    pub pending: bool,
}

/// Hand-written: bot user IDs and network names stay out of logs.
impl fmt::Debug for RoomBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RoomBridge")
            .field("bots", &self.bots.len())
            .field("networks", &self.networks.len())
            .field("pending", &self.pending)
            .finish()
    }
}

type EntryMap = BTreeMap<EntryKey, Option<BridgeEntry>>;

#[derive(Default)]
struct Cache {
    /// Rooms already looked up via one-shot MSC4186 (or already populated in `state_store`).
    fetched: HashMap<String, EntryMap>,
    fetched_order: VecDeque<String>,
    /// Rooms whose one-shot MSC4186 lookup is queued or currently on the wire.
    pending: HashSet<String>,
    /// Serialized queue of rooms waiting for the single fetch worker (popped from back so
    /// the most recently opened room runs next).
    queue: VecDeque<OwnedRoomId>,
    /// Live state event overrides received from sync responses (take precedence over
    /// `fetched` and `state_store`). A `None` value records an unbridged or redacted event.
    live: HashMap<String, EntryMap>,
    live_order: VecDeque<String>,
    /// Bots discovered from the SDK's local state store, kept so `devices_stream` updates
    /// also trigger refreshes for rooms loaded purely from store (e.g. sync v2).
    store_bots: HashMap<String, Vec<OwnedUserId>>,
    store_bots_order: VecDeque<String>,
    /// Per-bot cache of non-blacklisted Curve25519 device keys (base64), read from the
    /// local crypto store on first need and invalidated on device updates or bot changes.
    bot_keys: HashMap<OwnedUserId, HashSet<String>>,
    bot_keys_order: VecDeque<OwnedUserId>,
    /// Monotonic counter bumped on every bot-key invalidation so an in-flight async crypto
    /// store read cannot overwrite newer state with a stale snapshot.
    bot_key_epoch: u64,
    /// Monotonic counter bumped only on `RecvError::Lagged`, allowing open timelines to
    /// re-queue their bridge lookup without retrying failed fetches in a loop.
    lag_epoch: u64,
    /// Set `true` whenever the fetch loop is down (panic/exit/exhaustion) so `enqueue`
    /// fails closed instead of marking rooms `pending` forever and hiding `⚠` shields.
    fetcher_dead: bool,
}

impl Cache {
    fn record_fetched(&mut self, room_id: &str, entries: EntryMap) {
        if !self.fetched.contains_key(room_id) {
            while self.fetched.len() >= MAX_FETCHED_ROOMS {
                let Some(oldest) = self.fetched_order.pop_front() else {
                    break;
                };
                if let Some(evicted) = self.fetched.remove(&oldest) {
                    let bots: Vec<OwnedUserId> = evicted
                        .values()
                        .flatten()
                        .filter_map(|e| e.bot.clone())
                        .collect();
                    self.invalidate_bots(&bots);
                }
            }
            self.fetched_order.push_back(room_id.to_owned());
        }
        self.fetched.insert(room_id.to_owned(), entries);
    }

    fn record_store_bots(&mut self, room_id: &str, bots: Vec<OwnedUserId>) {
        if bots.is_empty() {
            if let Some(prev) = self.store_bots.remove(room_id) {
                self.store_bots_order.retain(|id| id != room_id);
                self.invalidate_bots(&prev);
            }
            return;
        }
        if let Some(prev) = self.store_bots.get(room_id)
            && *prev != bots
        {
            let prev = prev.clone();
            self.invalidate_bots(&prev);
            self.invalidate_bots(&bots);
        }
        if !self.store_bots.contains_key(room_id) {
            while self.store_bots.len() >= MAX_LIVE_ROOMS {
                let Some(oldest) = self.store_bots_order.pop_front() else {
                    break;
                };
                if let Some(evicted) = self.store_bots.remove(&oldest) {
                    self.invalidate_bots(&evicted);
                }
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
                if let Some(evicted) = self.live.remove(&oldest) {
                    let bots: Vec<OwnedUserId> = evicted
                        .values()
                        .flatten()
                        .filter_map(|e| e.bot.clone())
                        .collect();
                    self.invalidate_bots(&bots);
                }
            }
            self.live_order.push_back(room_id.to_owned());
        }
        let map = self.live.entry(room_id.to_owned()).or_default();
        let cap = MAX_EVENTS_PER_TYPE * EVENT_TYPES.len();
        if map.len() >= cap && !map.contains_key(&key) {
            return false;
        }
        let prev = map.insert(key, entry.clone());
        if prev.as_ref() == Some(&entry) {
            return false;
        }
        let old_bot = prev.flatten().and_then(|e| e.bot);
        let new_bot = entry.and_then(|e| e.bot);
        if old_bot != new_bot {
            if let Some(bot) = old_bot {
                self.invalidate_bot(&bot);
            }
            if let Some(bot) = new_bot {
                self.invalidate_bot(&bot);
            }
        }
        true
    }

    fn invalidate_bot(&mut self, bot: &OwnedUserId) {
        self.bot_key_epoch = self.bot_key_epoch.wrapping_add(1);
        if self.bot_keys.remove(bot).is_some() {
            self.bot_keys_order.retain(|id| id != bot);
        }
    }

    fn invalidate_bots(&mut self, bots: &[OwnedUserId]) {
        for bot in bots {
            self.invalidate_bot(bot);
        }
    }

    fn store_bot_keys(&mut self, bot: OwnedUserId, keys: HashSet<String>, epoch: u64) {
        if self.bot_key_epoch != epoch {
            return;
        }
        if !self.bot_keys.contains_key(&bot) {
            while self.bot_keys.len() >= MAX_CACHED_BOTS {
                let Some(oldest) = self.bot_keys_order.pop_front() else {
                    break;
                };
                self.bot_keys.remove(&oldest);
            }
            self.bot_keys_order.push_back(bot.clone());
        }
        self.bot_keys.insert(bot, keys);
    }

    fn knows_bot(&self, user: &OwnedUserId) -> bool {
        self.fetched.values().any(|entries| {
            entries
                .values()
                .flatten()
                .any(|e| e.bot.as_ref() == Some(user))
        }) || self.live.values().any(|entries| {
            entries
                .values()
                .flatten()
                .any(|e| e.bot.as_ref() == Some(user))
        }) || self.store_bots.values().any(|bots| bots.contains(user))
    }

    fn enqueue(&mut self, room_id: OwnedRoomId) -> (bool, bool) {
        if self.fetcher_dead {
            return (false, false);
        }
        let key = room_id.as_str();
        if self.fetched.contains_key(key) {
            return (false, false);
        }
        if self.pending.contains(key) {
            // Already queued or on the wire (coalesced). If still queued, promote it to
            // the back so the room currently open runs next.
            if let Some(pos) = self.queue.iter().position(|id| id == &room_id) {
                self.queue.remove(pos);
                self.queue.push_back(room_id);
            }
            return (false, false);
        }
        let mut evicted = false;
        while self.queue.len() >= MAX_FETCHED_ROOMS {
            let Some(dropped) = self.queue.pop_front() else {
                break;
            };
            self.pending.remove(dropped.as_str());
            evicted = true;
        }
        self.pending.insert(key.to_owned());
        self.queue.push_back(room_id);
        (true, evicted)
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
        let mut info = aggregate_entries(combined.values().flatten());
        info.pending = store.is_empty() && self.pending.contains(room_id);
        info
    }
}

/// Per-session cache of room bridge state across `state_store`, serialized one-shot
/// MSC4186 lookups, live sync updates, and per-bot Curve25519 device keys.
#[derive(Clone, Default)]
pub(super) struct BridgeStates(Arc<Mutex<Cache>>);

/// Hand-written: room IDs, bot IDs, device keys, and network names stay out of logs.
impl fmt::Debug for BridgeStates {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cache = self.lock();
        f.debug_struct("BridgeStates")
            .field("fetched", &cache.fetched.len())
            .field("pending", &cache.pending.len())
            .field("queued", &cache.queue.len())
            .field("live", &cache.live.len())
            .field("store_bots", &cache.store_bots.len())
            .field("bot_keys", &cache.bot_keys.len())
            .finish()
    }
}

/// Handle to the single serialized MSC4186 bridge-state worker for a live session.
///
/// Cloning is cheap. Not attached in `Timelines::new` so offline timeline unit tests
/// perform zero extra HTTP requests.
#[derive(Clone)]
pub(super) struct BridgeFetcher {
    states: BridgeStates,
    client: Client,
    left: LeftRooms,
    notify: Arc<Notify>,
    own_refresh: Arc<watch::Sender<u64>>,
}

impl fmt::Debug for BridgeFetcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BridgeFetcher")
            .field("states", &self.states)
            .finish()
    }
}

impl BridgeFetcher {
    /// Synchronously marks `room_id` as pending (when joined and not already cached) and
    /// queues a serialized one-shot MSC4186 lookup. Duplicate calls coalesce, promoting a
    /// still-queued room to run next.
    pub(super) fn request(&self, room_id: &str) {
        let Ok(owned) = RoomId::parse(room_id) else {
            return;
        };
        let Some(room) = self.client.get_room(&owned) else {
            return;
        };
        if room.state() != RoomState::Joined || self.left.gone(&room) {
            return;
        }
        let (queued, evicted) = self.states.lock().enqueue(owned);
        if queued {
            self.notify.notify_one();
        }
        if evicted {
            self.own_refresh.send_modify(|n| *n = n.wrapping_add(1));
        }
    }
}

/// The room `fetch_one` looks up. However the lookup ends (an answer, an early return, a
/// panic, an abort on shutdown), the room is no longer `pending` then and the open
/// timelines are woken, so that they apply the real rule, also to a room that turned out
/// to be unbridged (fail closed). Only a lookup that is queued again leaves both.
struct PendingGuard {
    states: BridgeStates,
    own_refresh: Arc<watch::Sender<u64>>,
    room_id: String,
    mark: PendingMark,
}

/// What has become of the room's `pending` mark.
enum PendingMark {
    /// Still set.
    Set,
    /// Taken off under the lock that stored what the lookup brought. The room may have
    /// been marked for a new lookup since, which is not this one's to undo.
    Cleared,
    /// It stays: the room is in the queue again.
    Requeued,
}

impl PendingGuard {
    fn new(states: &BridgeStates, own_refresh: &Arc<watch::Sender<u64>>, room_id: String) -> Self {
        Self {
            states: states.clone(),
            own_refresh: own_refresh.clone(),
            room_id,
            mark: PendingMark::Set,
        }
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        match self.mark {
            PendingMark::Set => {
                self.states.lock().pending.remove(&self.room_id);
            }
            PendingMark::Cleared => {}
            PendingMark::Requeued => return,
        }
        self.own_refresh.send_modify(|n| *n = n.wrapping_add(1));
    }
}

/// Clears all pending/queued rooms fail-closed if `run_fetch_loop` exits or panics, so
/// `Shield::SenderMismatch` (`⚠`) warnings are never silently suppressed (`A4-5`).
struct FetcherAliveGuard {
    states: BridgeStates,
    own_refresh: Arc<watch::Sender<u64>>,
}

impl Drop for FetcherAliveGuard {
    fn drop(&mut self) {
        self.states.fail_closed(&self.own_refresh);
    }
}

#[cfg(not(target_family = "wasm"))]
type BridgeSpawnFn = Box<dyn FnMut(&mut rt::JoinSet<()>, bool) + Send>;
#[cfg(target_family = "wasm")]
type BridgeSpawnFn = Box<dyn FnMut(&mut rt::JoinSet<()>, bool)>;

/// Supervised long-lived bridge tasks for one session (`run_fetch_loop`,
/// `follow_bridges`, and `follow_bot_devices`), polled from `run_session`'s `select!`.
pub(super) struct BridgeTasks {
    fetch_loop: crate::reply_guard::SupervisedTask<BridgeSpawnFn>,
    follow_bridges: crate::reply_guard::SupervisedTask<BridgeSpawnFn>,
    follow_bot_devices: crate::reply_guard::SupervisedTask<BridgeSpawnFn>,
}

impl BridgeTasks {
    pub(super) async fn step(&mut self) -> crate::reply_guard::SupervisedOutcome {
        tokio::select! {
            out = self.fetch_loop.step() => out,
            out = self.follow_bridges.step() => out,
            out = self.follow_bot_devices.step() => out,
        }
    }

    pub(super) fn abort_all(&mut self) {
        self.fetch_loop.abort_all();
        self.follow_bridges.abort_all();
        self.follow_bot_devices.abort_all();
    }
}

impl BridgeStates {
    fn lock(&self) -> MutexGuard<'_, Cache> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Fails closed when the bridge fetch loop dies: clears every queued/pending room,
    /// refuses new `pending` marks while down, and bumps `own_refresh` so open timelines
    /// stop suppressing `Shield::SenderMismatch` warnings immediately.
    pub(super) fn fail_closed(&self, own_refresh: &watch::Sender<u64>) {
        let mut cache = self.lock();
        let had_pending = !cache.pending.is_empty() || !cache.queue.is_empty();
        cache.pending.clear();
        cache.queue.clear();
        cache.fetcher_dead = true;
        drop(cache);
        if had_pending {
            own_refresh.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    /// Marks the bridge fetch loop live again after a supervised respawn and advances
    /// `lag_epoch` + `own_refresh` so open timelines re-request their bridge state.
    pub(super) fn mark_fetcher_alive(&self, own_refresh: &watch::Sender<u64>) {
        let mut cache = self.lock();
        cache.fetcher_dead = false;
        cache.lag_epoch = cache.lag_epoch.wrapping_add(1);
        drop(cache);
        own_refresh.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Starts the three supervised bridge tasks (`run_fetch_loop`, `follow_bridges`, and
    /// `follow_bot_devices`) and returns the [`BridgeFetcher`] handle plus supervisor.
    pub(super) fn start_supervised_tasks(
        &self,
        client: Client,
        left: LeftRooms,
        events: crate::matrix::MatrixEventTx,
        own_refresh: Arc<watch::Sender<u64>>,
        initial_updates: tokio::sync::broadcast::Receiver<matrix_sdk::sync::RoomUpdates>,
    ) -> (BridgeFetcher, BridgeTasks) {
        let notify = Arc::new(Notify::new());
        let fetcher = BridgeFetcher {
            states: self.clone(),
            client: client.clone(),
            left: left.clone(),
            notify: notify.clone(),
            own_refresh: own_refresh.clone(),
        };

        let fetch_loop = {
            let states = self.clone();
            let client = client.clone();
            let left = left.clone();
            let notify = notify.clone();
            let events = events.clone();
            let own_refresh = own_refresh.clone();
            let spawn: BridgeSpawnFn =
                Box::new(move |set: &mut rt::JoinSet<()>, is_restart: bool| {
                    if is_restart {
                        states.mark_fetcher_alive(&own_refresh);
                    } else {
                        states.lock().fetcher_dead = false;
                    }
                    set.spawn(run_fetch_loop(
                        states.clone(),
                        client.clone(),
                        left.clone(),
                        notify.clone(),
                        events.clone(),
                        own_refresh.clone(),
                    ));
                });
            crate::reply_guard::SupervisedTask::new("bridge::fetch_loop", spawn)
        };

        let follow_bridges = {
            let mut initial = Some(initial_updates);
            let states = self.clone();
            let client = client.clone();
            let left = left.clone();
            let events = events.clone();
            let own_refresh = own_refresh.clone();
            let spawn: BridgeSpawnFn =
                Box::new(move |set: &mut rt::JoinSet<()>, is_restart: bool| {
                    let updates = initial
                        .take()
                        .unwrap_or_else(|| client.subscribe_to_all_room_updates());
                    if is_restart {
                        states.clear_live();
                        own_refresh.send_modify(|n| *n = n.wrapping_add(1));
                    }
                    set.spawn(follow_bridges(
                        updates,
                        client.clone(),
                        left.clone(),
                        states.clone(),
                        events.clone(),
                        own_refresh.clone(),
                    ));
                });
            crate::reply_guard::SupervisedTask::new("bridge::follow_bridges", spawn)
        };

        let follow_bot_devices = {
            let states = self.clone();
            let client = client.clone();
            let own_refresh = own_refresh.clone();
            let spawn: BridgeSpawnFn =
                Box::new(move |set: &mut rt::JoinSet<()>, _is_restart: bool| {
                    set.spawn(follow_bot_devices(
                        client.clone(),
                        states.clone(),
                        own_refresh.clone(),
                    ));
                });
            crate::reply_guard::SupervisedTask::new("bridge::follow_bot_devices", spawn)
        };

        (
            fetcher,
            BridgeTasks {
                fetch_loop,
                follow_bridges,
                follow_bot_devices,
            },
        )
    }

    /// Starts the single serialized MSC4186 lookup worker on `tasks` and returns a handle
    /// used to enqueue rooms synchronously before opening their timelines or room info.
    #[cfg(test)]
    pub(super) fn start_fetcher(
        &self,
        client: Client,
        left: LeftRooms,
        events: crate::matrix::MatrixEventTx,
        own_refresh: Arc<watch::Sender<u64>>,
        tasks: &mut rt::JoinSet<()>,
    ) -> BridgeFetcher {
        self.lock().fetcher_dead = false;
        let notify = Arc::new(Notify::new());
        let fetcher = BridgeFetcher {
            states: self.clone(),
            client: client.clone(),
            left: left.clone(),
            notify: notify.clone(),
            own_refresh: own_refresh.clone(),
        };
        tasks.spawn(run_fetch_loop(
            self.clone(),
            client,
            left,
            notify,
            events,
            own_refresh,
        ));
        fetcher
    }

    /// Current lag epoch (incremented only when `follow_bridges` observes `RecvError::Lagged`).
    pub(super) fn lag_epoch(&self) -> u64 {
        self.lock().lag_epoch
    }

    /// Reads the room's current bridge state from the local store plus any fetched/live
    /// entries and pending flag. Never sends a network request.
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

    /// Returns cached Curve25519 keys for `bots`, any bots missing from the cache, and the
    /// current invalidation epoch to guard storing freshly read keys.
    fn cached_bot_keys(&self, bots: &[OwnedUserId]) -> (HashSet<String>, Vec<OwnedUserId>, u64) {
        let cache = self.lock();
        let mut keys = HashSet::new();
        let mut missing = Vec::new();
        for bot in bots {
            if let Some(cached) = cache.bot_keys.get(bot) {
                keys.extend(cached.iter().cloned());
            } else {
                missing.push(bot.clone());
            }
        }
        (keys, missing, cache.bot_key_epoch)
    }

    fn store_bot_keys(&self, bot: OwnedUserId, keys: HashSet<String>, epoch: u64) {
        self.lock().store_bot_keys(bot, keys, epoch);
    }

    /// Records a live `m.bridge` / `uk.half-shot.bridge` event from sync; returns `true`
    /// when the stored override changed (and invalidates cached keys for changed bots).
    fn apply_live_event(&self, room_id: &str, raw_json: &str) -> bool {
        let Some((key, entry)) = parse_raw_state_event(raw_json) else {
            return false;
        };
        self.lock().record_live(room_id, key, entry)
    }

    /// Drops cached and queued entries for a room (called when the room is left).
    fn remove(&self, room_id: &str) -> bool {
        let mut cache = self.lock();
        let mut removed = false;
        let mut bots_to_invalidate = Vec::new();
        if let Some(prev) = cache.fetched.remove(room_id) {
            cache.fetched_order.retain(|id| id != room_id);
            bots_to_invalidate.extend(prev.values().flatten().filter_map(|e| e.bot.clone()));
            removed = true;
        }
        if let Some(prev) = cache.live.remove(room_id) {
            cache.live_order.retain(|id| id != room_id);
            bots_to_invalidate.extend(prev.values().flatten().filter_map(|e| e.bot.clone()));
            removed = true;
        }
        if let Some(prev) = cache.store_bots.remove(room_id) {
            cache.store_bots_order.retain(|id| id != room_id);
            bots_to_invalidate.extend(prev);
            removed = true;
        }
        if cache.pending.remove(room_id) {
            cache.queue.retain(|id| id.as_str() != room_id);
            removed = true;
        }
        cache.invalidate_bots(&bots_to_invalidate);
        removed
    }

    /// Clears live overrides, fetched snapshots, and cached bot keys after missed sync
    /// responses (`Lagged`), advancing `lag_epoch` so open timelines re-fetch fresh state.
    fn clear_live(&self) {
        let mut cache = self.lock();
        cache.lag_epoch = cache.lag_epoch.wrapping_add(1);
        cache.live.clear();
        cache.live_order.clear();
        cache.fetched.clear();
        cache.fetched_order.clear();
        cache.bot_keys.clear();
        cache.bot_keys_order.clear();
        cache.bot_key_epoch = cache.bot_key_epoch.wrapping_add(1);
    }

    /// Invalidates cached device keys for any updated user and returns `true` when any
    /// updated user was cached or matches a currently known bridge bot.
    pub(super) fn on_devices_updated<'a>(
        &self,
        users: impl IntoIterator<Item = &'a OwnedUserId>,
    ) -> bool {
        let mut cache = self.lock();
        let mut relevant = false;
        for user in users {
            let known = cache.knows_bot(user);
            let cached = cache.bot_keys.contains_key(user);
            if known || cached {
                cache.invalidate_bot(user);
                relevant = true;
            }
        }
        relevant
    }
}

/// Runs queued one-shot MSC4186 lookups strictly one at a time on [`SLIDING_SYNC_CONN_ID`].
async fn run_fetch_loop(
    states: BridgeStates,
    client: Client,
    left: LeftRooms,
    notify: Arc<Notify>,
    events: crate::matrix::MatrixEventTx,
    own_refresh: Arc<watch::Sender<u64>>,
) {
    let _alive = FetcherAliveGuard {
        states: states.clone(),
        own_refresh: own_refresh.clone(),
    };
    loop {
        let next = states.lock().queue.pop_back();
        let Some(room_id) = next else {
            notify.notified().await;
            continue;
        };
        fetch_one(
            &states,
            &client,
            &left,
            &notify,
            &events,
            &own_refresh,
            room_id,
        )
        .await;
    }
}

async fn fetch_one(
    states: &BridgeStates,
    client: &Client,
    left: &LeftRooms,
    notify: &Notify,
    events: &crate::matrix::MatrixEventTx,
    own_refresh: &Arc<watch::Sender<u64>>,
    owned_room_id: OwnedRoomId,
) {
    let room_key = owned_room_id.to_string();
    let mut guard = PendingGuard::new(states, own_refresh, room_key.clone());
    let Some(room) = client.get_room(&owned_room_id) else {
        return;
    };
    if room.state() != RoomState::Joined || left.gone(&room) {
        return;
    }
    let started_lag = states.lag_epoch();
    let store = load_from_store(&room).await;
    if !store.is_empty() {
        let store_bots: Vec<OwnedUserId> = store
            .values()
            .flatten()
            .filter_map(|e| e.bot.clone())
            .collect();
        let merged = {
            let mut cache = states.lock();
            cache.pending.remove(&room_key);
            cache.record_store_bots(&room_key, store_bots);
            cache.record_fetched(&room_key, EntryMap::new());
            cache.merged(&room_key, &store)
        };
        guard.mark = PendingMark::Cleared;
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
    let answer = rt::timeout(FETCH_TIMEOUT, client.send(req).with_request_config(config)).await;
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
                        if counts[slot] >= MAX_EVENTS_PER_TYPE && !parsed.contains_key(&key) {
                            continue;
                        }
                        if parsed.insert(key, entry).is_none() {
                            counts[slot] += 1;
                        }
                    }
                }
            }
            let (requeued, networks_changed) = {
                let mut cache = states.lock();
                if cache.lag_epoch != started_lag {
                    // Sync lagged while this lookup was on the wire: discard the possibly
                    // stale snapshot and re-queue once under the new lag epoch so an open
                    // timeline does not flash ⚠ or stay stuck without bridge state.
                    if !cache.queue.contains(&owned_room_id) {
                        cache.queue.push_front(owned_room_id.clone());
                    }
                    (true, None)
                } else {
                    cache.pending.remove(&room_key);
                    let before = cache.merged(&room_key, &store);
                    cache.record_fetched(&room_key, parsed);
                    let after = cache.merged(&room_key, &store);
                    if before.bots != after.bots {
                        cache.invalidate_bots(&before.bots);
                        cache.invalidate_bots(&after.bots);
                    }
                    (
                        false,
                        (before.networks != after.networks).then_some(after.networks),
                    )
                }
            };
            if requeued {
                guard.mark = PendingMark::Requeued;
                notify.notify_one();
                return;
            }
            guard.mark = PendingMark::Cleared;
            if let Some(networks) = networks_changed {
                let _ = events.send(MatrixEvent::RoomBridges {
                    room_id: room_key,
                    networks,
                });
            }
        }
        Ok(Err(err)) => {
            tracing::debug!(
                why = %crate::logsafe::kind(&err),
                "could not fetch bridge state"
            );
        }
        Err(_) => tracing::debug!("timed out fetching bridge state"),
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
    RoomBridge {
        bots,
        networks,
        pending: false,
    }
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
    events: crate::matrix::MatrixEventTx,
    own_refresh: Arc<watch::Sender<u64>>,
) {
    loop {
        let rooms = match updates.recv().await {
            Ok(rooms) => rooms,
            Err(RecvError::Lagged(_)) => {
                bridges.clear_live();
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
        }
        if left_changed || !changed_rooms.is_empty() {
            own_refresh.send_modify(|n| *n = n.wrapping_add(1));
        }
    }
}

/// Invalidates cached bot keys and re-renders open timelines when the crypto store learns
/// of a new or updated device for any currently known (or cached) bridge bot.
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
        if bridges.on_devices_updated(updates.new.keys().chain(updates.changed.keys())) {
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

/// Pure decision: clears [`Shield::SenderMismatch`] while the room's bridge fetch is
/// pending (to avoid flashing a false red `⚠`), or once settled when the Megolm session's
/// Curve25519 key belongs to one of the room's bridge bot devices. All other shields stay
/// untouched.
fn should_clear_sender_mismatch(
    shield: Option<Shield>,
    megolm_key: Option<&str>,
    bot_keys: &HashSet<String>,
    pending: bool,
) -> bool {
    matches!(shield, Some(Shield::SenderMismatch))
        && (pending || megolm_key.is_some_and(|key| bot_keys.contains(key)))
}

/// Clears [`Shield::SenderMismatch`] on interactive timeline `messages` while `bridge` is
/// pending or when the message's Megolm session key belongs to a non-blacklisted device of
/// one of `bridge.bots`. Bot keys are cached in `bridges` and filled strictly from the
/// local crypto store (no network requests).
///
/// Covers both ghost users and double-puppeted own messages sent via the bridge.
/// Messages encrypted by any other user/device keep [`Shield::SenderMismatch`] once
/// `bridge.pending` is `false` (including after a failed/timed-out fetch), and all other
/// shields remain unchanged.
pub(super) async fn clear_known_bridge_shields(
    room: &Room,
    messages: &mut [Message],
    items: &Vector<Arc<TimelineItem>>,
    bridge: &RoomBridge,
    bridges: &BridgeStates,
) {
    if !messages
        .iter()
        .any(|message| message.shield == Some(Shield::SenderMismatch))
    {
        return;
    }
    if bridge.pending {
        for message in messages {
            if message.shield == Some(Shield::SenderMismatch) {
                message.shield = None;
            }
        }
        return;
    }
    if bridge.bots.is_empty() {
        return;
    }
    let (mut bot_keys, missing, epoch) = bridges.cached_bot_keys(&bridge.bots);
    if !missing.is_empty() {
        let encryption = room.client().encryption();
        for bot in missing {
            let devices = match encryption.get_user_devices(&bot).await {
                Ok(devices) => devices,
                Err(err) => {
                    tracing::debug!(
                        why = %crate::logsafe::kind(&err),
                        "could not read bridge bot devices from crypto store"
                    );
                    continue;
                }
            };
            let mut keys = HashSet::new();
            for device in devices.devices() {
                if device.is_blacklisted() {
                    continue;
                }
                if let Some(key) = device.curve25519_key() {
                    keys.insert(key.to_base64());
                }
            }
            bot_keys.extend(keys.iter().cloned());
            bridges.store_bot_keys(bot, keys, epoch);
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
        if should_clear_sender_mismatch(message.shield, key, &bot_keys, false) {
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
        let fetcher =
            states.start_fetcher(client.clone(), left, tx, own_refresh.clone(), &mut tasks);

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
            let empty_raw: Raw<AnyStateEventContent> =
                Raw::from_json_string("{}".to_owned()).unwrap();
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
}
