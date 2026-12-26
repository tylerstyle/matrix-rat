//! Image packs: custom emoji and stickers (MSC2545, `m.room.image_pack` and
//! `m.image_pack.rooms` in Matrix 1.19, and the older `im.ponies.*` events). Loaded on
//! first use and kept for the session.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use matrix_sdk::deserialized_responses::{
    RawAnySyncOrStrippedState, RawSyncOrStrippedState, SyncOrStrippedState,
};
use matrix_sdk::ruma::events::image_pack::rooms::ImagePackRoomsEventContent;
use matrix_sdk::ruma::events::room::image_pack::RoomImagePackEventContent;
use matrix_sdk::ruma::events::{GlobalAccountDataEventType, StateEventType, SyncStateEvent};
use matrix_sdk::ruma::{MxcUri, RoomId};
use matrix_sdk::{Client, Room, RoomState};
use matrix_sdk_ui::image_packs::{ImagePack, available_image_packs};
use matrix_sdk_ui::spaces::SpaceService;
use serde_json::Value;
use tokio::sync::Notify;

use super::MatrixEvent;
use super::left::LeftRooms;
use super::manage::{Refresh, RoomImagePackInfo};
use super::on_server;
use crate::rt;
use crate::text::{is_blank, sanitize_line, truncate};

/// Pack rooms named in the account data that are read; the rest are ignored.
const MAX_PACK_ROOMS: usize = 8;
/// Packs (state keys) read per room.
const MAX_PACKS_PER_ROOM: usize = 8;
/// Packs in the catalog in all.
const MAX_PACKS: usize = 24;
/// Images read per pack.
const MAX_IMAGES_PER_PACK: usize = 300;
/// Longest shortcode kept, in bytes.
pub const MAX_SHORTCODE_LEN: usize = 64;
/// Pack and sticker names are cut to this many columns.
const MAX_NAME_WIDTH: usize = 64;
const MAX_MXC_LEN: usize = 255;
const STATE_FETCH_TIMEOUT: Duration = Duration::from_secs(4);
const SDK_PACKS_TIMEOUT: Duration = Duration::from_secs(5);
const GLOBAL_TOGGLE_TIMEOUT: Duration = Duration::from_secs(15);

/// Legacy room pack state event type (`im.ponies.room_emotes`); stable `m.room.image_pack`
/// packs are loaded through `matrix_sdk_ui::image_packs`.
const LEGACY_ROOM_PACK_TYPE: &str = "im.ponies.room_emotes";
const HANDLED_ROOM_PACK_TYPES: [&str; 2] = ["m.room.image_pack", "im.ponies.room_emotes"];

/// A custom emoji from an image pack.
#[derive(Clone, PartialEq, Eq)]
pub struct CustomEmoji {
    /// Without the colons.
    pub shortcode: String,
    /// A validated `mxc://` address.
    pub url: String,
    pub body: Option<String>,
    pub pack_name: String,
}

/// Hand-written: shortcodes, names and addresses stay out of logs.
impl fmt::Debug for CustomEmoji {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomEmoji").finish_non_exhaustive()
    }
}

/// A sticker from an image pack.
#[derive(Clone, PartialEq, Eq)]
pub struct StickerItem {
    pub shortcode: String,
    /// What the sticker is called: its `body`, or else its shortcode.
    pub name: String,
    /// A validated `mxc://` address.
    pub url: String,
    pub pack_name: String,
    pub dimensions: Option<(u32, u32)>,
    pub size: Option<u64>,
    pub mime: Option<String>,
}

/// Hand-written: shortcodes, names and addresses stay out of logs.
impl fmt::Debug for StickerItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StickerItem")
            .field("dimensions", &self.dimensions)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// One image pack: custom emoji, stickers, or both.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct EmotePack {
    pub id: String,
    pub name: String,
    /// Stable `m.room.image_pack` source room id (`None` for legacy `im.ponies.*` or personal packs).
    pub room_id: Option<String>,
    /// Stable `m.room.image_pack` state key (`None` for legacy `im.ponies.*` or personal packs).
    pub state_key: Option<String>,
    /// Whether this stable pack is enabled globally via `m.image_pack.rooms`.
    pub is_enabled_globally: bool,
    pub emojis: Vec<CustomEmoji>,
    pub stickers: Vec<StickerItem>,
}

impl EmotePack {
    /// The `(room_id, state_key)` pair for a stable `m.room.image_pack` pack that can be
    /// toggled globally via `m.image_pack.rooms`; `None` for legacy `im.ponies.*` or personal
    /// packs.
    pub fn global_target(&self) -> Option<(&str, &str)> {
        Some((self.room_id.as_deref()?, self.state_key.as_deref()?))
    }
}

/// Hand-written: pack names, ids, room ids, and state keys stay out of logs.
impl fmt::Debug for EmotePack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmotePack")
            .field("stable", &self.global_target().is_some())
            .field("is_enabled_globally", &self.is_enabled_globally)
            .field("emojis", &self.emojis.len())
            .field("stickers", &self.stickers.len())
            .finish_non_exhaustive()
    }
}

/// `(room_id, state_key, is_enabled_globally)` for a stable `m.room.image_pack` pack.
pub type PackGlobalTarget = (String, String, bool);

/// The packs of the account and of the open room, most personal first.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct EmoteCatalog {
    pub packs: Vec<EmotePack>,
}

impl fmt::Debug for EmoteCatalog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmoteCatalog")
            .field("packs", &self.packs.len())
            .finish()
    }
}

impl EmoteCatalog {
    /// Every custom emoji, the first pack winning where shortcodes repeat.
    pub fn emojis(&self) -> impl Iterator<Item = &CustomEmoji> {
        let mut seen = HashSet::new();
        self.packs
            .iter()
            .flat_map(|pack| &pack.emojis)
            .filter(move |emoji| seen.insert(emoji.shortcode.as_str()))
    }

    /// Every custom emoji alongside its pack's global-toggle target `(room_id, state_key,
    /// is_enabled_globally)` (`None` for legacy or personal packs), in the same order as
    /// [`Self::emojis`].
    pub fn emojis_with_targets(&self) -> Vec<(&CustomEmoji, Option<PackGlobalTarget>)> {
        let mut seen = HashSet::new();
        self.packs
            .iter()
            .flat_map(|pack| {
                let target = pack
                    .global_target()
                    .map(|(rid, key)| (rid.to_owned(), key.to_owned(), pack.is_enabled_globally));
                pack.emojis.iter().map(move |emoji| (emoji, target.clone()))
            })
            .filter(|(emoji, _)| seen.insert(emoji.shortcode.as_str()))
            .collect()
    }

    /// Every sticker, the same picture only once.
    pub fn stickers(&self) -> Vec<&StickerItem> {
        let mut seen = HashSet::new();
        self.packs
            .iter()
            .flat_map(|pack| &pack.stickers)
            .filter(|sticker| seen.insert(sticker.url.as_str()))
            .collect()
    }

    /// Every sticker alongside its pack's global-toggle target `(room_id, state_key,
    /// is_enabled_globally)` (`None` for legacy or personal packs), in the same order as
    /// [`Self::stickers`].
    pub fn stickers_with_targets(&self) -> Vec<(&StickerItem, Option<PackGlobalTarget>)> {
        let mut seen = HashSet::new();
        self.packs
            .iter()
            .flat_map(|pack| {
                let target = pack
                    .global_target()
                    .map(|(rid, key)| (rid.to_owned(), key.to_owned(), pack.is_enabled_globally));
                pack.stickers
                    .iter()
                    .map(move |sticker| (sticker, target.clone()))
            })
            .filter(|(sticker, _)| seen.insert(sticker.url.as_str()))
            .collect()
    }

    /// The shortcode of the picture at `url` (from an emoji, or else a sticker), for
    /// showing a reaction made with it.
    pub fn shortcode_for_url(&self, url: &str) -> Option<&str> {
        let emoji = self
            .packs
            .iter()
            .flat_map(|pack| &pack.emojis)
            .find(|emoji| emoji.url == url)
            .map(|emoji| emoji.shortcode.as_str());
        emoji.or_else(|| {
            self.packs
                .iter()
                .flat_map(|pack| &pack.stickers)
                .find(|sticker| sticker.url == url)
                .map(|sticker| sticker.shortcode.as_str())
        })
    }
}

