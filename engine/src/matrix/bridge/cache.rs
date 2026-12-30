//! What is known of the bridges in this session: what each room's events said, which rooms are
//! still to be asked for, and the keys of the bots' devices. Everything in it has an upper limit,
//! and a change of a bot or of its devices makes the kept keys go. Asking the server is `fetch.rs`,
//! the news of the sync is `follow.rs`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use matrix_sdk::Room;
use matrix_sdk::ruma::{OwnedRoomId, OwnedUserId};
use tokio::sync::watch;

use super::RoomBridge;
use super::events::{
    BridgeEntry, EVENT_TYPES, EntryKey, EntryMap, MAX_EVENTS_PER_TYPE, aggregate_entries,
    load_from_store, parse_raw_state_event,
};

/// Maximum rooms kept in the per-session fetched snapshot cache (and pending queue).
const MAX_FETCHED_ROOMS: usize = 512;

/// Maximum rooms tracked in live overrides / store bot maps.
const MAX_LIVE_ROOMS: usize = 2048;

/// Maximum bridge bots kept in the in-memory Curve25519 key cache.
const MAX_CACHED_BOTS: usize = 512;

#[derive(Default)]
pub(super) struct Cache {
    /// Rooms already looked up via one-shot MSC4186 (or already populated in `state_store`).
    pub(super) fetched: HashMap<String, EntryMap>,
    fetched_order: VecDeque<String>,
    /// Rooms whose one-shot MSC4186 lookup is queued or currently on the wire.
    pub(super) pending: HashSet<String>,
    /// Serialized queue of rooms waiting for the single fetch worker (popped from back so
    /// the most recently opened room runs next).
    pub(super) queue: VecDeque<OwnedRoomId>,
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
    pub(super) lag_epoch: u64,
    /// Set `true` whenever the fetch loop is down (panic/exit/exhaustion) so `enqueue`
    /// fails closed instead of marking rooms `pending` forever and hiding `⚠` shields.
    pub(super) fetcher_dead: bool,
}

impl Cache {
    pub(super) fn record_fetched(&mut self, room_id: &str, entries: EntryMap) {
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

    pub(super) fn record_store_bots(&mut self, room_id: &str, bots: Vec<OwnedUserId>) {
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

    pub(super) fn invalidate_bots(&mut self, bots: &[OwnedUserId]) {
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

    pub(super) fn enqueue(&mut self, room_id: OwnedRoomId) -> (bool, bool) {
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

    pub(super) fn merged(&self, room_id: &str, store: &EntryMap) -> RoomBridge {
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
pub(in crate::matrix) struct BridgeStates(Arc<Mutex<Cache>>);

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

impl BridgeStates {
    pub(super) fn lock(&self) -> MutexGuard<'_, Cache> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Fails closed when the bridge fetch loop dies: clears every queued/pending room,
    /// refuses new `pending` marks while down, and bumps `own_refresh` so open timelines
    /// stop suppressing `Shield::SenderMismatch` warnings immediately.
    pub(in crate::matrix) fn fail_closed(&self, own_refresh: &watch::Sender<u64>) {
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
    pub(in crate::matrix) fn mark_fetcher_alive(&self, own_refresh: &watch::Sender<u64>) {
        let mut cache = self.lock();
        cache.fetcher_dead = false;
        cache.lag_epoch = cache.lag_epoch.wrapping_add(1);
        drop(cache);
        own_refresh.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Current lag epoch (incremented only when `follow_bridges` observes `RecvError::Lagged`).
    pub(in crate::matrix) fn lag_epoch(&self) -> u64 {
        self.lock().lag_epoch
    }

    /// Reads the room's current bridge state from the local store plus any fetched/live
    /// entries and pending flag. Never sends a network request.
    pub(in crate::matrix) async fn for_room(&self, room: &Room) -> RoomBridge {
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
    pub(super) fn cached_bot_keys(
        &self,
        bots: &[OwnedUserId],
    ) -> (HashSet<String>, Vec<OwnedUserId>, u64) {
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

    pub(super) fn store_bot_keys(&self, bot: OwnedUserId, keys: HashSet<String>, epoch: u64) {
        self.lock().store_bot_keys(bot, keys, epoch);
    }

    /// Records a live `m.bridge` / `uk.half-shot.bridge` event from sync; returns `true`
    /// when the stored override changed (and invalidates cached keys for changed bots).
    pub(super) fn apply_live_event(&self, room_id: &str, raw_json: &str) -> bool {
        let Some((key, entry)) = parse_raw_state_event(raw_json) else {
            return false;
        };
        self.lock().record_live(room_id, key, entry)
    }

    /// Drops cached and queued entries for a room (called when the room is left).
    pub(super) fn remove(&self, room_id: &str) -> bool {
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
    pub(super) fn clear_live(&self) {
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
    pub(in crate::matrix) fn on_devices_updated<'a>(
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

#[cfg(test)]
mod tests;
