//! Opt-in benchmark helpers for measuring browser half-block picture decoding, encoding,
//! and scrolling under CPU throttling (`--features bench-pictures`). Compiled out of all
//! normal builds.

use std::io::Cursor;

use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use matrix_sdk::ruma::OwnedMxcUri;
use matrix_sdk::ruma::events::room::MediaSource;

use crate::action::Pane;
use crate::app::App;
use crate::images::{
    AVATAR_PIXELS, BROWSER_FULL_PIXELS, BROWSER_THUMBNAIL_PIXELS, DecodeLimits, Decoded,
    check_browser_bitmap_header, decode, decode_avatar, decode_with_limits,
};
use crate::matrix::MatrixEvent;
use crate::model::{ImageInfo, ImageSource, ItemRef, MediaRef, Message, Room, RoomKind, SendState};

/// Generates a realistic photographic-like thumbnail (`width` × `height`) encoded as JPEG
/// (or PNG when `png` is true) so decoding exercises real Huffman/IDCT or DEFLATE work.
pub fn synthetic_thumbnail(index: usize, width: u32, height: u32, png: bool) -> Vec<u8> {
    let (w, h) = (width.max(1), height.max(1));
    let seed = (index as u32).wrapping_mul(2_654_435_761);
    let img = RgbImage::from_fn(w, h, |x, y| {
        let fx = x as f32 / w as f32;
        let fy = y as f32 / h as f32;
        let wave = ((fx * 9.0 + (index as f32) * 0.7).sin() * (fy * 7.0).cos() * 48.0) as i32;
        let grain = (x
            .wrapping_mul(374_761_393)
            .wrapping_add(y.wrapping_mul(668_265_263))
            .wrapping_add(seed)
            >> 25) as i32
            - 64;
        let r = ((fx * 220.0) as i32 + wave + grain / 3).clamp(0, 255) as u8;
        let g = (((1.0 - fy) * 200.0) as i32 - wave + grain / 4).clamp(0, 255) as u8;
        let b =
            ((((index * 47) % 180) as i32) + ((fy * 120.0) as i32) + grain / 3).clamp(0, 255) as u8;
        Rgb([r, g, b])
    });
    let dyn_img = DynamicImage::ImageRgb8(img);
    let mut out = Vec::new();
    let format = if png {
        ImageFormat::Png
    } else {
        ImageFormat::Jpeg
    };
    let _ = dyn_img.write_to(&mut Cursor::new(&mut out), format);
    out
}

/// Decodes `bytes` with the browser's inline thumbnail ceiling (`BROWSER_THUMBNAIL_PIXELS`).
pub fn decode_thumbnail(bytes: &[u8]) -> Result<Decoded, String> {
    decode(bytes, BROWSER_THUMBNAIL_PIXELS)
}

/// Decodes `bytes` down to `BROWSER_THUMBNAIL_PIXELS` (or `BROWSER_FULL_PIXELS` when
/// `viewer` is true) using either uncapped (`NATIVE`) or `BROWSER` decode limits, for
/// measuring large encrypted-room images and verifying DCT-scaled JPEG decodes & caps.
pub fn decode_measured(bytes: &[u8], capped: bool) -> Result<(u32, u32), String> {
    decode_measured_for(bytes, capped, false)
}

pub fn decode_measured_for(bytes: &[u8], capped: bool, viewer: bool) -> Result<(u32, u32), String> {
    let limits = if capped {
        DecodeLimits::BROWSER
    } else {
        DecodeLimits::NATIVE
    };
    let ceiling = if viewer {
        BROWSER_FULL_PIXELS
    } else {
        BROWSER_THUMBNAIL_PIXELS
    };
    decode_with_limits(bytes, ceiling, limits).map(|d| d.original)
}

/// Replaces `app`'s rooms with a single `#bench` room holding `count` picture messages
/// sized to `dims`, and returns their cache keys.
pub fn setup_picture_room(
    app: &mut App,
    count: usize,
    dims: (u32, u32),
    sticker: bool,
) -> Vec<String> {
    app.images.clear();
    let mut room = Room::new("!bench:example.org", "bench", RoomKind::Room);
    let mut keys = Vec::with_capacity(count);
    for i in 0..count {
        let key = format!("mxc://bench.local/thumb-{i}");
        let name = format!("photo-{i:02}.jpg");
        let msg = Message {
            id: format!("bench-{i}"),
            item: Some(ItemRef::Event(format!("$bench-{i}:example.org"))),
            state: SendState::Sent,
            sender: if i % 2 == 0 {
                "alice".into()
            } else {
                "bob".into()
            },
            sender_id: Some(if i % 2 == 0 {
                "@alice:example.org".into()
            } else {
                "@bob:example.org".into()
            }),
            time: format!("10:{:02}", i % 60),
            day: "Today".into(),
            body: format!("🖼  {name}"),
            image: Some(ImageInfo {
                key: key.clone(),
                source: ImageSource::Matrix(Box::new(MediaRef {
                    full: MediaSource::Plain(OwnedMxcUri::from(key.as_str())),
                    thumbnail: None,
                })),
                name,
                caption: None,
                dimensions: Some(dims),
                size: Some(8192),
                mime: Some("image/jpeg".into()),
                sticker,
                blurhash: None,
                animated: None,
            }),
            ..Message::default()
        };
        keys.push(key);
        room.messages.push(msg);
    }
    app.rooms = vec![room];
    app.active = 0;
    app.focus = Pane::Timeline;
    app.timeline.scroll = 0;
    app.timeline.selected = None;
    app.timeline.reached_start = true;
    app.timeline_rev += 1;
    app.mark_dirty();
    keys
}

