//! What a message carries besides words: pictures, stickers, sounds, videos, files and places. All of
//! it is as its sender states it, so names, types, sizes and lengths are cleaned and bounded here.
//! The files themselves are loaded in `matrix/media.rs`.

use matrix_sdk::ruma::UInt;
use matrix_sdk::ruma::events::AnySyncTimelineEvent;
use matrix_sdk::ruma::events::room::message::{
    AudioMessageEventContent, LocationMessageEventContent, VideoMessageEventContent,
};
use matrix_sdk::ruma::events::room::{ImageInfo as RumaImageInfo, MediaSource};
use matrix_sdk::ruma::serde::Raw;

use crate::images::BlurHash;
use crate::model::{Attachment, AudioMeta, ImageInfo, ImageSource, MediaKind, MediaRef, Message};
use crate::text::{sanitize, sanitize_line};

/// Longest type of a sound or a video that is kept, as its sender states it, in characters.
const MAX_STATED_TYPE: usize = 100;

fn media_source_key(source: &MediaSource) -> String {
    match source {
        MediaSource::Plain(uri) => uri.to_string(),
        MediaSource::Encrypted(file) => file.url.to_string(),
    }
}

fn parse_dimensions(width: Option<UInt>, height: Option<UInt>) -> Option<(u32, u32)> {
    let width = u32::try_from(u64::from(width?)).ok()?;
    let height = u32::try_from(u64::from(height?)).ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

fn format_duration(duration: std::time::Duration) -> String {
    crate::audio::length(duration)
}

/// The line of bars under a voice message; `None` without a waveform.
pub(super) fn waveform_bars(waveform: &[u16]) -> Option<String> {
    (!waveform.is_empty()).then(|| crate::audio::bars(waveform))
}

/// What a voice or audio message says about its sound, bounded: a believable length,
/// a short waveform, and its type (only ever used to pick a file ending).
pub(in crate::matrix) fn audio_meta(content: &AudioMessageEventContent) -> AudioMeta {
    let stated = content
        .info
        .as_ref()
        .and_then(|info| info.duration)
        .or_else(|| content.audio.as_ref().map(|audio| audio.duration));
    // As many as the event holds, which is bounded by the size of an event.
    let amplitudes: Vec<u64> = content
        .audio
        .as_ref()
        .map(|audio| {
            audio
                .waveform
                .iter()
                .map(|sample| u64::from(sample.get()))
                .collect()
        })
        .unwrap_or_default();
    AudioMeta {
        duration: stated.and_then(crate::audio::bounded_duration),
        waveform: crate::audio::bounded_waveform(&amplitudes),
        mime: content
            .info
            .as_ref()
            .and_then(|info| info.mimetype.as_deref())
            .map(|mime| sanitize_line(mime).chars().take(MAX_STATED_TYPE).collect()),
    }
}

pub(in crate::matrix) fn location_label(c: &LocationMessageEventContent) -> String {
    let uri = sanitize_line(c.geo_uri());
    let desc = c
        .location
        .as_ref()
        .and_then(|loc| loc.description.as_deref())
        .map(sanitize_line)
        .filter(|d| !d.trim().is_empty())
        .or_else(|| {
            let plain = sanitize_line(c.plain_text_representation());
            (!plain.trim().is_empty() && plain != uri).then_some(plain)
        });
    if let Some(desc) = desc {
        return desc;
    }
    if crate::rich::safe_geo_uri(&uri) {
        return uri;
    }
    "Location".to_owned()
}

pub(in crate::matrix) fn format_location(c: &LocationMessageEventContent) -> String {
    let uri = sanitize_line(c.geo_uri());
    let safe_uri = crate::rich::safe_geo_uri(&uri);
    let desc = c
        .location
        .as_ref()
        .and_then(|loc| loc.description.as_deref())
        .map(sanitize_line)
        .filter(|d| !d.trim().is_empty())
        .or_else(|| {
            let plain = sanitize_line(c.plain_text_representation());
            (!plain.trim().is_empty() && plain != uri).then_some(plain)
        });
    match (desc, safe_uri) {
        (Some(desc), true) if desc.contains(&uri) => format!("📍 {desc}"),
        (Some(desc), true) => format!("📍 {desc} · {uri}"),
        (Some(desc), false) => format!("📍 {desc}"),
        (None, true) => format!("📍 {uri}"),
        (None, false) => "📍 Location".to_owned(),
    }
}

/// Marks a message as carrying a file or playable media and returns the summary text.
#[allow(clippy::too_many_arguments)]
pub(super) fn attach_media(
    message: &mut Message,
    kind: MediaKind,
    icon: &str,
    source: &MediaSource,
    filename: &str,
    caption: Option<&str>,
    size: Option<UInt>,
    duration: Option<std::time::Duration>,
    waveform: Option<&str>,
) -> String {
    let key = media_source_key(source);
    let name = sanitize_line(filename);
    let name = if name.trim().is_empty() {
        match kind {
            MediaKind::Voice => "voice message",
            MediaKind::Audio => "audio",
            MediaKind::Video => "video",
            MediaKind::File | MediaKind::Picture => "attachment",
        }
        .to_owned()
    } else {
        name
    };
    let size = size.map(u64::from);
    let mut text = format!("{icon} {name}");
    if let Some(duration) = duration {
        text.push_str(" · ");
        text.push_str(&format_duration(duration));
    }
    if let Some(size) = size {
        text.push_str(" · ");
        text.push_str(&crate::images::human_size(size));
    }
    if let Some(bars) = waveform {
        text.push('\n');
        text.push_str(bars);
    }
    if let Some(caption) = caption.map(sanitize).filter(|c| !c.trim().is_empty()) {
        text.push('\n');
        text.push_str(&caption);
    }
    message.file = Some(Attachment {
        key: sanitize_line(&key),
        name,
        size,
        kind,
        source: Box::new(source.clone()),
        audio: None,
        mime: None,
        gif_loop: false,
    });
    text
}

#[derive(serde::Deserialize)]
struct MauGifInfo {
    #[serde(rename = "fi.mau.gif")]
    gif: Option<bool>,
}

#[derive(serde::Deserialize)]
struct MauGifContent {
    #[serde(rename = "fi.mau.gif")]
    gif: Option<bool>,
    info: Option<MauGifInfo>,
}

/// Whether an `m.video` event marks itself as a bridged silent looping GIF
/// via `content.info["fi.mau.gif"] == true` or `content["fi.mau.gif"] == true`.
fn is_mau_gif(event: &Raw<AnySyncTimelineEvent>) -> bool {
    event
        .get_field::<MauGifContent>("content")
        .ok()
        .flatten()
        .is_some_and(|content| {
            content.info.as_ref().and_then(|info| info.gif) == Some(true)
                || content.gif == Some(true)
        })
}

/// Marks a message as carrying the video `video`: the file with the type its sender
/// states, whether it loops as a bridged GIF does, and its still picture if it has one.
/// Returns the summary text.
///
/// `sent` is the message's event as it was first sent; `None` while it is on its way.
/// Whether the video loops is read from it, for an edited message too, whose `video` is
/// what the edit says: ruma's content does not hold the bridge's mark.
pub(super) fn attach_video(
    message: &mut Message,
    video: &VideoMessageEventContent,
    sent: Option<&Raw<AnySyncTimelineEvent>>,
) -> String {
    let info = video.info.as_deref();
    let summary = attach_media(
        message,
        MediaKind::Video,
        "🎞 ",
        &video.source,
        video.filename(),
        video.caption(),
        info.and_then(|i| i.size),
        info.and_then(|i| i.duration),
        None,
    );
    if let Some(file) = &mut message.file {
        file.mime = info
            .and_then(|i| i.mimetype.as_deref())
            .map(|mime| sanitize_line(mime).chars().take(MAX_STATED_TYPE).collect())
            .filter(|mime: &String| !mime.is_empty());
        file.gif_loop = sent.is_some_and(is_mau_gif);
    }
    if let Some(thumb_src) = info.and_then(|i| i.thumbnail_source.clone()) {
        let thumb_info = info.and_then(|i| i.thumbnail_info.as_deref());
        let dimensions = thumb_info
            .and_then(|ti| parse_dimensions(ti.width, ti.height))
            .or_else(|| info.and_then(|i| parse_dimensions(i.width, i.height)));
        let size = thumb_info.and_then(|ti| ti.size).map(u64::from);
        let name = message
            .file
            .as_ref()
            .map_or_else(|| "video".to_owned(), |f| f.name.clone());
        message.image = Some(ImageInfo {
            key: sanitize_line(&media_source_key(&thumb_src)),
            source: ImageSource::Matrix(Box::new(MediaRef {
                full: thumb_src,
                thumbnail: None,
            })),
            name,
            caption: None,
            dimensions,
            size,
            mime: thumb_info.and_then(|ti| ti.mimetype.clone()),
            sticker: false,
            // A video's is of its preview picture.
            blurhash: blurhash(info.and_then(|i| i.blurhash.as_deref())),
            // It plays as a video, or not at all.
            animated: Some(false),
        });
    }
    summary
}

/// What the UI needs to show a picture. Everything in it comes from the sender.
pub(in crate::matrix) fn image_info(
    source: MediaSource,
    filename: &str,
    caption: Option<&str>,
    info: Option<&RumaImageInfo>,
) -> ImageInfo {
    let key = media_source_key(&source);
    let name = sanitize_line(filename);
    let dimensions = info.and_then(|info| parse_dimensions(info.width, info.height));
    let thumbnail = info.and_then(|info| {
        let size = info
            .thumbnail_info
            .as_ref()
            .and_then(|thumbnail| thumbnail.size)
            .map(u64::from);
        Some((info.thumbnail_source.clone()?, size))
    });
    ImageInfo {
        key: sanitize_line(&key),
        source: ImageSource::Matrix(Box::new(MediaRef {
            full: source,
            thumbnail,
        })),
        name: if name.trim().is_empty() {
            "image".to_owned()
        } else {
            name
        },
        caption: caption
            .map(sanitize)
            .filter(|caption| !caption.trim().is_empty()),
        dimensions,
        size: info.and_then(|info| info.size).map(u64::from),
        mime: info.and_then(|info| info.mimetype.clone()),
        sticker: false,
        blurhash: blurhash(info.and_then(|info| info.blurhash.as_deref())),
        animated: info.and_then(|info| info.is_animated),
    }
}

/// The blurred preview a sender put with a picture (`xyz.amorgan.blurhash`), if it is one:
/// anything else counts as none, and is not kept.
fn blurhash(text: Option<&str>) -> Option<BlurHash> {
    text.and_then(BlurHash::parse)
}

/// A sticker's picture, marked as one, and the line that stands for it where pictures
/// are not drawn. Its name is the event's `body`, made safe like a file's name.
pub(in crate::matrix) fn sticker_parts(
    content: &matrix_sdk::ruma::events::sticker::StickerEventContent,
) -> (ImageInfo, String) {
    let mut image = image_info(
        MediaSource::from(content.source.clone()),
        &content.body,
        None,
        Some(&content.info),
    );
    image.sticker = true;
    let body = format!("[sticker] {}", image.name);
    (image, body)
}

/// The text shown instead of a picture where pictures are not drawn.
pub(super) fn image_fallback(image: &ImageInfo) -> String {
    match &image.caption {
        Some(caption) => format!("🖼  {}\n{caption}", image.name),
        None => format!("🖼  {}", image.name),
    }
}

#[cfg(test)]
mod tests;
