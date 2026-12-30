//! Room bridge state (`m.bridge` and `uk.half-shot.bridge`, MSC2346) and UI-only
//! suppression of [`Shield::SenderMismatch`](crate::model::Shield::SenderMismatch) for the room's own bridge bot.
//!
//! `matrix-sdk-ui 0.21.0`'s `SyncService` hardcodes `DEFAULT_REQUIRED_STATE` without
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
//!    (`matrix-sdk-crypto 0.21.0`'s `DeviceUpdates` maps `new` and `changed` only and
//!    omits `DeviceChanges::deleted`; rotations/blacklisting still invalidate via
//!    `new`/`changed`, while pure deletion without replacement refreshes on bot-set
//!    change, `Lagged`, or restart.)
//!
//! Agent/MCP code (`matrix::agent`) does **not** call [`clear_known_bridge_shields`]; it
//! keeps strict sender-mismatch reporting and trust rules.
//!
//! | File | Holds |
//! |---|---|
//! | `events.rs` | what the state events about a bridge say, checked and cleaned |
//! | `cache.rs` | what is known of the bridges in this session ([`BridgeStates`]) |
//! | `fetch.rs` | asking the server for a room's bridge, one room after the other |
//! | `follow.rs` | what the sync tells later, and changed devices of the bots |
//! | `tasks.rs` | the tasks that do both, started and kept running |
//! | `shields.rs` | taking the warning off messages that the bridge has sent |
//!
//! Here: [`RoomBridge`], what the rest of the worker gets to know of one room.

mod cache;
mod events;
mod fetch;
mod follow;
mod shields;
mod tasks;

use std::fmt;

use matrix_sdk::ruma::OwnedUserId;

pub(super) use cache::BridgeStates;
pub(super) use fetch::BridgeFetcher;
pub(super) use shields::clear_known_bridge_shields;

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

#[cfg(test)]
mod tests;
