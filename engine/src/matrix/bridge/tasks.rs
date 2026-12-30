//! The three tasks of a session that belong to the bridges: asking (`fetch.rs`), and following the
//! sync and the bots' devices (`follow.rs`). Each is started again if it fails.

use std::sync::Arc;

use matrix_sdk::Client;
use tokio::sync::{Notify, watch};

use super::cache::BridgeStates;
use super::fetch::{BridgeFetcher, run_fetch_loop};
use super::follow::{follow_bot_devices, follow_bridges};
use crate::matrix::left::LeftRooms;
use crate::rt;

#[cfg(not(target_family = "wasm"))]
type BridgeSpawnFn = Box<dyn FnMut(&mut rt::JoinSet<()>, bool) + Send>;

#[cfg(target_family = "wasm")]
type BridgeSpawnFn = Box<dyn FnMut(&mut rt::JoinSet<()>, bool)>;

/// Supervised long-lived bridge tasks for one session (`run_fetch_loop`,
/// `follow_bridges`, and `follow_bot_devices`), polled from `run_session`'s `select!`.
pub(in crate::matrix) struct BridgeTasks {
    fetch_loop: crate::reply_guard::SupervisedTask<BridgeSpawnFn>,
    follow_bridges: crate::reply_guard::SupervisedTask<BridgeSpawnFn>,
    follow_bot_devices: crate::reply_guard::SupervisedTask<BridgeSpawnFn>,
}

impl BridgeTasks {
    pub(in crate::matrix) async fn step(&mut self) -> crate::reply_guard::SupervisedOutcome {
        tokio::select! {
            out = self.fetch_loop.step() => out,
            out = self.follow_bridges.step() => out,
            out = self.follow_bot_devices.step() => out,
        }
    }

    pub(in crate::matrix) fn abort_all(&mut self) {
        self.fetch_loop.abort_all();
        self.follow_bridges.abort_all();
        self.follow_bot_devices.abort_all();
    }
}

impl BridgeStates {
    /// Starts the three supervised bridge tasks (`run_fetch_loop`, `follow_bridges`, and
    /// `follow_bot_devices`) and returns the [`BridgeFetcher`] handle plus supervisor.
    pub(in crate::matrix) fn start_supervised_tasks(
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
}
