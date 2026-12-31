//! Sending a message on to another room, as a copy that stands alone. A file is fetched and
//! uploaded again only where one of the two rooms is encrypted and the other is not; what that may
//! take in time and memory is bounded here.

use std::time::Duration;

use matrix_sdk::attachment::{
    AttachmentConfig, AttachmentInfo, BaseAudioInfo, BaseFileInfo, BaseImageInfo, BaseVideoInfo,
    Thumbnail,
};
use matrix_sdk::ruma::EventId;
use matrix_sdk::ruma::events::room::MediaSource;
use matrix_sdk::ruma::events::room::message::{
    FormattedBody, MessageType, RoomMessageEventContent, SyncRoomMessageEvent,
    TextMessageEventContent,
};
use matrix_sdk::ruma::events::sticker::{StickerEventContent, SyncStickerEvent};
use matrix_sdk::ruma::events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent};
use matrix_sdk::{Client, Room, RoomState};

use super::is_event_redacted;
use crate::matrix::direct::{NotSent, Unsaid, Way};
use crate::matrix::media::Wanted;
use crate::matrix::{on_server, requests, search};
use crate::rt;

/// Sending a forwarded message, for a file with its upload; and the download of its thumbnail
/// (a small picture).
const FORWARD_TIMEOUT: Duration = Duration::from_secs(60);

/// The download of a file to forward goes on as long as data comes: one that brings
/// nothing (less than 4 kB in 30 s) ends there, as every download does, so this bounds
/// only the whole, as for a save through the browser's downloads. A minute in all cut a
/// large file on a slow line (100 MB in a minute takes 13 Mbit/s).
const FORWARD_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// What the steps of a forward across the encryption boundary may take.
#[derive(Clone, Copy, Debug)]
struct ForwardLimits {
    /// The file's download, in all.
    download: Duration,
    /// The thumbnail's download, and the upload, each in all.
    rest: Duration,
    /// Each download, without progress.
    idle: Duration,
}

const FORWARD_LIMITS: ForwardLimits = ForwardLimits {
    download: FORWARD_DOWNLOAD_TIMEOUT,
    rest: FORWARD_TIMEOUT,
    idle: crate::matrix::media::IDLE,
};

struct MediaForward {
    source: MediaSource,
    thumbnail_source: Option<MediaSource>,
    thumbnail_size: Option<(matrix_sdk::ruma::UInt, matrix_sdk::ruma::UInt, String)>,
    filename: String,
    body: String,
    formatted: Option<FormattedBody>,
    mimetype: Option<String>,
    info: AttachmentInfo,
}

fn source_is_encrypted(source: &MediaSource) -> bool {
    matches!(source, MediaSource::Encrypted(_))
}

