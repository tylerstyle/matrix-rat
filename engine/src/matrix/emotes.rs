//! Image packs: custom emoji and stickers (MSC2545, `m.room.image_pack` and
//! `m.image_pack.rooms` in Matrix 1.19, and the older `im.ponies.*` events). Loaded on
//! first use and kept for the session.
//!
//! | File | Holds |
//! |---|---|
//! | `catalog.rs` | the packs as the interface has them |
//! | `events.rs` | what the events about packs say, checked and cleaned |
//! | `loading.rs` | which packs are asked for, and where |
//!
//! Here: [`EmoteManager`], which loads them again when they change and switches one on everywhere.

mod catalog;
mod events;
mod loading;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use loading::load_catalog;
use matrix_sdk::Client;
use matrix_sdk::ruma::RoomId;
use matrix_sdk_ui::spaces::SpaceService;
use tokio::sync::Notify;

use super::MatrixEvent;
use super::answer::answer_within;
use super::left::LeftRooms;
use super::manage::Refresh;
use crate::rt;

pub use catalog::{CustomEmoji, EmoteCatalog, EmotePack, StickerItem};
pub(crate) use events::clean_shortcode;
#[cfg(any(test, feature = "fuzzing"))]
pub(crate) use events::parse_raw_room_image_pack;
pub use events::{MAX_SHORTCODE_LEN, is_valid_mxc, reaction_shortcode};
#[cfg(any(test, feature = "fuzzing"))]
pub use events::{parse_emote_rooms_json, parse_pack_json};
pub(super) use loading::room_stable_packs;

/// Pack rooms named in the account data that are read; the rest are ignored.
const MAX_PACK_ROOMS: usize = 8;
/// Packs (state keys) read per room.
const MAX_PACKS_PER_ROOM: usize = 8;
/// Packs in the catalog in all.
const MAX_PACKS: usize = 24;
const GLOBAL_TOGGLE_TIMEOUT: Duration = Duration::from_secs(15);

/// Legacy room pack state event type (`im.ponies.room_emotes`); stable `m.room.image_pack`
/// packs are loaded through `matrix_sdk_ui::image_packs`.
const LEGACY_ROOM_PACK_TYPE: &str = "im.ponies.room_emotes";
const HANDLED_ROOM_PACK_TYPES: [&str; 2] = ["m.room.image_pack", "im.ponies.room_emotes"];

#[derive(Default)]
struct CacheState {
    /// Set once the UI has asked for packs; nothing is loaded before.
    requested: bool,
    active_room: Option<String>,
    /// `Some(None)`: looked, the account has no pack.
    user_pack: Option<Option<EmotePack>>,
    emote_rooms: Option<Vec<(String, Vec<String>)>>,
    /// By room id: the packs found there, with their state keys.
    room_packs: HashMap<String, Vec<(String, EmotePack)>>,
}

impl CacheState {
    /// The packs are wanted, with those of `room_id`: the open room, or none. The room
    /// is replaced even by none, or packs of a room left behind would still be loaded.
    fn want(&mut self, room_id: Option<String>) {
        self.requested = true;
        self.active_room = room_id;
    }
}

fn lock(state: &Mutex<CacheState>) -> MutexGuard<'_, CacheState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Loads the packs when asked to, and again when they change.
pub(super) struct EmoteManager {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    state: Arc<Mutex<CacheState>>,
    poke: Arc<Notify>,
    manage_refresh: Arc<Refresh>,
    task: Option<rt::JoinHandle<()>>,
    tasks: rt::JoinSet<()>,
}

impl EmoteManager {
    pub fn new(
        client: Client,
        events: crate::matrix::MatrixEventTx,
        left: LeftRooms,
        space_service: Arc<SpaceService>,
        manage_refresh: Arc<Refresh>,
    ) -> Self {
        let state = Arc::new(Mutex::new(CacheState::default()));
        let poke = Arc::new(Notify::new());
        let task_client = client.clone();
        let task_events = events.clone();
        let task_state = state.clone();
        let task_poke = poke.clone();
        let task = rt::spawn(async move {
            let mut panics = 0usize;
            loop {
                task_poke.notified().await;
                let step = async {
                    let (requested, active_room) = {
                        let guard = lock(&task_state);
                        (guard.requested, guard.active_room.clone())
                    };
                    if !requested {
                        return;
                    }
                    let catalog = load_catalog(
                        &task_client,
                        &left,
                        &space_service,
                        &task_state,
                        active_room.as_deref(),
                    )
                    .await;
                    // Tagged with the room: the UI drops it if another room was opened
                    // while it was being loaded.
                    let _ = task_events.send(MatrixEvent::EmotePacks {
                        room_id: active_room,
                        catalog,
                    });
                };
                if crate::reply_guard::run_guarded_step("emotes::catalog", &mut panics, step).await
                    == crate::reply_guard::StepOutcome::Exhausted
                {
                    break;
                }
            }
        });
        Self {
            client,
            events,
            state,
            poke,
            manage_refresh,
            task: Some(task),
            tasks: rt::JoinSet::new(),
        }
    }

