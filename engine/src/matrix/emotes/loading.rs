//! Loading the packs: the account's own, those of the open room and its spaces, and those switched
//! on everywhere, from the SDK and, for what it does not read, from the events themselves.

use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;

use matrix_sdk::deserialized_responses::{
    RawAnySyncOrStrippedState, RawSyncOrStrippedState, SyncOrStrippedState,
};
use matrix_sdk::ruma::RoomId;
use matrix_sdk::ruma::events::image_pack::rooms::ImagePackRoomsEventContent;
use matrix_sdk::ruma::events::room::image_pack::RoomImagePackEventContent;
use matrix_sdk::ruma::events::{GlobalAccountDataEventType, StateEventType, SyncStateEvent};
use matrix_sdk::{Client, Room, RoomState};
use matrix_sdk_ui::image_packs::{ImagePack, available_image_packs};
use matrix_sdk_ui::spaces::SpaceService;
use serde_json::Value;

use super::catalog::{EmoteCatalog, EmotePack, merge_packs};
use super::events::{
    MAX_STATE_KEY_LEN, convert_sdk_pack, parse_emote_rooms_json, parse_pack_json,
    parse_raw_room_image_pack,
};
use super::{
    CacheState, LEGACY_ROOM_PACK_TYPE, MAX_PACK_ROOMS, MAX_PACKS, MAX_PACKS_PER_ROOM, lock,
};
use crate::matrix::left::LeftRooms;
use crate::matrix::manage::RoomImagePackInfo;
use crate::matrix::on_server;
use crate::rt;

const STATE_FETCH_TIMEOUT: Duration = Duration::from_secs(4);

const SDK_PACKS_TIMEOUT: Duration = Duration::from_secs(5);

/// The content of global account data of type `event_type`: from the store, or else
/// from the homeserver.
async fn fetch_global_json(client: &Client, event_type: &str) -> Option<Value> {
    let ty = GlobalAccountDataEventType::from(event_type);
    let raw = match client.account().account_data_raw(ty.clone()).await {
        Ok(Some(raw)) => raw,
        _ => client.account().fetch_account_data(ty).await.ok()??,
    };
    serde_json::from_str(raw.json().get()).ok()
}

/// The packs that `events` of `room` hold, sorted by state key. One bad entry, and the
/// SDK's type refuses the whole event: then our own parser takes what is good in it.
fn stable_packs(
    room: &Room,
    events: Vec<RawSyncOrStrippedState<RoomImagePackEventContent>>,
    is_enabled_globally: impl Fn(&str) -> bool,
) -> Vec<EmotePack> {
    let room_name = room.name().unwrap_or_default();
    let mut packs: Vec<EmotePack> = events
        .into_iter()
        .filter_map(|raw| match raw.deserialize() {
            Ok(SyncOrStrippedState::Sync(SyncStateEvent::Original(mut event))) => {
                let named = &mut event.content.pack.display_name;
                named.get_or_insert_with(|| room_name.clone());
                convert_sdk_pack(&ImagePack {
                    room_id: room.room_id().to_owned(),
                    is_enabled_globally: is_enabled_globally(&event.state_key),
                    state_key: event.state_key,
                    content: event.content,
                })
            }
            Ok(_) => None,
            Err(_) => {
                let raw_json = match &raw {
                    RawSyncOrStrippedState::Sync(r) => r.json().get(),
                    RawSyncOrStrippedState::Stripped(r) => r.json().get(),
                };
                let mut pack =
                    parse_raw_room_image_pack(raw_json, room.room_id(), &room_name, false)?;
                pack.is_enabled_globally =
                    pack.state_key.as_deref().is_some_and(&is_enabled_globally);
                Some(pack)
            }
        })
        .collect();
    packs.sort_by(|a, b| a.state_key.cmp(&b.state_key));
    packs
}