fn extract_media_forward(msgtype: &MessageType) -> Option<MediaForward> {
    #[expect(clippy::wildcard_enum_match_arm, reason = "foreign ruma MessageType")]
    match msgtype {
        MessageType::Image(c) => {
            let thumb_src = c.info.as_ref().and_then(|i| i.thumbnail_source.clone());
            let thumb_dims = c.info.as_ref().and_then(|i| {
                let ti = i.thumbnail_info.as_deref()?;
                Some((ti.width?, ti.height?, ti.mimetype.clone()?))
            });
            let info =
                AttachmentInfo::Image(c.info.as_deref().map_or_else(BaseImageInfo::default, |i| {
                    BaseImageInfo {
                        height: i.height,
                        width: i.width,
                        size: i.size,
                        blurhash: i.blurhash.clone(),
                        is_animated: i.is_animated,
                    }
                }));
            Some(MediaForward {
                source: c.source.clone(),
                thumbnail_source: thumb_src,
                thumbnail_size: thumb_dims,
                filename: c.filename().to_owned(),
                body: c.body.clone(),
                formatted: c.formatted.clone(),
                mimetype: c.info.as_deref().and_then(|i| i.mimetype.clone()),
                info,
            })
        }
        MessageType::File(c) => {
            let thumb_src = c.info.as_ref().and_then(|i| i.thumbnail_source.clone());
            let thumb_dims = c.info.as_ref().and_then(|i| {
                let ti = i.thumbnail_info.as_deref()?;
                Some((ti.width?, ti.height?, ti.mimetype.clone()?))
            });
            let info = AttachmentInfo::File(
                c.info
                    .as_deref()
                    .map_or_else(BaseFileInfo::default, |i| BaseFileInfo { size: i.size }),
            );
            Some(MediaForward {
                source: c.source.clone(),
                thumbnail_source: thumb_src,
                thumbnail_size: thumb_dims,
                filename: c.filename().to_owned(),
                body: c.body.clone(),
                formatted: c.formatted.clone(),
                mimetype: c.info.as_deref().and_then(|i| i.mimetype.clone()),
                info,
            })
        }
        MessageType::Video(c) => {
            let thumb_src = c.info.as_ref().and_then(|i| i.thumbnail_source.clone());
            let thumb_dims = c.info.as_ref().and_then(|i| {
                let ti = i.thumbnail_info.as_deref()?;
                Some((ti.width?, ti.height?, ti.mimetype.clone()?))
            });
            let info =
                AttachmentInfo::Video(c.info.as_deref().map_or_else(BaseVideoInfo::default, |i| {
                    BaseVideoInfo {
                        duration: i.duration,
                        height: i.height,
                        width: i.width,
                        size: i.size,
                        blurhash: i.blurhash.clone(),
                    }
                }));
            Some(MediaForward {
                source: c.source.clone(),
                thumbnail_source: thumb_src,
                thumbnail_size: thumb_dims,
                filename: c.filename().to_owned(),
                body: c.body.clone(),
                formatted: c.formatted.clone(),
                mimetype: c.info.as_deref().and_then(|i| i.mimetype.clone()),
                info,
            })
        }
        MessageType::Audio(c) => {
            let info =
                AttachmentInfo::Audio(c.info.as_deref().map_or_else(BaseAudioInfo::default, |i| {
                    BaseAudioInfo {
                        duration: i.duration,
                        size: i.size,
                        waveform: None,
                    }
                }));
            Some(MediaForward {
                source: c.source.clone(),
                thumbnail_source: None,
                thumbnail_size: None,
                filename: c.filename().to_owned(),
                body: c.body.clone(),
                formatted: c.formatted.clone(),
                mimetype: c.info.as_deref().and_then(|i| i.mimetype.clone()),
                info,
            })
        }
        _ => None,
    }
}