/// Whether `url` is an `mxc://` address that can go into a message and into HTML as it
/// is: a valid server name and a media id of letters, digits, `-` and `_` only.
pub fn is_valid_mxc(url: &str) -> bool {
    url.len() <= MAX_MXC_LEN
        && <&MxcUri>::from(url).validate().is_ok()
        && url.rsplit_once('/').is_some_and(|(_, id)| !id.is_empty())
}

/// What a reaction made with a custom emoji carries besides its `mxc://` key: the
/// emoji's shortcode, for clients that do not know the picture to show by name
/// (MSC4027). Ruma has no field for it yet; it goes under the name the proposal gives
/// it and under the unstable one clients read today. `None` for a shortcode that would
/// not be one in a pack.
pub fn reaction_shortcode(shortcode: &str) -> Option<serde_json::Map<String, Value>> {
    let named = Value::String(format!(":{}:", clean_shortcode(shortcode)?));
    Some(serde_json::Map::from_iter([
        ("shortcode".to_owned(), named.clone()),
        ("com.beeper.reaction.shortcode".to_owned(), named),
    ]))
}

pub(crate) fn clean_shortcode(raw: &str) -> Option<String> {
    let code = sanitize_line(raw.trim().trim_matches(':'));
    let ok = !code.is_empty()
        && code.len() <= MAX_SHORTCODE_LEN
        && !is_blank(&code)
        && !code.contains(|c: char| c.is_whitespace() || c == ':');
    ok.then_some(code)
}

/// A name from a pack, safe and short enough to show; `None` when nothing is left.
fn clean_name(raw: &str) -> Option<String> {
    let name = sanitize_line(raw.trim());
    (!is_blank(&name)).then(|| truncate(name.trim(), MAX_NAME_WIDTH))
}

/// A MIME type is only passed on when it looks like one.
fn clean_mime(raw: &str) -> Option<String> {
    let ok = raw.len() <= 64
        && raw
            .split_once('/')
            .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-/".contains(&b));
    ok.then(|| raw.to_owned())
}

fn parse_usage(arr: Option<&Vec<Value>>, default: (bool, bool)) -> (bool, bool) {
    let Some(items) = arr else {
        return default;
    };
    let emoticon = items.iter().any(|i| i.as_str() == Some("emoticon"));
    let sticker = items.iter().any(|i| i.as_str() == Some("sticker"));
    // No (known) usage means both.
    if emoticon || sticker {
        (emoticon, sticker)
    } else {
        default
    }
}

/// Reads one pack's content (`im.ponies.user_emotes`, `im.ponies.room_emotes` or
/// `m.room.image_pack`). `None` when it holds no usable image.
pub fn parse_pack_json(raw: &Value, default_name: &str, pack_id: &str) -> Option<EmotePack> {
    let pack_obj = raw.get("pack").and_then(Value::as_object);
    let pack_name = pack_obj
        .and_then(|p| {
            p.get("display_name")
                .or_else(|| p.get("name"))
                .and_then(Value::as_str)
        })
        .and_then(clean_name)
        .or_else(|| clean_name(default_name))
        .unwrap_or_else(|| "Pack".to_owned());
    let pack_usage = parse_usage(
        pack_obj
            .and_then(|p| p.get("usage"))
            .and_then(Value::as_array),
        (true, true),
    );

    let mut emojis = Vec::new();
    let mut stickers = Vec::new();
    let mut taken = 0;

    if let Some(images) = raw.get("images").and_then(Value::as_object) {
        for (raw_key, entry) in images {
            if taken >= MAX_IMAGES_PER_PACK {
                break;
            }
            let Some(shortcode) = clean_shortcode(raw_key) else {
                continue;
            };
            let Some(obj) = entry.as_object() else {
                continue;
            };
            let Some(url) = obj
                .get("url")
                .and_then(Value::as_str)
                .filter(|u| is_valid_mxc(u))
            else {
                continue;
            };
            taken += 1;
            let body = obj.get("body").and_then(Value::as_str).and_then(clean_name);
            let (is_emote, is_sticker) =
                parse_usage(obj.get("usage").and_then(Value::as_array), pack_usage);
            let info = obj.get("info").and_then(Value::as_object);
            let dimensions = info.and_then(|inf| {
                let w = u32::try_from(inf.get("w")?.as_u64()?).ok()?;
                let h = u32::try_from(inf.get("h")?.as_u64()?).ok()?;
                (w > 0 && h > 0).then_some((w, h))
            });
            let size = info.and_then(|inf| inf.get("size")?.as_u64());
            let mime = info
                .and_then(|inf| inf.get("mimetype")?.as_str())
                .and_then(clean_mime);

            if is_emote {
                emojis.push(CustomEmoji {
                    shortcode: shortcode.clone(),
                    url: url.to_owned(),
                    body: body.clone(),
                    pack_name: pack_name.clone(),
                });
            }
            if is_sticker {
                stickers.push(StickerItem {
                    name: body.unwrap_or_else(|| shortcode.clone()),
                    shortcode,
                    url: url.to_owned(),
                    pack_name: pack_name.clone(),
                    dimensions,
                    size,
                    mime,
                });
            }
        }
    }

    // The oldest `im.ponies.user_emotes` form: `shortcodes: { "name": "mxc://…" }`.
    if emojis.is_empty()
        && stickers.is_empty()
        && let Some(shortcodes) = raw.get("shortcodes").and_then(Value::as_object)
    {
        for (raw_key, val) in shortcodes {
            if emojis.len() >= MAX_IMAGES_PER_PACK {
                break;
            }
            let Some(shortcode) = clean_shortcode(raw_key) else {
                continue;
            };
            let url = val
                .as_str()
                .or_else(|| val.get("url").and_then(Value::as_str));
            let Some(url) = url.filter(|u| is_valid_mxc(u)) else {
                continue;
            };
            emojis.push(CustomEmoji {
                shortcode,
                url: url.to_owned(),
                body: None,
                pack_name: pack_name.clone(),
            });
        }
    }

    if emojis.is_empty() && stickers.is_empty() {
        return None;
    }
    Some(EmotePack {
        id: pack_id.to_owned(),
        name: pack_name,
        room_id: None,
        state_key: None,
        is_enabled_globally: false,
        emojis,
        stickers,
    })
}

/// Converts a stable `m.room.image_pack` returned by `matrix_sdk_ui::image_packs` into an
/// [`EmotePack`], enforcing all shortcode, `mxc://`, image count, and sanitization caps.
pub fn convert_sdk_pack(sdk: &ImagePack) -> Option<EmotePack> {
    if sdk.state_key.len() > 255 {
        return None;
    }
    let pack_name = sdk
        .content
        .pack
        .display_name
        .as_deref()
        .and_then(clean_name)
        .unwrap_or_else(|| "Pack".to_owned());
    let (is_emote, is_sticker) = match (sdk.is_emoticon_pack(), sdk.is_sticker_pack()) {
        (false, false) => (true, true),
        pair => pair,
    };

    let mut emojis = Vec::new();
    let mut stickers = Vec::new();
    let mut taken = 0;

    for (raw_key, img) in &sdk.content.images {
        if taken >= MAX_IMAGES_PER_PACK {
            break;
        }
        let Some(shortcode) = clean_shortcode(raw_key) else {
            continue;
        };
        let url = img.url.as_str();
        if !is_valid_mxc(url) {
            continue;
        }
        taken += 1;
        let body = img.body.as_deref().and_then(clean_name);
        let dimensions = img.info.as_ref().and_then(|inf| {
            let w = u32::try_from(u64::from(inf.width?)).ok()?;
            let h = u32::try_from(u64::from(inf.height?)).ok()?;
            (w > 0 && h > 0).then_some((w, h))
        });
        let size = img.info.as_ref().and_then(|inf| inf.size.map(u64::from));
        let mime = img
            .info
            .as_ref()
            .and_then(|inf| inf.mimetype.as_deref())
            .and_then(clean_mime);

        if is_emote {
            emojis.push(CustomEmoji {
                shortcode: shortcode.clone(),
                url: url.to_owned(),
                body: body.clone(),
                pack_name: pack_name.clone(),
            });
        }
        if is_sticker {
            stickers.push(StickerItem {
                name: body.unwrap_or_else(|| shortcode.clone()),
                shortcode,
                url: url.to_owned(),
                pack_name: pack_name.clone(),
                dimensions,
                size,
                mime,
            });
        }
    }

    if emojis.is_empty() && stickers.is_empty() {
        return None;
    }
    Some(EmotePack {
        id: format!("{}|{}", sdk.room_id, sdk.state_key),
        name: pack_name,
        room_id: Some(sdk.room_id.to_string()),
        state_key: Some(sdk.state_key.clone()),
        is_enabled_globally: sdk.is_enabled_globally,
        emojis,
        stickers,
    })
}