/// Reads the stable `m.room.image_pack` events directly in `room` from the local store,
/// for Room Info.
pub(in crate::matrix) async fn room_stable_packs(room: &Room) -> Vec<RoomImagePackInfo> {
    let Ok(events) = room
        .get_state_events_static::<RoomImagePackEventContent>()
        .await
    else {
        return Vec::new();
    };
    let enabled_rooms = match room
        .client()
        .account()
        .account_data::<ImagePackRoomsEventContent>()
        .await
    {
        Ok(Some(raw)) => raw.deserialize().map(|c| c.rooms).unwrap_or_default(),
        _ => Default::default(),
    };
    let enabled_keys = enabled_rooms.get(room.room_id());
    stable_packs(room, events, |key| {
        enabled_keys.is_some_and(|keys| keys.contains_key(key))
    })
    .into_iter()
    .take(MAX_PACKS_PER_ROOM)
    .map(|pack| RoomImagePackInfo {
        state_key: pack.state_key.unwrap_or_default(),
        name: pack.name,
        emojis: pack.emojis.len(),
        stickers: pack.stickers.len(),
        is_enabled_globally: pack.is_enabled_globally,
    })
    .collect()
}

/// Reads globally enabled stable packs from local `m.image_pack.rooms` account data when
/// there is no active joined room.
async fn load_global_stable_packs(client: &Client, left: &LeftRooms) -> Vec<EmotePack> {
    let Ok(Ok(Some(raw))) = rt::timeout(
        SDK_PACKS_TIMEOUT,
        client
            .account()
            .account_data::<ImagePackRoomsEventContent>(),
    )
    .await
    else {
        return Vec::new();
    };
    let Ok(content) = raw.deserialize() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (room_id, state_keys) in content.rooms.into_iter().take(MAX_PACK_ROOMS) {
        let Some(pack_room) = client
            .get_room(&room_id)
            .filter(|room| room.state() == RoomState::Joined && !left.gone(room))
        else {
            continue;
        };
        let keys: Vec<String> = state_keys
            .into_keys()
            .filter(|k| k.len() <= MAX_STATE_KEY_LEN)
            .take(MAX_PACKS_PER_ROOM)
            .collect();
        if keys.is_empty() {
            continue;
        }
        let Ok(events) = pack_room
            .get_state_events_for_keys_static::<RoomImagePackEventContent, _, _>(keys.iter())
            .await
        else {
            continue;
        };
        for pack in stable_packs(&pack_room, events, |_| true) {
            out.push(pack);
            if out.len() >= MAX_PACKS {
                return out;
            }
        }
    }
    out
}