/// Forwards a message from `from_room` into `to_room` as a standalone copy (`relates_to = None`).
/// Reuses existing MXC media URLs/blobs whenever encryption domain allows, and downloads &
/// re-uploads when crossing between encrypted and unencrypted rooms.
pub(in crate::matrix) async fn forward_message(
    client: &Client,
    from_room: &Room,
    to_room: &Room,
    event_id: &str,
    budget: Option<&crate::matrix::media::ByteBudget>,
    way: Way,
) -> Result<(), NotSent> {
    if to_room.state() != RoomState::Joined {
        return Err("Join the target room before forwarding to it.".into());
    }
    way.begins(to_room, "forward that message")?;
    let eid = EventId::parse(event_id).map_err(|_| "That is not a valid message ID.".to_owned())?;
    let loading = search::load_event_with_replacements(from_room, &eid);
    let (event, edits) = rt::timeout(requests::STEP, loading)
        .await
        .map_err(|_| requests::late("forward that message"))?
        .ok_or_else(|| "Could not find the message to forward.".to_owned())?;

    if event.kind.is_utd() {
        return Err("Cannot forward an encrypted message that cannot be decrypted.".into());
    }
    if is_event_redacted(&event) {
        return Err("Cannot forward a deleted message.".into());
    }

    match event.raw().deserialize() {
        Ok(AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(msg))) => {
            let SyncRoomMessageEvent::Original(orig) = msg else {
                return Err("Cannot forward a deleted message.".into());
            };
            let replaced = search::latest_replacement(&event, &edits)
                .or_else(|| search::bundled_replacement(&event));
            let msgtype = replaced.unwrap_or_else(|| orig.content.msgtype.clone());

            if let Some(media) = extract_media_forward(&msgtype) {
                let to_encrypted = encrypts(&way, to_room, "forward that media").await?;
                let src_encrypted = source_is_encrypted(&media.source);
                let thumb_matches = media
                    .thumbnail_source
                    .as_ref()
                    .is_none_or(|t| source_is_encrypted(t) == to_encrypted);
                if src_encrypted == to_encrypted && thumb_matches {
                    // Same encryption state: send standalone copy reusing the existing MXC blob.
                    return send_on(way, to_room, RoomMessageEventContent::new(msgtype)).await;
                }
                // Cross-boundary forwarding: download decrypted bytes and re-upload appropriately.
                forward_media_reupload(client, to_room, media, budget, way).await
            } else {
                // Standalone copy: `RoomMessageEventContent::new` clears `relates_to` and `mentions`.
                send_on(way, to_room, RoomMessageEventContent::new(msgtype)).await
            }
        }
        Ok(AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::Sticker(sticker))) => {
            let SyncStickerEvent::Original(orig) = sticker else {
                return Err("Cannot forward a deleted sticker.".into());
            };
            let to_encrypted = encrypts(&way, to_room, "forward that sticker").await?;
            #[expect(clippy::wildcard_enum_match_arm, reason = "foreign ruma MediaSource")]
            match MediaSource::from(orig.content.source.clone()) {
                MediaSource::Plain(url) if !to_encrypted => {
                    let content = StickerEventContent::new(
                        orig.content.body.clone(),
                        orig.content.info.clone(),
                        url,
                    );
                    let (what, done) = ("forward that sticker", "the sticker was forwarded");
                    let number = way.number.clone();
                    let sending = to_room.send(content).with_transaction_id(number);
                    way.send(to_room, FORWARD_TIMEOUT, what, done, sending)
                        .await
                }
                source => {
                    let media = MediaForward {
                        source,
                        thumbnail_source: orig.content.info.thumbnail_source.clone(),
                        thumbnail_size: orig
                            .content
                            .info
                            .thumbnail_info
                            .as_deref()
                            .and_then(|ti| Some((ti.width?, ti.height?, ti.mimetype.clone()?))),
                        filename: orig.content.body.clone(),
                        body: orig.content.body.clone(),
                        formatted: None,
                        mimetype: orig.content.info.mimetype.clone(),
                        info: AttachmentInfo::Image(BaseImageInfo {
                            height: orig.content.info.height,
                            width: orig.content.info.width,
                            size: orig.content.info.size,
                            blurhash: None,
                            is_animated: None,
                        }),
                    };
                    forward_media_reupload(client, to_room, media, budget, way).await
                }
            }
        }
        _ => Err("This message type cannot be forwarded.".into()),
    }
}

/// Whether the files in `to_room` are encrypted. While nobody can say so, that does not go there
/// which is to be sent (`what` could not be done): as it is, others than the people of the room
/// might read it. (Of a text the SDK asks the same by itself before it sends it.)
async fn encrypts(way: &Way, to_room: &Room, what: &'static str) -> Result<bool, String> {
    let said = way.door.encrypted(to_room, on_server::ENCRYPTED).await;
    said.map_err(|unsaid| match unsaid {
        Unsaid::Blocked(_) => unsaid.told(what),
        Unsaid::Late | Unsaid::Failed(_) => {
            format!("Could not {what}: the server does not say whether that room is encrypted.")
        }
    })
}

/// Sends the copy of a forwarded message.
async fn send_on(way: Way, to_room: &Room, copy: RoomMessageEventContent) -> Result<(), NotSent> {
    let (what, done) = ("forward that message", "the message was forwarded");
    let sending = to_room.send(copy).with_transaction_id(way.number.clone());
    way.send(to_room, FORWARD_TIMEOUT, what, done, sending)
        .await
}

/// What is asked for to be sent on, with the size that its sender says it has.
fn wanted(info: &AttachmentInfo) -> Wanted {
    match info {
        AttachmentInfo::Image(info) => Wanted::Picture(info.size.map(u64::from)),
        AttachmentInfo::File(info) => Wanted::File(info.size.map(u64::from)),
        AttachmentInfo::Video(info) => Wanted::File(info.size.map(u64::from)),
        AttachmentInfo::Audio(info) => Wanted::File(info.size.map(u64::from)),
        AttachmentInfo::Voice(info) => Wanted::File(info.size.map(u64::from)),
    }
}