/// Fallback parser for a raw `m.room.image_pack` state event when strict Ruma
/// deserialization fails (for example, float image dimensions or one malformed entry).
pub(crate) fn parse_raw_room_image_pack(
    raw_json: &str,
    room_id: &RoomId,
    fallback_name: &str,
    is_enabled_globally: bool,
) -> Option<EmotePack> {
    let val: Value = serde_json::from_str(raw_json).ok()?;
    let state_key = val.get("state_key").and_then(Value::as_str)?;
    if state_key.len() > 255 {
        return None;
    }
    let content = val.get("content")?;
    let id = format!("{room_id}|{state_key}");
    let mut pack = parse_pack_json(content, fallback_name, &id)?;
    pack.room_id = Some(room_id.to_string());
    pack.state_key = Some(state_key.to_owned());
    pack.is_enabled_globally = is_enabled_globally;
    Some(pack)
}

/// Merges personal, SDK stable, and legacy `im.ponies.room_emotes` packs into one catalog.
///
/// Order: (1) personal `user_pack`, (2) `sdk_packs` in SDK's spec order (deduped by `id`),
/// (3) `legacy_room_packs` whose `id` (`"{room_id}|{state_key}"`) is not already present —
/// so stable SDK packs always win on a `(room_id, state_key)` clash. Capped at `MAX_PACKS`.
pub(crate) fn merge_packs(
    user_pack: Option<EmotePack>,
    sdk_packs: Vec<EmotePack>,
    legacy_room_packs: Vec<EmotePack>,
) -> EmoteCatalog {
    let mut packs = Vec::new();
    let mut seen = HashSet::new();
    if let Some(user_pack) = user_pack {
        seen.insert(user_pack.id.clone());
        packs.push(user_pack);
    }
    for pack in sdk_packs {
        if seen.insert(pack.id.clone()) {
            packs.push(pack);
        }
    }
    for pack in legacy_room_packs {
        if seen.insert(pack.id.clone()) {
            packs.push(pack);
        }
    }
    packs.truncate(MAX_PACKS);
    EmoteCatalog { packs }
}

