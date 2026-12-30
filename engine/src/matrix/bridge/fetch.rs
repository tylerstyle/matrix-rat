//! Asking the server for the bridge of a room that is opened: one room after the other, the one
//! opened last first, on a connection of its own. However a question ends, the room is no longer
//! marked as waiting then, so that a warning is never held back for good.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::config::RequestConfig;
use matrix_sdk::ruma::api::client::sync::sync_events::msc4186;
use matrix_sdk::ruma::events::StateEventType;
use matrix_sdk::ruma::{OwnedRoomId, OwnedUserId, UInt};
use matrix_sdk::{Client, RoomState};
use tokio::sync::{Notify, watch};

use super::cache::BridgeStates;
use super::events::{
    EVENT_TYPES, EntryMap, MAX_EVENTS_PER_TYPE, is_bridge_event, load_from_store,
    parse_raw_state_event,
};
use crate::matrix::MatrixEvent;
use crate::matrix::left::{LeftRooms, room_here};
use crate::rt;

/// Timeout for a one-shot MSC4186 bridge-state lookup.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// Dedicated sliding-sync connection ID (<= 16 bytes per MSC4186) serialized across all
/// bridge lookups so requests never collide with `SyncService` or each other.
const SLIDING_SYNC_CONN_ID: &str = "bridge-state";

/// Handle to the single serialized MSC4186 bridge-state worker for a live session.
///
/// Cloning is cheap. Not attached in `Timelines::new` so offline timeline unit tests
/// perform zero extra HTTP requests.
#[derive(Clone)]
pub(in crate::matrix) struct BridgeFetcher {
    pub(super) states: BridgeStates,
    pub(super) client: Client,
    pub(super) left: LeftRooms,
    pub(super) notify: Arc<Notify>,
    pub(super) own_refresh: Arc<watch::Sender<u64>>,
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
    pub(in crate::matrix) fn request(&self, room_id: &str) {
        let Ok(room) = room_here(&self.client, &self.left, room_id) else {
            return;
        };
        let (queued, evicted) = self.states.lock().enqueue(room.room_id().to_owned());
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

impl BridgeStates {
    /// Starts the single serialized MSC4186 lookup worker on `tasks` and returns a handle
    /// used to enqueue rooms synchronously before opening their timelines or room info.
    #[cfg(test)]
    pub(in crate::matrix) fn start_fetcher(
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
}

/// Runs queued one-shot MSC4186 lookups strictly one at a time on [`SLIDING_SYNC_CONN_ID`].
pub(super) async fn run_fetch_loop(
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

#[cfg(test)]
mod tests;
