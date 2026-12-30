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
use super::answer::answer_within;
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
/// Longest shortcode kept, in bytes: what Matrix allows ("The length of a shortcode MUST NOT
/// exceed 100 bytes", Client-Server API, "Shortcode grammar").
pub const MAX_SHORTCODE_LEN: usize = 100;
/// Pack and sticker names are cut to this many columns.
const MAX_NAME_WIDTH: usize = 64;
const MAX_MXC_LEN: usize = 255;
/// Longest state key of a pack, in bytes: what Matrix allows.
const MAX_STATE_KEY_LEN: usize = 255;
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

/// The name of a pack: `named` by the pack itself, or else `fallback`.
fn pack_name(named: Option<&str>, fallback: &str) -> String {
    named
        .and_then(clean_name)
        .or_else(|| clean_name(fallback))
        .unwrap_or_else(|| "Pack".to_owned())
}

/// A picture as an event has it: nothing of it is checked yet.
struct Picture<'a> {
    shortcode: &'a str,
    url: &'a str,
    body: Option<&'a str>,
    /// Whether it is meant as an emoji, and as a sticker.
    usage: (bool, bool),
    /// Width and height.
    dimensions: Option<(u64, u64)>,
    size: Option<u64>,
    mime: Option<&'a str>,
}

/// The pack of `pictures`, whichever event they come from. All limits on the pictures of a
/// pack are here: how many there are, which shortcodes and addresses they may have, and what
/// is kept of their words, sizes and types. `None` when none can be used.
fn pack_of<'a>(
    id: String,
    name: String,
    pictures: impl Iterator<Item = Picture<'a>>,
) -> Option<EmotePack> {
    let mut emojis = Vec::new();
    let mut stickers = Vec::new();
    let usable = pictures.filter_map(|picture| {
        let shortcode = clean_shortcode(picture.shortcode)?;
        is_valid_mxc(picture.url).then_some((shortcode, picture))
    });
    for (shortcode, picture) in usable.take(MAX_IMAGES_PER_PACK) {
        let body = picture.body.and_then(clean_name);
        let (is_emote, is_sticker) = picture.usage;
        if is_emote {
            emojis.push(CustomEmoji {
                shortcode: shortcode.clone(),
                url: picture.url.to_owned(),
                body: body.clone(),
                pack_name: name.clone(),
            });
        }
        if is_sticker {
            stickers.push(StickerItem {
                name: body.unwrap_or_else(|| shortcode.clone()),
                shortcode,
                url: picture.url.to_owned(),
                pack_name: name.clone(),
                dimensions: picture.dimensions.and_then(|(w, h)| {
                    let (w, h) = (u32::try_from(w).ok()?, u32::try_from(h).ok()?);
                    (w > 0 && h > 0).then_some((w, h))
                }),
                size: picture.size,
                mime: picture.mime.and_then(clean_mime),
            });
        }
    }
    if emojis.is_empty() && stickers.is_empty() {
        return None;
    }
    Some(EmotePack {
        id,
        name,
        emojis,
        stickers,
        ..EmotePack::default()
    })
}

/// Reads one pack's content (`im.ponies.user_emotes`, `im.ponies.room_emotes` or
/// `m.room.image_pack`). `None` when it holds no usable image.
pub fn parse_pack_json(raw: &Value, default_name: &str, pack_id: &str) -> Option<EmotePack> {
    let pack_obj = raw.get("pack").and_then(Value::as_object);
    let named = pack_obj.and_then(|p| {
        p.get("display_name")
            .or_else(|| p.get("name"))
            .and_then(Value::as_str)
    });
    let name = pack_name(named, default_name);
    let pack_usage = parse_usage(
        pack_obj
            .and_then(|p| p.get("usage"))
            .and_then(Value::as_array),
        (true, true),
    );
    let entries = |field: &str| {
        let entries = raw.get(field).and_then(Value::as_object);
        entries.into_iter().flatten()
    };
    let images = entries("images").filter_map(|(shortcode, image)| {
        let info = image.get("info");
        let number = |field: &str| info?.get(field)?.as_u64();
        Some(Picture {
            shortcode,
            url: image.get("url")?.as_str()?,
            body: image.get("body").and_then(Value::as_str),
            usage: parse_usage(image.get("usage").and_then(Value::as_array), pack_usage),
            dimensions: number("w").zip(number("h")),
            size: number("size"),
            mime: info.and_then(|info| info.get("mimetype")?.as_str()),
        })
    });
    pack_of(pack_id.to_owned(), name.clone(), images).or_else(|| {
        // The oldest `im.ponies.user_emotes` form: `shortcodes: { "name": "mxc://…" }`.
        let emojis = entries("shortcodes").filter_map(|(shortcode, url)| {
            Some(Picture {
                shortcode,
                url: url.as_str().or_else(|| url.get("url")?.as_str())?,
                body: None,
                usage: (true, false),
                dimensions: None,
                size: None,
                mime: None,
            })
        });
        pack_of(pack_id.to_owned(), name, emojis)
    })
}

/// The id of the stable pack `state_key` of `room_id`; `None` if that key is too long.
fn stable_id(room_id: &RoomId, state_key: &str) -> Option<String> {
    (state_key.len() <= MAX_STATE_KEY_LEN).then(|| format!("{room_id}|{state_key}"))
}

/// Converts a stable `m.room.image_pack` returned by `matrix_sdk_ui::image_packs` into an
/// [`EmotePack`], enforcing all shortcode, `mxc://`, image count, and sanitization caps.
pub fn convert_sdk_pack(sdk: &ImagePack) -> Option<EmotePack> {
    let id = stable_id(&sdk.room_id, &sdk.state_key)?;
    let name = pack_name(sdk.content.pack.display_name.as_deref(), "");
    // The stable event has a usage for the pack alone, not one for each picture (Matrix 1.19).
    let usage = match (sdk.is_emoticon_pack(), sdk.is_sticker_pack()) {
        (false, false) => (true, true),
        pair => pair,
    };
    let pictures = sdk.content.images.iter().map(|(shortcode, image)| {
        let info = image.info.as_ref();
        Picture {
            shortcode,
            url: image.url.as_str(),
            body: image.body.as_deref(),
            usage,
            dimensions: info.and_then(|info| Some((info.width?.into(), info.height?.into()))),
            size: info.and_then(|info| info.size).map(u64::from),
            mime: info.and_then(|info| info.mimetype.as_deref()),
        }
    });
    Some(EmotePack {
        room_id: Some(sdk.room_id.to_string()),
        state_key: Some(sdk.state_key.clone()),
        is_enabled_globally: sdk.is_enabled_globally,
        ..pack_of(id, name, pictures)?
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
    let id = stable_id(room_id, state_key)?;
    Some(EmotePack {
        room_id: Some(room_id.to_string()),
        state_key: Some(state_key.to_owned()),
        is_enabled_globally,
        ..parse_pack_json(val.get("content")?, fallback_name, &id)?
    })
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
                        .filter(|k| k.len() <= MAX_STATE_KEY_LEN)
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
mod tests;