async fn forward_media_reupload(
    client: &Client,
    to_room: &Room,
    media: MediaForward,
    budget: Option<&crate::matrix::media::ByteBudget>,
    way: Way,
) -> Result<(), NotSent> {
    forward_media_reupload_within(client, to_room, media, budget, way, FORWARD_LIMITS).await
}

/// [`forward_media_reupload`] within `limits` (the tests' are short).
async fn forward_media_reupload_within(
    client: &Client,
    to_room: &Room,
    media: MediaForward,
    budget: Option<&crate::matrix::media::ByteBudget>,
    way: Way,
    limits: ForwardLimits,
) -> Result<(), NotSent> {
    let max_bytes = (cfg!(target_family = "wasm") || budget.is_some())
        .then_some(crate::matrix::media::BROWSER_FORWARD_MAX_BYTES);
    let data = crate::matrix::media::download_for_forward(
        client,
        &media.source,
        wanted(&media.info),
        max_bytes,
        limits.download,
        limits.idle,
        budget,
    )
    .await
    .map_err(|refused| match refused {
        crate::matrix::media::Refused::LargerThanDeclared {
            actual: Some(size), ..
        } => format!(
            "Could not forward media: larger than its sender declared ({}).",
            crate::images::human_size_up(size),
        ),
        crate::matrix::media::Refused::LargerThanDeclared { actual: None, .. } => {
            "Could not forward media: larger than its sender declared.".to_owned()
        }
        crate::matrix::media::Refused::TooLarge(Some(size)) => match max_bytes {
            Some(cap) => format!(
                "Could not forward media: too large ({}; up to {}).",
                crate::images::human_size_up(size),
                crate::images::human_size_down(cap),
            ),
            None => format!(
                "Could not forward media: too large ({}).",
                crate::images::human_size_up(size),
            ),
        },
        crate::matrix::media::Refused::TooLarge(None) => match max_bytes {
            Some(cap) => format!(
                "Could not forward media: exceeds the {} limit.",
                crate::images::human_size_down(cap),
            ),
            None => "Could not forward media: too large.".to_owned(),
        },
        crate::matrix::media::Refused::Busy => {
            "Could not forward media: waiting for another download to finish.".to_owned()
        }
        crate::matrix::media::Refused::Failed => {
            "Could not forward media: downloading failed or took too long.".to_owned()
        }
    })?;

    let thumbnail = match (media.thumbnail_source, media.thumbnail_size) {
        (Some(thumb_source), Some((width, height, thumb_mime))) => {
            if let Ok(thumb_bytes) = crate::matrix::media::download_for_forward(
                client,
                &thumb_source,
                Wanted::Picture(None),
                max_bytes.map(|_| 1024 * 1024),
                limits.rest,
                limits.idle,
                budget,
            )
            .await
                // (An encrypted one can be whole and empty: the message goes without it, too.)
                && !thumb_bytes.is_empty()
                && let Ok(content_type) = thumb_mime.parse::<mime::Mime>()
                && let Ok(size) = matrix_sdk::ruma::UInt::try_from(thumb_bytes.len())
            {
                Some(Thumbnail {
                    data: thumb_bytes,
                    content_type,
                    height,
                    width,
                    size,
                })
            } else {
                None
            }
        }
        _ => None,
    };

    let content_type = media
        .mimetype
        .as_deref()
        .and_then(|s| s.parse::<mime::Mime>().ok())
        .unwrap_or(mime::APPLICATION_OCTET_STREAM);
    let caption = if media.body != media.filename || media.formatted.is_some() {
        Some(match media.formatted {
            Some(fmt) => {
                let mut t = TextMessageEventContent::plain(media.body);
                t.formatted = Some(fmt);
                t
            }
            None => TextMessageEventContent::plain(media.body),
        })
    } else {
        None
    };
    let config = AttachmentConfig::new()
        .info(media.info)
        .thumbnail(thumbnail)
        .caption(caption)
        .txn_id(way.number.clone());
    // The upload, and the message after it.
    let sending = to_room.send_attachment(&media.filename, &content_type, data, config);
    let (what, done) = ("forward that media", "it was forwarded");
    way.send(to_room, limits.rest, what, done, sending).await
}

#[cfg(test)]
mod tests;