    /// Loads (or sends again) the packs of the account and of `room_id`.
    pub fn ensure(&self, room_id: Option<String>) {
        lock(&self.state).want(room_id);
        self.poke.notify_one();
    }

    /// Wakes the loader when space membership/hierarchy changes, if packs are in use.
    pub fn space_changed(&self) {
        if lock(&self.state).requested {
            self.poke.notify_one();
        }
    }

    /// Toggles a stable `m.room.image_pack` pack globally in `m.image_pack.rooms`.
    pub fn set_enabled_globally(&mut self, room_id: String, state_key: String, enabled: bool) {
        while self.tasks.try_join_next().is_some() {}
        let client = self.client.clone();
        let state = self.state.clone();
        let poke = self.poke.clone();
        let manage_refresh = self.manage_refresh.clone();
        let (pack_room, pack_key) = (room_id.clone(), state_key.clone());
        let work = async move {
            let rid = RoomId::parse(&pack_room).map_err(|_| ())?;
            client
                .account()
                .set_image_pack_enabled_globally(&rid, &pack_key, enabled)
                .await
                .map_err(|err| {
                    tracing::warn!(
                        why = %crate::logsafe::kind(&err),
                        "could not update image pack setting"
                    );
                })?;
            if lock(&state).requested {
                poke.notify_one();
            }
            super::manage::bump_refresh(&manage_refresh, &pack_room);
            Ok(())
        };
        self.tasks.spawn(answer_within(
            "emotes::set_enabled_globally",
            GLOBAL_TOGGLE_TIMEOUT,
            self.events.clone(),
            move |done: Result<(), ()>| MatrixEvent::ImagePackGlobalResult {
                room_id,
                state_key,
                enabled,
                result: done.map_err(|()| "Could not update image pack setting".to_owned()),
            },
            |_| Err(()),
            work,
        ));
    }

    /// Drops what changed from the cache when pack events arrive, and loads again if the
    /// packs are in use. Also refreshes Room Info for `m.room.image_pack` and
    /// `m.image_pack.rooms`.
    pub fn register_handlers(
        &self,
        client: &Client,
    ) -> [matrix_sdk::event_handler::EventHandlerDropGuard; 2] {
        use matrix_sdk::ruma::events::{AnyGlobalAccountDataEvent, AnySyncStateEvent};
        use matrix_sdk::ruma::serde::Raw;

        let state = self.state.clone();
        let poke = self.poke.clone();
        let manage_refresh = self.manage_refresh.clone();
        let global_handle = client.add_event_handler(move |ev: Raw<AnyGlobalAccountDataEvent>| {
            let state = state.clone();
            let poke = poke.clone();
            let manage_refresh = manage_refresh.clone();
            async move {
                let Ok(Some(ev_type)) = ev.get_field::<String>("type") else {
                    return;
                };
                let is_user = ev_type == "im.ponies.user_emotes";
                let is_legacy_rooms = ev_type == "im.ponies.emote_rooms";
                let is_stable_rooms = ev_type == "m.image_pack.rooms";
                if !is_user && !is_legacy_rooms && !is_stable_rooms {
                    return;
                }
                if is_stable_rooms {
                    super::manage::bump_watched(&manage_refresh);
                }
                let requested = {
                    let mut guard = lock(&state);
                    if is_user {
                        guard.user_pack = None;
                    } else if is_legacy_rooms {
                        guard.emote_rooms = None;
                    }
                    guard.requested
                };
                if requested {
                    poke.notify_one();
                }
            }
        });

        let state = self.state.clone();
        let poke = self.poke.clone();
        let manage_refresh = self.manage_refresh.clone();
        let room_handle =
            client.add_event_handler(move |ev: Raw<AnySyncStateEvent>, room: matrix_sdk::Room| {
                let state = state.clone();
                let poke = poke.clone();
                let manage_refresh = manage_refresh.clone();
                async move {
                    let Ok(Some(ev_type)) = ev.get_field::<String>("type") else {
                        return;
                    };
                    if !HANDLED_ROOM_PACK_TYPES.contains(&ev_type.as_str()) {
                        return;
                    }
                    if ev_type == "m.room.image_pack" {
                        super::manage::bump_refresh(&manage_refresh, room.room_id().as_str());
                    }
                    let requested = {
                        let mut guard = lock(&state);
                        if ev_type == LEGACY_ROOM_PACK_TYPE {
                            guard.room_packs.remove(room.room_id().as_str());
                        }
                        guard.requested
                    };
                    if requested {
                        poke.notify_one();
                    }
                }
            });

        [
            client.event_handler_drop_guard(global_handle),
            client.event_handler_drop_guard(room_handle),
        ]
    }

    pub fn stop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.tasks.abort_all();
    }
}

impl Drop for EmoteManager {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests;