async fn load_sdk_packs(
    client: &Client,
    left: &LeftRooms,
    space_service: &SpaceService,
    active_room: Option<&str>,
) -> Vec<EmotePack> {
    if let Some(rid) = active_room
        && let Ok(room_id) = RoomId::parse(rid)
        && let Some(room) = client.get_room(&room_id)
        && room.state() == RoomState::Joined
        && !left.gone(&room)
    {
        let mut out: Vec<EmotePack> = match rt::timeout(
            SDK_PACKS_TIMEOUT,
            available_image_packs(&room, space_service),
        )
        .await
        {
            Ok(Ok(packs)) => packs
                .into_iter()
                .filter(|pack| {
                    !client
                        .get_room(&pack.room_id)
                        .is_some_and(|r| left.gone(&r))
                })
                .filter_map(|pack| convert_sdk_pack(&pack))
                .take(MAX_PACKS)
                .collect(),
            Ok(Err(err)) => {
                tracing::warn!(why = %crate::logsafe::kind(&err), "could not load SDK image packs");
                Vec::new()
            }
            Err(_) => {
                tracing::warn!("timed out loading SDK image packs");
                Vec::new()
            }
        };
        if out.len() < MAX_PACKS
            && let Ok(events) = room.get_state_events(StateEventType::RoomImagePack).await
        {
            let enabled_rooms = match client
                .account()
                .account_data::<ImagePackRoomsEventContent>()
                .await
            {
                Ok(Some(raw)) => raw.deserialize().map(|c| c.rooms).unwrap_or_default(),
                _ => Default::default(),
            };
            let enabled_keys = enabled_rooms.get(room.room_id());
            let mut seen_keys: HashSet<String> = out
                .iter()
                .filter(|pack| pack.room_id.as_deref() == Some(room.room_id().as_str()))
                .filter_map(|pack| pack.state_key.clone())
                .collect();
            let fallback_name = room.name().unwrap_or_default();
            let mut rescued: Vec<EmotePack> = events
                .into_iter()
                .filter_map(|raw| {
                    let raw_json = match &raw {
                        RawAnySyncOrStrippedState::Sync(r) => r.json().get(),
                        RawAnySyncOrStrippedState::Stripped(r) => r.json().get(),
                    };
                    let mut pack =
                        parse_raw_room_image_pack(raw_json, room.room_id(), &fallback_name, false)?;
                    let key = pack.state_key.clone()?;
                    if !seen_keys.insert(key.clone()) {
                        return None;
                    }
                    pack.is_enabled_globally =
                        enabled_keys.is_some_and(|keys| keys.contains_key(&key));
                    Some(pack)
                })
                .collect();
            rescued.sort_by(|a, b| a.state_key.cmp(&b.state_key));
            place_rescued(&mut out, rescued, room.room_id().as_str());
        }
        if out.len() < MAX_PACKS {
            let mut seen_ids: HashSet<String> = out.iter().map(|pack| pack.id.clone()).collect();
            for pack in load_global_stable_packs(client, left).await {
                if seen_ids.insert(pack.id.clone()) {
                    out.push(pack);
                    if out.len() >= MAX_PACKS {
                        break;
                    }
                }
            }
        }
        return out;
    }
    load_global_stable_packs(client, left).await
}

/// Puts the open room's packs that only the fallback found (`rescued`, sorted) where
/// `available_image_packs` puts a room's own packs: after the globally enabled ones and the room's
/// others, before the packs of its spaces. A space's pack can reach the store before the
/// room's own, and the room's shortcodes must still win over its spaces'.
fn place_rescued(out: &mut Vec<EmotePack>, rescued: Vec<EmotePack>, room_id: &str) {
    let at = out
        .iter()
        .position(|pack| !pack.is_enabled_globally && pack.room_id.as_deref() != Some(room_id))
        .unwrap_or(out.len());
    let room_left = MAX_PACKS.saturating_sub(out.len());
    out.splice(at..at, rescued.into_iter().take(room_left));
}

/// The legacy `im.ponies.room_emotes` packs of one room, with their state keys. What the
/// store has is used first; the sliding sync does not bring these events along, so the
/// usual state keys (the empty one, and those the account data names) are then asked for
/// one by one: the whole state of a big room would be megabytes.
async fn load_room_packs(
    client: &Client,
    left: &LeftRooms,
    room_id: &str,
    listed: &[String],
) -> Vec<(String, EmotePack)> {
    let Ok(room_id) = RoomId::parse(room_id) else {
        return Vec::new();
    };
    let Some(room) = client.get_room(&room_id) else {
        return Vec::new();
    };
    // A room the account is not in (any more) is not asked about. One left in this
    // session can still look joined, until the server's word on it arrives.
    if room.state() != matrix_sdk::RoomState::Joined || left.gone(&room) {
        return Vec::new();
    }
    let room_name = room.name().unwrap_or_default();

    let mut found: Vec<(String, Value)> = Vec::new();
    let mut seen = HashSet::new();
    if let Ok(events) = room
        .get_state_events(StateEventType::from(LEGACY_ROOM_PACK_TYPE))
        .await
    {
        for raw in events {
            let json = match &raw {
                RawAnySyncOrStrippedState::Sync(raw) => raw.json(),
                RawAnySyncOrStrippedState::Stripped(raw) => raw.json(),
            };
            let Ok(val) = serde_json::from_str::<Value>(json.get()) else {
                continue;
            };
            let key = val.get("state_key").and_then(Value::as_str).unwrap_or("");
            if let Some(content) = val.get("content")
                && found.len() < MAX_PACKS_PER_ROOM
                && seen.insert(key.to_owned())
            {
                found.push((key.to_owned(), content.clone()));
            }
        }
    }

    let mut keys = vec![String::new()];
    for key in listed {
        if !keys.contains(key) {
            keys.push(key.clone());
        }
    }
    keys.truncate(MAX_PACKS_PER_ROOM);
    for key in keys {
        if seen.contains(&key) || found.len() >= MAX_PACKS_PER_ROOM {
            continue;
        }
        let kind = StateEventType::from(LEGACY_ROOM_PACK_TYPE);
        if let Ok(content) = on_server::state(&room, kind, &key, STATE_FETCH_TIMEOUT).await
            && let Ok(content) = content.deserialize_as_unchecked::<Value>()
        {
            seen.insert(key.clone());
            found.push((key.clone(), content));
        }
    }

    found
        .into_iter()
        .filter_map(|(key, content)| {
            let id = format!("{room_id}|{key}");
            parse_pack_json(&content, &room_name, &id).map(|pack| (key, pack))
        })
        .collect()
}

