//! What the events about packs say. Anybody can have written them: names, shortcodes, addresses and
//! types are checked and cleaned here, and what is too much is cut. The two ways to read a pack,
//! from the SDK's type and from the event as it is, give the same.

use matrix_sdk::ruma::{MxcUri, RoomId};
use matrix_sdk_ui::image_packs::ImagePack;
use serde_json::Value;

use super::catalog::{CustomEmoji, EmotePack, StickerItem};
use super::{MAX_PACK_ROOMS, MAX_PACKS_PER_ROOM};
use crate::text::{is_blank, sanitize_line, truncate};

/// Images read per pack.
pub(super) const MAX_IMAGES_PER_PACK: usize = 300;

/// Longest shortcode kept, in bytes: what Matrix allows ("The length of a shortcode MUST NOT
/// exceed 100 bytes", Client-Server API, "Shortcode grammar").
pub const MAX_SHORTCODE_LEN: usize = 100;

/// Pack and sticker names are cut to this many columns.
pub(super) const MAX_NAME_WIDTH: usize = 64;

const MAX_MXC_LEN: usize = 255;

/// Longest state key of a pack, in bytes: what Matrix allows.
pub(super) const MAX_STATE_KEY_LEN: usize = 255;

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

#[cfg(test)]
mod tests;