/// Feeds a decoded inline thumbnail into `app` through the normal `MatrixEvent::Image` path.
pub fn deliver_thumbnail(app: &mut App, key: &str, decoded: Decoded) {
    app.on_matrix(MatrixEvent::Image {
        key: key.to_owned(),
        full: false,
        result: Ok(decoded),
    });
}

/// Decodes a synthetic room/user avatar with the native avatar pipeline (`96×96`).
pub fn decode_avatar_thumb(bytes: &[u8]) -> Result<Decoded, String> {
    decode_avatar(bytes)
}

/// Validates a synthetic avatar's header (zero pixel decoding) for the browser-native
/// `MatrixEvent::AvatarBytes` path.
pub fn check_avatar_header(bytes: &[u8]) -> Result<(&'static str, (u32, u32)), String> {
    let header = check_browser_bitmap_header(bytes)?;
    Ok((header.mime, header.oriented_dimensions))
}

/// Replaces `app`'s room list with `count` rooms (half direct chats, half group rooms),
/// each with its own avatar URL and preview text, focused on the sidebar so CPU-throttled
/// steady and scroll frame times can be measured with `avatars_enabled` off (before) vs
/// on (after) and with `room_previews` off (`2×1` tiles) vs on (`4×2` tiles + clipped halves).
pub fn setup_avatar_rooms(
    app: &mut App,
    count: usize,
    avatars_enabled: bool,
    room_previews: bool,
) -> Vec<String> {
    app.images.clear();
    app.images.set_browser_avatars(avatars_enabled);
    let mut rooms = Vec::with_capacity(count);
    let mut urls = Vec::with_capacity(count);
    for i in 0..count {
        let direct = i % 2 == 0;
        let kind = if direct {
            RoomKind::Person
        } else {
            RoomKind::Room
        };
        let id = format!("!bench-av-{i:03}:example.org");
        let name = if direct {
            format!("Person {i:03}")
        } else {
            format!("Avatar Room {i:03}")
        };
        let url = format!("mxc://bench.local/avatar-{i:03}");
        let mut room = Room::new(&id, &name, kind);
        room.avatar = Some(url.clone());
        room.preview = Some(format!("Latest message preview in room {i:03}"));
        rooms.push(room);
        urls.push(url);
    }
    app.rooms = rooms;
    app.active = 0;
    app.focus = Pane::Sidebar;
    app.sidebar.hidden = false;
    app.sidebar.cursor = 0;
    app.sidebar.scroll = 0;
    app.sidebar.filter.clear();
    app.sidebar.unread_only = false;
    app.sidebar.people_only = false;
    app.room_previews = room_previews;
    app.modal = None;
    app.help_open = false;
    app.mark_dirty();
    urls
}

/// Current sidebar scroll offset (in rows) so scroll benchmarks can verify every step moves.
pub fn sidebar_scroll(app: &App) -> usize {
    app.sidebar.scroll
}

/// Generates one synthetic `AVATAR_PIXELS` (96×96) JPEG avatar payload.
pub fn synthetic_avatar(index: usize) -> Vec<u8> {
    synthetic_thumbnail(index, AVATAR_PIXELS.0, AVATAR_PIXELS.1, false)
}

/// Feeds header-verified compressed avatar bytes into `app` through the real browser
/// `MatrixEvent::AvatarBytes` path (zero Rust pixel decode).
pub fn deliver_avatar_bytes(
    app: &mut App,
    url: &str,
    bytes: Vec<u8>,
    mime: &'static str,
    original: (u32, u32),
) {
    if app.images.browser_avatars() {
        // Ensure off-screen rooms in the scrollable list are also in `Loading` state so
        // `on_avatar_bytes` caches every room's avatar before the scroll benchmark runs.
        let _ = app.images.request_avatar(url);
        let _ = app.images.take_avatar_requests();
    }
    app.on_matrix(MatrixEvent::AvatarBytes {
        url: url.to_owned(),
        bytes,
        mime,
        original,
    });
}

/// Feeds a decoded avatar into `app` through the native `MatrixEvent::Avatar` path.
pub fn deliver_avatar(app: &mut App, url: &str, decoded: Decoded) {
    app.on_matrix(MatrixEvent::Avatar {
        url: url.to_owned(),
        result: Ok(decoded),
    });
}

/// Yields a browser macrotask (`MessageChannel`, with `setTimeout(0)` fallback) between
/// decodes, matching `Media::fetch`.
#[cfg(target_family = "wasm")]
pub async fn yield_turn() {
    crate::rt::yield_turn().await;
}