pub(super) async fn load_catalog(
    client: &Client,
    left: &LeftRooms,
    space_service: &SpaceService,
    state: &Mutex<CacheState>,
    active_room: Option<&str>,
) -> EmoteCatalog {
    if lock(state).user_pack.is_none() {
        let user_pack = fetch_global_json(client, "im.ponies.user_emotes")
            .await
            .and_then(|val| parse_pack_json(&val, "Personal", "user"));
        lock(state).user_pack = Some(user_pack);
    }

    if lock(state).emote_rooms.is_none() {
        let mut rooms = fetch_global_json(client, "im.ponies.emote_rooms")
            .await
            .map(|val| parse_emote_rooms_json(&val))
            .unwrap_or_default();
        rooms.truncate(MAX_PACK_ROOMS);
        lock(state).emote_rooms = Some(rooms);
    }

    let emote_rooms = lock(state).emote_rooms.clone().unwrap_or_default();
    let mut targets: Vec<(String, Vec<String>)> = Vec::new();
    if let Some(rid) = active_room {
        let listed = emote_rooms
            .iter()
            .find(|(r, _)| r == rid)
            .map(|(_, keys)| keys.clone())
            .unwrap_or_default();
        targets.push((rid.to_owned(), listed));
    }
    for (rid, keys) in &emote_rooms {
        if !targets.iter().any(|(r, _)| r == rid) {
            targets.push((rid.clone(), keys.clone()));
        }
    }
    for (rid, listed) in &targets {
        if !lock(state).room_packs.contains_key(rid) {
            let loaded = load_room_packs(client, left, rid, listed).await;
            lock(state).room_packs.insert(rid.clone(), loaded);
        }
    }

    let sdk_packs = load_sdk_packs(client, left, space_service, active_room).await;

    let (user_pack, legacy_room_packs) = {
        let guard = lock(state);
        let user_pack = guard.user_pack.as_ref().and_then(Clone::clone);
        let mut legacy = Vec::new();
        // The open room's legacy packs all count; elsewhere only those the user switched on.
        if let Some(rid) = active_room
            && let Some(room_packs) = guard.room_packs.get(rid)
        {
            for (_, pack) in room_packs {
                legacy.push(pack.clone());
            }
        }
        for (rid, keys) in &emote_rooms {
            let Some(room_packs) = guard.room_packs.get(rid) else {
                continue;
            };
            for (key, pack) in room_packs {
                if keys.is_empty() || keys.contains(key) {
                    legacy.push(pack.clone());
                }
            }
        }
        (user_pack, legacy)
    };
    merge_packs(user_pack, sdk_packs, legacy_room_packs)
}

#[cfg(test)]
mod tests;