/// Reads `im.ponies.emote_rooms` or `m.image_pack.rooms` account data: the rooms whose
/// packs the user has switched on everywhere, with their state keys.
pub fn parse_emote_rooms_json(raw: &Value) -> Vec<(String, Vec<String>)> {
    let Some(rooms) = raw.get("rooms").and_then(Value::as_object) else {
        return Vec::new();
    };
    rooms
        .iter()
        .filter(|(room_id, _)| RoomId::parse(room_id.as_str()).is_ok())
        .take(MAX_PACK_ROOMS)
        .map(|(room_id, keys)| {
            let keys = keys
                .as_object()
                .map(|obj| {
                    obj.keys()
                        .filter(|k| k.len() <= 255)
                        .take(MAX_PACKS_PER_ROOM)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            (room_id.clone(), keys)
        })
        .collect()
}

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
        let events = self.events.clone();
        let state = self.state.clone();
        let poke = self.poke.clone();
        let manage_refresh = self.manage_refresh.clone();
        self.tasks.spawn(run_guarded_image_pack_toggle(
            room_id,
            state_key,
            enabled,
            events,
            move |room_id, state_key| async move {
                let result = match RoomId::parse(&room_id) {
                    Ok(rid) => {
                        match rt::timeout(
                            GLOBAL_TOGGLE_TIMEOUT,
                            client
                                .account()
                                .set_image_pack_enabled_globally(&rid, &state_key, enabled),
                        )
                        .await
                        {
                            Ok(Ok(())) => Ok(()),
                            Ok(Err(err)) => {
                                tracing::warn!(
                                    why = %crate::logsafe::kind(&err),
                                    "could not update image pack setting"
                                );
                                Err("Could not update image pack setting".to_owned())
                            }
                            Err(_) => {
                                tracing::warn!("timed out updating image pack setting");
                                Err("Could not update image pack setting".to_owned())
                            }
                        }
                    }
                    Err(_) => Err("Could not update image pack setting".to_owned()),
                };
                if result.is_ok() {
                    if lock(&state).requested {
                        poke.notify_one();
                    }
                    super::manage::bump_refresh(&manage_refresh, &room_id);
                }
                result
            },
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

/// Panic-guarded wrapper for `EmoteManager::set_enabled_globally`.
async fn run_guarded_image_pack_toggle<F, Fut>(
    room_id: String,
    state_key: String,
    enabled: bool,
    events: crate::matrix::MatrixEventTx,
    work: F,
) where
    F: FnOnce(String, String) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    let events_fail = events.clone();
    let room_fail = room_id.clone();
    let key_fail = state_key.clone();
    crate::reply_guard::run_or_reply_on_panic(
        "emotes::set_enabled_globally",
        async move {
            let result = work(room_id.clone(), state_key.clone()).await;
            let _ = events.send(MatrixEvent::ImagePackGlobalResult {
                room_id,
                state_key,
                enabled,
                result,
            });
        },
        move || {
            let _ = events_fail.send(MatrixEvent::ImagePackGlobalResult {
                room_id: room_fail,
                state_key: key_fail,
                enabled,
                result: Err("Could not update image pack setting".to_owned()),
            });
        },
    )
    .await;
}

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

/// Reads the stable `m.room.image_pack` events directly in `room` from the local store,
/// for Room Info.
pub(super) async fn room_stable_packs(room: &Room) -> Vec<RoomImagePackInfo> {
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
    let fallback_name = room.name().unwrap_or_default();
    let mut packs: Vec<EmotePack> = events
        .into_iter()
        .filter_map(|raw| match raw.deserialize() {
            Ok(SyncOrStrippedState::Sync(SyncStateEvent::Original(mut event)))
                if !event.content.images.is_empty() =>
            {
                let is_enabled_globally =
                    enabled_keys.is_some_and(|keys| keys.contains_key(&event.state_key));
                let meta = &mut event.content.pack;
                meta.display_name = meta.display_name.take().or_else(|| room.name());
                meta.avatar_url = meta.avatar_url.take().or_else(|| room.avatar_url());
                let sdk = ImagePack {
                    room_id: room.room_id().to_owned(),
                    state_key: event.state_key,
                    content: event.content,
                    is_enabled_globally,
                };
                convert_sdk_pack(&sdk)
            }
            Ok(_) => None,
            Err(_) => {
                let raw_json = match &raw {
                    RawSyncOrStrippedState::Sync(r) => r.json().get(),
                    RawSyncOrStrippedState::Stripped(r) => r.json().get(),
                };
                let mut pack =
                    parse_raw_room_image_pack(raw_json, room.room_id(), &fallback_name, false)?;
                pack.is_enabled_globally = pack
                    .state_key
                    .as_deref()
                    .is_some_and(|key| enabled_keys.is_some_and(|keys| keys.contains_key(key)));
                Some(pack)
            }
        })
        .collect();
    packs.sort_by(|a, b| a.state_key.cmp(&b.state_key));
    packs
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
            .filter(|k| k.len() <= 255)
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
        let fallback_name = pack_room.name().unwrap_or_default();
        let mut room_packs: Vec<EmotePack> = events
            .into_iter()
            .filter_map(|raw| match raw.deserialize() {
                Ok(SyncOrStrippedState::Sync(SyncStateEvent::Original(mut event)))
                    if !event.content.images.is_empty() =>
                {
                    let meta = &mut event.content.pack;
                    meta.display_name = meta.display_name.take().or_else(|| pack_room.name());
                    meta.avatar_url = meta.avatar_url.take().or_else(|| pack_room.avatar_url());
                    let sdk = ImagePack {
                        room_id: pack_room.room_id().to_owned(),
                        state_key: event.state_key,
                        content: event.content,
                        is_enabled_globally: true,
                    };
                    convert_sdk_pack(&sdk)
                }
                Ok(_) => None,
                Err(_) => {
                    let raw_json = match &raw {
                        RawSyncOrStrippedState::Sync(r) => r.json().get(),
                        RawSyncOrStrippedState::Stripped(r) => r.json().get(),
                    };
                    parse_raw_room_image_pack(raw_json, pack_room.room_id(), &fallback_name, true)
                }
            })
            .collect();
        room_packs.sort_by(|a, b| a.state_key.cmp(&b.state_key));
        for pack in room_packs {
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

async fn load_catalog(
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
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn packs_are_read_with_their_usage_and_debug_shows_nothing_private() {
        let raw = json!({
            "pack": {
                "display_name": "Ferris & Friends",
                "usage": ["emoticon", "sticker"]
            },
            "images": {
                "crab_happy": {
                    "url": "mxc://example.org/crab1",
                    "body": "Happy Ferris",
                    "usage": ["emoticon"],
                    "info": { "w": 64, "h": 64, "size": 2048, "mimetype": "image/png" }
                },
                "crab_wave": {
                    "url": "mxc://example.org/crab2",
                    "body": "Waving Ferris",
                    "usage": ["sticker"],
                    "info": { "w": 256, "h": 256, "size": 12345, "mimetype": "image/webp" }
                },
                "crab_both": {
                    "url": "mxc://example.org/crab3"
                },
                "bad url": {
                    "url": "https://evil.example/x.png"
                }
            }
        });

        let pack = parse_pack_json(&raw, "Fallback", "room1:main").expect("valid pack");
        assert_eq!(pack.name, "Ferris & Friends");
        assert_eq!(pack.emojis.len(), 2);
        assert_eq!(pack.stickers.len(), 2);
        assert_eq!(pack.emojis[0].shortcode, "crab_both");
        assert_eq!(pack.emojis[1].shortcode, "crab_happy");
        assert_eq!(pack.stickers[1].shortcode, "crab_wave");
        assert_eq!(pack.stickers[1].name, "Waving Ferris");
        assert_eq!(pack.stickers[1].dimensions, Some((256, 256)));
        assert_eq!(pack.stickers[1].size, Some(12345));
        assert_eq!(pack.stickers[1].mime.as_deref(), Some("image/webp"));

        let catalog = EmoteCatalog { packs: vec![pack] };
        assert_eq!(
            catalog.shortcode_for_url("mxc://example.org/crab1"),
            Some("crab_happy")
        );
        // A picture that is only a sticker still has a name for reactions.
        assert_eq!(
            catalog.shortcode_for_url("mxc://example.org/crab2"),
            Some("crab_wave")
        );
        assert_eq!(catalog.shortcode_for_url("mxc://example.org/nope"), None);

        let dbg = format!(
            "{catalog:?} {:?} {:?} {:?}",
            catalog.packs[0], catalog.packs[0].emojis[0], catalog.packs[0].stickers[0]
        );
        assert!(!dbg.contains("Ferris"), "debug leaked pack name: {dbg}");
        assert!(
            !dbg.contains("crab"),
            "debug leaked a shortcode or address: {dbg}"
        );
        assert!(!dbg.contains("room1"), "debug leaked the pack id: {dbg}");

        let stable = EmotePack {
            id: "!secretroom:example.org|secret_key".into(),
            name: "Secret Pack Name".into(),
            room_id: Some("!secretroom:example.org".into()),
            state_key: Some("secret_key".into()),
            is_enabled_globally: true,
            ..EmotePack::default()
        };
        let stable_dbg = format!("{stable:?}");
        assert!(stable_dbg.contains("stable: true"), "{stable_dbg}");
        assert!(
            stable_dbg.contains("is_enabled_globally: true"),
            "{stable_dbg}"
        );
        assert!(!stable_dbg.contains("secretroom"), "{stable_dbg}");
        assert!(!stable_dbg.contains("secret_key"), "{stable_dbg}");
        assert!(!stable_dbg.contains("Secret Pack Name"), "{stable_dbg}");
    }

    #[test]
    fn pack_rooms_and_the_oldest_shortcode_form_are_read() {
        let rooms_json = json!({
            "rooms": {
                "!pack1:example.org": { "ponies": {}, "": {} },
                "not a room": { "": {} }
            }
        });
        let rooms = parse_emote_rooms_json(&rooms_json);
        assert_eq!(rooms.len(), 1);
        assert_eq!(rooms[0].0, "!pack1:example.org");
        assert_eq!(rooms[0].1.len(), 2);

        let legacy = json!({
            "shortcodes": {
                "party_blob": "mxc://example.org/blob1"
            }
        });
        let pack = parse_pack_json(&legacy, "Personal", "user").expect("legacy pack");
        assert_eq!(pack.name, "Personal");
        assert_eq!(pack.emojis.len(), 1);
        assert_eq!(pack.emojis[0].shortcode, "party_blob");
        assert!(pack.stickers.is_empty());
    }

    #[test]
    fn hostile_packs_are_cut_down_and_cleaned() {
        let mut images = serde_json::Map::new();
        for n in 0..MAX_IMAGES_PER_PACK + 50 {
            images.insert(
                format!("e{n:04}"),
                json!({ "url": format!("mxc://example.org/m{n}") }),
            );
        }
        let long = "x".repeat(MAX_SHORTCODE_LEN + 1);
        for (code, url) in [
            (long.as_str(), "mxc://example.org/long"),
            ("two words", "mxc://example.org/space"),
            (":colon:in:", "mxc://example.org/colon"),
            ("\u{200b}", "mxc://example.org/blank"),
            ("aaa_quote", "mxc://example.org/a\"b"),
            ("aaa_tag", "mxc://example.org/<b>"),
            ("aaa_noid", "mxc://example.org/"),
            ("aaa_noserver", "mxc:///media"),
        ] {
            images.insert(code.to_owned(), json!({ "url": url }));
        }
        images.insert(
            "aaa_ok".to_owned(),
            json!({
                "url": "mxc://example.org/ok",
                "body": "Line\none\u{1b}[31m",
                "info": { "mimetype": "image/png\"><script>" }
            }),
        );
        let raw = json!({
            "pack": { "display_name": format!("Evil\u{7}{}", "n".repeat(200)) },
            "images": images
        });
        let pack = parse_pack_json(&raw, "Fallback", "p").expect("pack");
        assert_eq!(pack.emojis.len(), MAX_IMAGES_PER_PACK);
        assert!(pack.name.starts_with("Eviln"), "{}", pack.name);
        assert!(crate::text::width(&pack.name) <= MAX_NAME_WIDTH);
        let ok = pack
            .stickers
            .iter()
            .find(|s| s.shortcode == "aaa_ok")
            .expect("the good one is kept");
        assert_eq!(ok.name, "Line one[31m");
        assert_eq!(ok.mime, None);
        for emoji in &pack.emojis {
            assert!(is_valid_mxc(&emoji.url), "{}", emoji.url);
            assert!(emoji.shortcode.len() <= MAX_SHORTCODE_LEN);
            assert!(!emoji.shortcode.contains([' ', ':']));
        }
    }

    /// The older packs of a room are asked for one by one; one that does not come leaves
    /// the others alone.
    #[tokio::test]
    async fn an_older_pack_that_the_server_does_not_give_is_left_out() {
        use crate::matrix::spaces::fake::{self, Reply};

        const ROOM: &str = "!packs:localhost";
        const ASKS: &str = "/rooms/!packs:localhost/state/im.ponies.room_emotes/";
        let room = json!({ "join": { ROOM: fake::joined(false, Vec::new()) } });
        let asked = |server: &fake::Server| -> Vec<String> {
            let requests = server.requests().into_iter();
            requests
                .filter_map(|r| Some(r.path.split_once(ASKS)?.1.to_owned()))
                .collect()
        };
        let error = |status: u16, code: &str| {
            Reply::Status(status, json!({ "errcode": code, "error": "" }).to_string())
        };
        let answers = [
            ("", error(404, "M_NOT_FOUND")),
            ("forbidden", error(403, "M_FORBIDDEN")),
            ("odd", Reply::Json("[7]".to_owned())),
            (
                "there",
                Reply::Json(json!({ "images": { "a": { "url": "mxc://x/a" } } }).to_string()),
            ),
        ];
        let listed: Vec<String> = answers[1..].iter().map(|(k, _)| (*k).to_owned()).collect();
        let keys: Vec<String> = answers.iter().map(|(k, _)| (*k).to_owned()).collect();
        let server = fake::Server::answering(
            room.clone(),
            Box::new(move |request| {
                let (_, key) = request.path.split_once(ASKS)?;
                let (_, answer) = answers.iter().find(|(known, _)| *known == key)?;
                Some(answer.clone())
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let left = LeftRooms::default();
        let packs = load_room_packs(&client, &left, ROOM, &listed).await;
        let found: Vec<_> = packs.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(found, ["there"]);
        assert_eq!(asked(&server), keys, "each once, in this order");

        // A server that says nothing costs each pack its own time, no more.
        let server = fake::Server::answering(
            room,
            Box::new(|request| request.path.contains(ASKS).then_some(Reply::Never)),
        )
        .await;
        let client = fake::waiting_client(&server).await;
        // Nothing answers from here on: the clock goes straight to the next limit.
        tokio::time::pause();
        let began = tokio::time::Instant::now();
        assert!(
            load_room_packs(&client, &left, ROOM, &listed)
                .await
                .is_empty()
        );
        let limits = STATE_FETCH_TIMEOUT * u32::try_from(keys.len()).unwrap();
        assert!(began.elapsed() >= limits);
        assert!(began.elapsed() < limits + Duration::from_secs(1));
    }

    #[test]
    fn a_reaction_with_a_custom_emoji_names_it_both_ways() {
        let extra = reaction_shortcode("blobcat").unwrap();
        assert_eq!(
            Value::Object(extra),
            json!({
                "shortcode": ":blobcat:",
                "com.beeper.reaction.shortcode": ":blobcat:"
            })
        );
        assert_eq!(
            reaction_shortcode(":blobcat:").unwrap()["shortcode"],
            ":blobcat:"
        );
        assert!(reaction_shortcode("two words").is_none());
        assert!(reaction_shortcode("").is_none());
    }

    #[test]
    fn only_plain_mxc_addresses_are_valid() {
        assert!(is_valid_mxc("mxc://example.org/abc-DEF_123"));
        assert!(is_valid_mxc("mxc://[::1]:8448/abc"));
        for bad in [
            "https://example.org/abc",
            "mxc://example.org/",
            "mxc://example.org/a/b",
            "mxc://exa mple.org/abc",
            "mxc://example.org/a\"onerror=\"x",
            "mxc://example.org/abc?x=1",
            "mxc://",
        ] {
            assert!(!is_valid_mxc(bad), "{bad}");
        }
        assert!(!is_valid_mxc(&format!(
            "mxc://example.org/{}",
            "a".repeat(MAX_MXC_LEN)
        )));
    }

    #[test]
    fn packs_wanted_without_a_room_leave_the_last_room_out() {
        let mut state = CacheState::default();
        state.want(Some("!a:example.org".into()));
        assert!(state.requested);
        assert_eq!(state.active_room.as_deref(), Some("!a:example.org"));
        state.want(None);
        assert!(state.requested);
        assert_eq!(state.active_room, None);
    }

    #[test]
    fn the_catalog_lists_each_shortcode_and_each_sticker_once() {
        let pack = |id: &str, url: &str| EmotePack {
            id: id.into(),
            name: id.into(),
            emojis: vec![CustomEmoji {
                shortcode: "blob".into(),
                url: url.into(),
                body: None,
                pack_name: id.into(),
            }],
            stickers: vec![StickerItem {
                shortcode: "blob".into(),
                name: "Blob".into(),
                url: url.into(),
                pack_name: id.into(),
                dimensions: None,
                size: None,
                mime: None,
            }],
            ..EmotePack::default()
        };
        let catalog = EmoteCatalog {
            packs: vec![
                pack("mine", "mxc://example.org/a"),
                pack("room", "mxc://example.org/b"),
                pack("again", "mxc://example.org/a"),
            ],
        };
        let emojis: Vec<_> = catalog.emojis().map(|e| e.url.as_str()).collect();
        assert_eq!(emojis, ["mxc://example.org/a"]);
        let stickers: Vec<_> = catalog
            .stickers()
            .iter()
            .map(|s| s.pack_name.as_str())
            .collect();
        assert_eq!(stickers, ["mine", "room"]);
    }

    /// A room left in this session can look joined again (a sync answer that was on its
    /// way brings it back so; see `super::left`): its packs are not asked for.
    #[tokio::test]
    async fn the_packs_of_a_room_left_here_are_not_asked_for() {
        use crate::matrix::left::testing::Server;
        use matrix_sdk::ruma::room_id;

        let room = room_id!("!packs:localhost");
        let server = Server {
            joined: vec![room.as_str()],
            ..Server::default()
        };
        let seen = server.seen.clone();
        let client = server.client().await;
        let asked = || {
            seen.lock()
                .unwrap()
                .iter()
                .any(|path| path.contains("/state/"))
        };
        let left = LeftRooms::default();
        left.mark(room);
        seen.lock().unwrap().clear();
        let packs = load_room_packs(&client, &left, room.as_str(), &[]).await;
        assert!(packs.is_empty());
        assert!(!asked(), "nothing is asked about a room left here");
        // Not left: the usual legacy pack is asked for (never m.room.image_pack).
        load_room_packs(&client, &LeftRooms::default(), room.as_str(), &[]).await;
        assert!(asked());
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .all(|path| !path.contains("m.room.image_pack")),
            "legacy loader must not fetch m.room.image_pack: {:?}",
            seen.lock().unwrap()
        );
    }

    #[test]
    fn convert_sdk_pack_enforces_limits_usage_and_sanitization() {
        use std::collections::{BTreeMap, BTreeSet};

        use matrix_sdk::ruma::events::room::ImageInfo;
        use matrix_sdk::ruma::events::room::image_pack::{
            ImagePackImage, PackUsage, RoomImagePackEventContent,
        };
        use matrix_sdk::ruma::{OwnedMxcUri, UInt, owned_room_id};

        let make_img = |url: &str| ImagePackImage::new(OwnedMxcUri::from(url));

        // 1. State key > 255 is rejected.
        let mut too_long_key = ImagePack {
            room_id: owned_room_id!("!pack:example.org"),
            state_key: "k".repeat(256),
            content: RoomImagePackEventContent::new(BTreeMap::from([(
                "blob".into(),
                make_img("mxc://example.org/blob"),
            )])),
            is_enabled_globally: false,
        };
        assert!(convert_sdk_pack(&too_long_key).is_none());

        // 2. Unknown-only usage loads as both emoji and sticker; empty images returns None.
        too_long_key.state_key = "valid".into();
        too_long_key.content.pack.usage = BTreeSet::from([PackUsage::from("other_usage")]);
        let unknown_usage = convert_sdk_pack(&too_long_key).expect("unknown usage loads as both");
        assert_eq!(unknown_usage.emojis.len(), 1);
        assert_eq!(unknown_usage.stickers.len(), 1);
        too_long_key.content.pack.usage.clear();
        too_long_key.content.images.clear();
        assert!(convert_sdk_pack(&too_long_key).is_none());

        // 3. Emoticon-only vs Sticker-only vs empty-usage (both), plus display_name fallback.
        let mut emote_only = ImagePack {
            room_id: owned_room_id!("!pack:example.org"),
            state_key: "emotes".into(),
            content: RoomImagePackEventContent::new(BTreeMap::from([(
                "wave".into(),
                make_img("mxc://example.org/wave"),
            )])),
            is_enabled_globally: true,
        };
        emote_only.content.pack.usage = BTreeSet::from([PackUsage::Emoticon]);
        let converted = convert_sdk_pack(&emote_only).expect("emoticon pack");
        assert_eq!(converted.name, "Pack");
        assert_eq!(converted.id, "!pack:example.org|emotes");
        assert_eq!(
            converted.global_target(),
            Some(("!pack:example.org", "emotes"))
        );
        assert!(converted.is_enabled_globally);
        assert_eq!(converted.emojis.len(), 1);
        assert!(converted.stickers.is_empty());

        let mut sticker_only = emote_only.clone();
        sticker_only.content.pack.usage = BTreeSet::from([PackUsage::Sticker]);
        sticker_only.content.pack.display_name = Some("  \u{200b}  ".into());
        let converted = convert_sdk_pack(&sticker_only).expect("sticker pack");
        assert_eq!(converted.name, "Pack");
        assert!(converted.emojis.is_empty());
        assert_eq!(converted.stickers.len(), 1);

        // 4. Cap at MAX_IMAGES_PER_PACK (300) and sanitize/validate hostile entries.
        let mut images = BTreeMap::new();
        for n in 0..(MAX_IMAGES_PER_PACK + 40) {
            images.insert(
                format!("e{n:04}"),
                make_img(&format!("mxc://example.org/m{n}")),
            );
        }
        let long_code = "x".repeat(MAX_SHORTCODE_LEN + 1);
        let long_mxc = format!("mxc://example.org/{}", "a".repeat(MAX_MXC_LEN));
        images.insert(long_code, make_img("mxc://example.org/longcode"));
        images.insert("two words".into(), make_img("mxc://example.org/spaces"));
        images.insert(":col:ons:".into(), make_img("mxc://example.org/colons"));
        images.insert("\u{200b}".into(), make_img("mxc://example.org/blank"));
        images.insert("aaa_badurl".into(), make_img("https://example.org/x.png"));
        images.insert("aaa_longurl".into(), make_img(&long_mxc));

        let mut good_img = make_img("mxc://example.org/ok");
        good_img.body = Some("Line\none\u{1b}[31m".into());
        let mut info = ImageInfo::new();
        info.width = Some(UInt::new(128).unwrap());
        info.height = Some(UInt::new(64).unwrap());
        info.size = Some(UInt::new(4096).unwrap());
        info.mimetype = Some("image/png\"><bad>".into());
        good_img.info = Some(info);
        images.insert("aaa_ok".into(), good_img);

        let mut valid_mime_img = make_img("mxc://example.org/ok2");
        let mut info2 = ImageInfo::new();
        info2.mimetype = Some("image/webp".into());
        valid_mime_img.info = Some(info2);
        images.insert("aaa_ok2".into(), valid_mime_img);

        let mut content = RoomImagePackEventContent::new(images);
        content.pack.display_name = Some(format!("Evil\u{7}{}", "n".repeat(200)));
        let hostile = ImagePack {
            room_id: owned_room_id!("!hostile:example.org"),
            state_key: String::new(),
            content,
            is_enabled_globally: false,
        };
        let pack = convert_sdk_pack(&hostile).expect("converted");
        assert_eq!(pack.emojis.len(), MAX_IMAGES_PER_PACK);
        assert_eq!(pack.stickers.len(), MAX_IMAGES_PER_PACK);
        assert!(pack.name.starts_with("Eviln"), "{}", pack.name);
        assert!(crate::text::width(&pack.name) <= MAX_NAME_WIDTH);
        let ok = pack
            .stickers
            .iter()
            .find(|s| s.shortcode == "aaa_ok")
            .expect("ok sticker kept");
        assert_eq!(ok.name, "Line one[31m");
        assert_eq!(ok.dimensions, Some((128, 64)));
        assert_eq!(ok.size, Some(4096));
        assert_eq!(ok.mime, None);
        let ok2 = pack
            .stickers
            .iter()
            .find(|s| s.shortcode == "aaa_ok2")
            .expect("ok2 sticker kept");
        assert_eq!(ok2.mime.as_deref(), Some("image/webp"));
    }

    #[test]
    fn parse_raw_room_image_pack_rescues_valid_images_when_ruma_fails() {
        use matrix_sdk::ruma::room_id;

        let rid = room_id!("!pack:example.org");
        let raw_event = json!({
            "type": "m.room.image_pack",
            "state_key": "ponies",
            "sender": "@alice:example.org",
            "origin_server_ts": 1_700_000_000_000u64,
            "event_id": "$ev1:example.org",
            "content": {
                "pack": {
                    "display_name": "Rescued Pack",
                    "usage": ["custom_only"]
                },
                "images": {
                    "float_dims": {
                        "url": "mxc://example.org/float",
                        "info": { "w": 128.5, "h": 128 }
                    },
                    "missing_url": {
                        "body": "broken"
                    },
                    "good_cat": {
                        "url": "mxc://example.org/good",
                        "body": "Good Cat",
                        "info": { "w": 64, "h": 64, "mimetype": "image/png" }
                    }
                }
            }
        });
        let raw_str = raw_event.to_string();

        // Confirm strict Ruma deserialization rejects this event (float w + missing url).
        let raw_ruma: matrix_sdk::ruma::serde::Raw<SyncStateEvent<RoomImagePackEventContent>> =
            matrix_sdk::ruma::serde::Raw::from_json_string(raw_str.clone()).unwrap();
        assert!(raw_ruma.deserialize().is_err());

        // Raw fallback rescues the valid entries and keeps room_id / state_key / global flag.
        let pack = parse_raw_room_image_pack(&raw_str, rid, "Fallback Room", true)
            .expect("raw fallback rescues valid images");
        assert_eq!(pack.name, "Rescued Pack");
        assert_eq!(pack.id, "!pack:example.org|ponies");
        assert_eq!(pack.global_target(), Some(("!pack:example.org", "ponies")));
        assert!(pack.is_enabled_globally);
        assert_eq!(pack.emojis.len(), 2);
        assert_eq!(pack.stickers.len(), 2);
        let good = pack
            .stickers
            .iter()
            .find(|s| s.shortcode == "good_cat")
            .expect("good_cat sticker rescued");
        assert_eq!(good.name, "Good Cat");
        assert_eq!(good.dimensions, Some((64, 64)));
        let float_img = pack
            .stickers
            .iter()
            .find(|s| s.shortcode == "float_dims")
            .expect("float_dims image rescued without dimensions");
        assert_eq!(float_img.dimensions, None);

        // State key > 255 is rejected even by raw fallback.
        let mut bad_key = raw_event;
        bad_key["state_key"] = Value::String("k".repeat(256));
        assert!(parse_raw_room_image_pack(&bad_key.to_string(), rid, "Fallback", false).is_none());
    }

    #[test]
    fn a_rooms_late_pack_goes_before_its_spaces_packs() {
        let pack = |room: &str, key: &str, enabled: bool| EmotePack {
            id: format!("{room}|{key}"),
            room_id: Some(room.to_owned()),
            state_key: Some(key.to_owned()),
            is_enabled_globally: enabled,
            ..EmotePack::default()
        };
        let ids = |packs: &[EmotePack]| packs.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
        let room = "!room:example.org";

        // The race: the space's pack was in the store, the room's own came a moment later.
        let mut out = vec![pack("!space:example.org", "", false)];
        place_rescued(&mut out, vec![pack(room, "late", false)], room);
        assert_eq!(ids(&out), ["!room:example.org|late", "!space:example.org|"]);

        // Globally enabled packs stay first, the room's others before its late ones.
        let mut out = vec![
            pack("!other:example.org", "fav", true),
            pack(room, "a", false),
            pack("!space:example.org", "", false),
        ];
        place_rescued(&mut out, vec![pack(room, "b", false)], room);
        assert_eq!(
            ids(&out),
            [
                "!other:example.org|fav",
                "!room:example.org|a",
                "!room:example.org|b",
                "!space:example.org|"
            ]
        );

        // Nothing else listed: they simply follow.
        let mut out = vec![pack(room, "a", false)];
        place_rescued(&mut out, vec![pack(room, "b", false)], room);
        assert_eq!(ids(&out), ["!room:example.org|a", "!room:example.org|b"]);

        // The cap holds.
        let mut out: Vec<EmotePack> = (0..MAX_PACKS - 1)
            .map(|i| pack("!space:example.org", &i.to_string(), false))
            .collect();
        place_rescued(
            &mut out,
            vec![pack(room, "a", false), pack(room, "b", false)],
            room,
        );
        assert_eq!(out.len(), MAX_PACKS);
        assert_eq!(out[0].id, "!room:example.org|a");
    }

    #[test]
    fn merge_packs_orders_prefers_sdk_on_clash_and_caps_at_max() {
        let mk = |id: &str, name: &str, stable: bool| EmotePack {
            id: id.into(),
            name: name.into(),
            room_id: stable.then(|| id.split('|').next().unwrap_or(id).to_owned()),
            state_key: stable.then(|| id.split('|').nth(1).unwrap_or("").to_owned()),
            is_enabled_globally: false,
            ..EmotePack::default()
        };

        let user = mk("user", "Personal", false);
        let sdk = vec![
            mk("!a:example.org|shared", "SDK Shared", true),
            mk("!b:example.org|space", "SDK Space", true),
        ];
        let legacy = vec![
            mk("!a:example.org|shared", "Legacy Shared", false),
            mk("!c:example.org|legacy", "Legacy Distinct", false),
        ];

        let catalog = merge_packs(Some(user), sdk, legacy);
        let names: Vec<&str> = catalog.packs.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            ["Personal", "SDK Shared", "SDK Space", "Legacy Distinct"]
        );
        assert!(catalog.packs[1].global_target().is_some());
        assert!(catalog.packs[3].global_target().is_none());

        // Capped at MAX_PACKS (24).
        let many_sdk: Vec<_> = (0..30)
            .map(|i| mk(&format!("!r{i}:example.org|k"), &format!("P{i}"), true))
            .collect();
        let capped = merge_packs(Some(mk("user", "Personal", false)), many_sdk, Vec::new());
        assert_eq!(capped.packs.len(), MAX_PACKS);
        assert_eq!(capped.packs[0].id, "user");
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn sdk_image_packs_space_inheritance_and_global_toggle_round_trip() {
        use std::collections::BTreeMap;
        use std::panic::AssertUnwindSafe;

        use futures::FutureExt;
        use matrix_sdk::ruma::events::room::image_pack::{
            ImagePackImage, RoomImagePackEventContent,
        };
        use matrix_sdk::ruma::{OwnedMxcUri, RoomId};

        use super::super::manage::{ManageCmd, ManageEvent};
        use super::super::spaces::SpaceEdit;
        use super::super::{MatrixCmd, Paths, spawn};

        let hs = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let pass = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

        let root = std::env::temp_dir().join(format!("matrix-rat-packs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, mut events) = spawn(paths);
        handle.send(MatrixCmd::LoginPassword {
            homeserver: hs.clone(),
            username: user.clone(),
            password: pass.clone().into(),
        });
        loop {
            match tokio::time::timeout(Duration::from_secs(60), events.recv())
                .await
                .expect("timed out logging in")
                .expect("worker stopped")
            {
                MatrixEvent::LoggedIn { .. } => break,
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }

        // Separate lightweight client using the same account to send `m.room.image_pack`
        // state events directly to the homeserver while the worker syncs via RoomListService.
        let writer = Client::builder()
            .homeserver_url(&hs)
            .build()
            .await
            .expect("build writer client");
        writer
            .matrix_auth()
            .login_username(&user, &pass)
            .await
            .expect("writer login");

        let mut cleanup_rooms = Vec::new();
        let mut toggled_on: Option<(String, String)> = None;

        let outcome = AssertUnwindSafe(async {
            let tag = std::process::id();
            let space_name = format!("matrix-rat pack space {tag}");
            handle.send(MatrixCmd::Manage(ManageCmd::CreateSpace {
                request: 1,
                name: space_name.clone(),
                topic: None,
                alias: None,
            }));
            let space_id = tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Manage(ManageEvent::SpaceCreated {
                        request: 1,
                        result,
                    })) = events.recv().await
                    {
                        break result.expect("create space");
                    }
                }
            })
            .await
            .expect("space created timeout");
            cleanup_rooms.push(space_id.clone());

            // Wait for space to sync before adding a child.
            handle.send(MatrixCmd::Manage(ManageCmd::Info {
                room_id: space_id.clone(),
            }));
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Manage(ManageEvent::Info {
                        room_id,
                        result: Ok(d),
                    })) = events.recv().await
                        && room_id == space_id
                        && d.space.is_some()
                        && d.joined == 1
                    {
                        break;
                    }
                }
            })
            .await
            .expect("space info sync timeout");

            let create_room = |req: u64, name: String| {
                handle.send(MatrixCmd::Manage(ManageCmd::Create {
                    request: req,
                    name,
                    topic: None,
                    alias: None,
                    encrypted: false,
                }));
            };
            create_room(2, format!("matrix-rat pack room A {tag}"));
            let room_a = tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Manage(ManageEvent::Opened { request: 2, result })) =
                        events.recv().await
                    {
                        break result.expect("create room A");
                    }
                }
            })
            .await
            .expect("room A created timeout");
            cleanup_rooms.push(room_a.clone());

            create_room(3, format!("matrix-rat pack room B {tag}"));
            let room_b = tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Manage(ManageEvent::Opened { request: 3, result })) =
                        events.recv().await
                    {
                        break result.expect("create room B");
                    }
                }
            })
            .await
            .expect("room B created timeout");
            cleanup_rooms.push(room_b.clone());

            handle.send(MatrixCmd::Manage(ManageCmd::EditSpace {
                request: 4,
                space_id: space_id.clone(),
                child_id: room_a.clone(),
                edit: SpaceEdit::Add,
            }));
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Manage(ManageEvent::SpaceEdited {
                        request: 4,
                        result,
                        ..
                    })) = events.recv().await
                    {
                        result.expect("add room A to space");
                        break;
                    }
                }
            })
            .await
            .expect("space edited timeout");

            // Wait for SpaceService to see Room A as a child of Space S.
            handle.send(MatrixCmd::Manage(ManageCmd::Info {
                room_id: room_a.clone(),
            }));
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Manage(ManageEvent::Info {
                        room_id,
                        result: Ok(d),
                    })) = events.recv().await
                        && room_id == room_a
                        && d.in_spaces.iter().any(|s| s == &space_name)
                    {
                        break;
                    }
                }
            })
            .await
            .expect("room A space ancestor sync timeout");

            // Sync writer once so it knows the rooms, then send m.room.image_pack events.
            writer
                .sync_once(Default::default())
                .await
                .expect("writer sync");

            let make_pack_content = |display: &str, code: &str, mxc: &str| {
                let mut images = BTreeMap::new();
                images.insert(code.to_owned(), ImagePackImage::new(OwnedMxcUri::from(mxc)));
                let mut content = RoomImagePackEventContent::new(images);
                content.pack.display_name = Some(display.to_owned());
                content
            };

            let space_rid = RoomId::parse(&space_id).unwrap();
            let room_a_rid = RoomId::parse(&room_a).unwrap();
            let space_joined = writer.get_room(&space_rid).expect("writer space");
            let room_a_joined = writer.get_room(&room_a_rid).expect("writer room A");

            space_joined
                .send_state_event_for_key(
                    "space_pack",
                    make_pack_content("Space Pack", "space_blob", "mxc://localhost/space1"),
                )
                .await
                .expect("send space_pack");
            room_a_joined
                .send_state_event_for_key(
                    "room_pack",
                    make_pack_content("Room Pack", "room_blob", "mxc://localhost/room1"),
                )
                .await
                .expect("send room_pack");

            // 4. Request packs for Room A -> verify room_pack then space_pack via SDK.
            handle.send(MatrixCmd::EnsureEmotePacks {
                room_id: Some(room_a.clone()),
            });
            let catalog_a = tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::EmotePacks {
                        room_id: Some(rid),
                        catalog,
                    }) = events.recv().await
                        && rid == room_a
                    {
                        let has_room = catalog
                            .packs
                            .iter()
                            .any(|p| p.global_target() == Some((room_a.as_str(), "room_pack")));
                        let has_space = catalog
                            .packs
                            .iter()
                            .any(|p| p.global_target() == Some((space_id.as_str(), "space_pack")));
                        if has_room && has_space {
                            break catalog;
                        }
                    }
                }
            })
            .await
            .expect("timed out waiting for room_pack and space_pack through RoomListService");

            let room_pos = catalog_a
                .packs
                .iter()
                .position(|p| p.global_target() == Some((room_a.as_str(), "room_pack")))
                .unwrap();
            let space_pos = catalog_a
                .packs
                .iter()
                .position(|p| p.global_target() == Some((space_id.as_str(), "space_pack")))
                .unwrap();
            assert!(
                room_pos < space_pos,
                "room pack must precede space pack: {room_pos} vs {space_pos}"
            );
            assert!(!catalog_a.packs[room_pos].is_enabled_globally);
            assert!(!catalog_a.packs[space_pos].is_enabled_globally);

            // Also verify ManageCmd::Info on Room A reports room_pack in RoomDetails.image_packs.
            let details_a = tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Manage(ManageEvent::Info {
                        room_id,
                        result: Ok(d),
                    })) = events.recv().await
                        && room_id == room_a
                        && d.image_packs.iter().any(|p| p.state_key == "room_pack")
                    {
                        break d;
                    }
                }
            })
            .await
            .expect("RoomDetails.image_packs did not report room_pack");
            let info_pack = details_a
                .image_packs
                .iter()
                .find(|p| p.state_key == "room_pack")
                .unwrap();
            assert_eq!(info_pack.name, "Room Pack");
            assert!(!info_pack.is_enabled_globally);

            // 5. Request packs for Room B -> neither pack appears.
            handle.send(MatrixCmd::EnsureEmotePacks {
                room_id: Some(room_b.clone()),
            });
            let catalog_b_before = tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::EmotePacks {
                        room_id: Some(rid),
                        catalog,
                    }) = events.recv().await
                        && rid == room_b
                    {
                        break catalog;
                    }
                }
            })
            .await
            .expect("room B catalog before toggle");
            assert!(
                !catalog_b_before.packs.iter().any(|p| {
                    p.global_target() == Some((room_a.as_str(), "room_pack"))
                        || p.global_target() == Some((space_id.as_str(), "space_pack"))
                }),
                "Room B must not inherit Room A or Space S packs before global toggle"
            );

            // 6. Toggle room_pack globally ON.
            toggled_on = Some((room_a.clone(), "room_pack".to_owned()));
            handle.send(MatrixCmd::SetImagePackEnabledGlobally {
                room_id: room_a.clone(),
                state_key: "room_pack".to_owned(),
                enabled: true,
            });
            let mut saw_result = false;
            let mut saw_catalog = false;
            tokio::time::timeout(Duration::from_secs(30), async {
                while !saw_result || !saw_catalog {
                    match events.recv().await {
                        Some(MatrixEvent::ImagePackGlobalResult {
                            room_id,
                            state_key,
                            enabled: true,
                            result,
                        }) if room_id == room_a && state_key == "room_pack" => {
                            result.expect("global toggle ON");
                            saw_result = true;
                        }
                        Some(MatrixEvent::EmotePacks {
                            room_id: Some(rid),
                            catalog,
                        }) if rid == room_b => {
                            if let Some(pack) = catalog
                                .packs
                                .iter()
                                .find(|p| p.global_target() == Some((room_a.as_str(), "room_pack")))
                                && pack.is_enabled_globally
                            {
                                saw_catalog = true;
                            }
                        }
                        _ => {}
                    }
                }
            })
            .await
            .expect("timed out waiting for global ON in Room B");

            // 7. Toggle room_pack globally OFF.
            handle.send(MatrixCmd::SetImagePackEnabledGlobally {
                room_id: room_a.clone(),
                state_key: "room_pack".to_owned(),
                enabled: false,
            });
            toggled_on = None;
            let mut saw_off_result = false;
            let mut saw_off_catalog = false;
            tokio::time::timeout(Duration::from_secs(30), async {
                while !saw_off_result || !saw_off_catalog {
                    match events.recv().await {
                        Some(MatrixEvent::ImagePackGlobalResult {
                            room_id,
                            state_key,
                            enabled: false,
                            result,
                        }) if room_id == room_a && state_key == "room_pack" => {
                            result.expect("global toggle OFF");
                            saw_off_result = true;
                        }
                        Some(MatrixEvent::EmotePacks {
                            room_id: Some(rid),
                            catalog,
                        }) if rid == room_b => {
                            let still_has = catalog
                                .packs
                                .iter()
                                .any(|p| p.global_target() == Some((room_a.as_str(), "room_pack")));
                            if !still_has {
                                saw_off_catalog = true;
                            }
                        }
                        _ => {}
                    }
                }
            })
            .await
            .expect("timed out waiting for global OFF in Room B");
        })
        .catch_unwind()
        .await;

        if let Some((rid, key)) = toggled_on {
            handle.send(MatrixCmd::SetImagePackEnabledGlobally {
                room_id: rid,
                state_key: key,
                enabled: false,
            });
            let _ = tokio::time::timeout(Duration::from_secs(10), async {
                while let Some(ev) = events.recv().await {
                    if matches!(ev, MatrixEvent::ImagePackGlobalResult { .. }) {
                        break;
                    }
                }
            })
            .await;
        }
        handle.send(MatrixCmd::Manage(ManageCmd::StopInfo));
        for rid in &cleanup_rooms {
            handle.send(MatrixCmd::Manage(ManageCmd::Leave {
                room_id: rid.clone(),
            }));
            let _ = tokio::time::timeout(Duration::from_secs(15), async {
                while let Some(ev) = events.recv().await {
                    if matches!(
                        ev,
                        MatrixEvent::Manage(ManageEvent::Left { room_id, .. }) if room_id == *rid
                    ) {
                        break;
                    }
                }
            })
            .await;
        }
        let _ = writer.matrix_auth().logout().await;
        handle.send(MatrixCmd::Logout);
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(ev) = events.recv().await {
                if matches!(ev, MatrixEvent::NeedLogin { .. }) {
                    break;
                }
            }
        })
        .await;
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);

        if let Err(payload) = outcome {
            std::panic::resume_unwind(payload);
        }
    }

    /// A panic while toggling a room's image pack globally emits an `Err`
    /// `ImagePackGlobalResult` so Room Info never stays stuck in busy state.
    #[tokio::test]
    async fn panicking_image_pack_toggle_emits_error_fallback() {
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        super::run_guarded_image_pack_toggle(
            "!r:x".to_owned(),
            "pack".to_owned(),
            true,
            tx,
            |_, _| async {
                panic!("synthetic image pack toggle panic");
            },
        )
        .await;
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::ImagePackGlobalResult {
                ref room_id,
                ref state_key,
                enabled: true,
                result: Err(_),
            }) if room_id == "!r:x" && state_key == "pack"
        ));
    }
}
