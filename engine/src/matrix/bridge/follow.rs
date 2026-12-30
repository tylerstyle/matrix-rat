//! What changes while the session runs: the bridge events in every answer of the sync, and new or
//! changed devices of the bridges' bots.

use std::sync::Arc;

use futures::StreamExt;
use matrix_sdk::ruma::OwnedRoomId;
use matrix_sdk::sync::{RoomUpdates, State as SyncState};
use matrix_sdk::{Client, RoomState};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, watch};

use super::cache::BridgeStates;
use super::events::is_bridge_event;
use crate::matrix::MatrixEvent;
use crate::matrix::left::LeftRooms;

/// Follows bridge state events in every sync response in the response's own state order
/// (`Before`: state then timeline; `After`: timeline then state).
pub(in crate::matrix) async fn follow_bridges(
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
pub(in crate::matrix) async fn follow_bot_devices(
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
