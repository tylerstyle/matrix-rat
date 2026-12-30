//! Making a file ready to be sent ([`prepare`]). It is read, and `crate::upload` looks at what it
//! is: a picture gets a small version, and loses its metadata if the user wants that. What comes of
//! it is put as the SDK takes it ([`attachment`]): the bytes, their type, and what the message says
//! of them.
//!
//! This reads whole files and decodes pictures: it is not for the worker's loop.

use std::sync::Arc;

use matrix_sdk::attachment::{
    AttachmentInfo, BaseAudioInfo, BaseFileInfo, BaseImageInfo, BaseVideoInfo, Thumbnail,
};
use matrix_sdk::ruma::UInt;
use matrix_sdk::ruma::events::room::message::TextMessageEventContent;
use matrix_sdk_ui::timeline::{AttachmentConfig, AttachmentSource};

use super::outgoing::{OutgoingFile, VOICE_TOLD, VOICE_TOLD_WITHIN, VoiceMeta};
use crate::format::Outgoing;
use crate::images::BlurHash;
use crate::picture_metadata::Metadata;
use crate::upload::{self, NotReady, Prepared};

/// What the room sees as the name of a voice message: the same for every one, so
/// that nothing of where or when it was recorded goes along.
const VOICE_NAME: &str = "voice-message.ogg";
/// A voice message is Ogg/Opus, whatever the name of its file suggests.
const VOICE_MIME: &str = "audio/ogg";

/// A file made ready for the send queue: how it is named to the user, and what the SDK
/// takes.
pub(super) type Ready = (String, AttachmentSource, mime::Mime, AttachmentConfig);

/// What makes a file ready ([`prepare`]); a test puts in one that waits. A file read
/// from this machine's disk gets how its read goes (`Progress`), by which a read from a
/// folder that hangs is bounded.
pub(super) type Prepare = Arc<
    dyn Fn(OutgoingFile, Metadata, Option<u64>, Option<Progress>) -> Result<Ready, NotReady>
        + Send
        + Sync,
>;

/// How a read from this machine's disk goes ([`crate::user_fs::ReadProgress`]).
#[cfg(not(target_family = "wasm"))]
pub(super) type Progress = crate::user_fs::ReadProgress;
/// The browser reads nothing from a disk.
#[cfg(target_family = "wasm")]
pub(super) type Progress = ();

/// Makes a file ready, its read bounded by `progress` if it comes from the disk.
pub(in crate::matrix) fn prepare(
    file: OutgoingFile,
    metadata: Metadata,
    limit: Option<u64>,
    progress: Option<Progress>,
) -> Result<Ready, NotReady> {
    #[cfg(not(target_family = "wasm"))]
    if let Some(progress) = progress {
        return ready_with_progress(file, metadata, limit, &progress);
    }
    #[cfg(target_family = "wasm")]
    let _ = progress;
    ready(file, metadata, limit)
}

/// A file read (or taken from memory) and ready for the SDK, under the name the user
/// is told about it; or why it cannot be sent, as a sentence for the user. Reads the
/// file, decodes a picture: not for the worker's loop.
#[cfg(not(target_family = "wasm"))]
fn ready_with_progress(
    file: OutgoingFile,
    metadata: Metadata,
    limit: Option<u64>,
    progress: &crate::user_fs::ReadProgress,
) -> Result<Ready, NotReady> {
    let prepared = match file.voice {
        // The file of a recording has a name of this app's making.
        Some(_) => upload::prepare_source_as_with_progress(
            &file.source,
            VOICE_TOLD.to_owned(),
            metadata,
            limit,
            || progress.opened(),
            |n| progress.bytes(n),
            || progress.decoding(),
        )?,
        None => upload::prepare_source_with_progress(
            &file.source,
            metadata,
            limit,
            || progress.opened(),
            |n| progress.bytes(n),
            || progress.decoding(),
        )?,
    };
    let told = match file.voice {
        Some(_) => VOICE_TOLD_WITHIN.to_owned(),
        None => prepared.name.clone(),
    };
    let (source, mime, config) = attachment(prepared, file.voice)?;
    Ok((told, source, mime, config))
}

fn ready(file: OutgoingFile, metadata: Metadata, limit: Option<u64>) -> Result<Ready, NotReady> {
    let prepared = match file.voice {
        // The file of a recording has a name of this app's making.
        Some(_) => upload::prepare_source_as(&file.source, VOICE_TOLD.to_owned(), metadata, limit)?,
        None => upload::prepare_source(&file.source, metadata, limit)?,
    };
    let told = match file.voice {
        Some(_) => VOICE_TOLD_WITHIN.to_owned(),
        None => prepared.name.clone(),
    };
    let (source, mime, config) = attachment(prepared, file.voice)?;
    Ok((told, source, mime, config))
}

/// [`ready`] for bytes whose type is known (`mime`), whatever their `name` says.
#[cfg(not(target_family = "wasm"))]
pub(in crate::matrix) fn ready_known(
    name: String,
    mime: &str,
    bytes: Vec<u8>,
    metadata: Metadata,
    limit: Option<u64>,
) -> Result<Ready, NotReady> {
    let prepared = upload::prepare_known(name, mime, bytes, metadata, limit)?;
    let told = prepared.name.clone();
    let (source, mime, config) = attachment(prepared, None)?;
    Ok((told, source, mime, config))
}

/// What the SDK needs to send a prepared file, or why it cannot be sent (its type
/// cannot be expressed, which is never the case for the types this app assigns; or it
/// is no voice message that can be believed). With `voice` it is a voice message,
/// whatever the file is called.
fn attachment(
    prepared: Prepared,
    voice: Option<VoiceMeta>,
) -> Result<(AttachmentSource, mime::Mime, AttachmentConfig), String> {
    let size = UInt::new(prepared.bytes.len() as u64);
    if let Some(voice) = voice {
        // It goes out as Ogg, so it has to be Ogg: other clients would show a voice
        // message that does not play.
        if !prepared.bytes.starts_with(b"OggS") {
            return Err(format!(
                "{VOICE_TOLD} is not an Ogg recording and was not sent"
            ));
        }
        // Nobody would believe the length, this app included.
        if crate::audio::bounded_duration(voice.duration).is_none() {
            return Err(format!("{VOICE_TOLD} is too long and was not sent"));
        }
        // The SDK writes the block about the sound only for an audio type, and only
        // with both a length and a waveform.
        let info = AttachmentInfo::Voice(BaseAudioInfo {
            duration: Some(voice.duration),
            size,
            waveform: Some(voice.levels()),
        });
        let config = AttachmentConfig {
            info: Some(info),
            ..Default::default()
        };
        let source = AttachmentSource::Data {
            bytes: prepared.bytes,
            filename: VOICE_NAME.to_owned(),
        };
        let mime = VOICE_MIME.parse().map_err(|_| cannot(VOICE_TOLD_WITHIN))?;
        return Ok((source, mime, config));
    }
    let mime: mime::Mime = prepared.mime.parse().map_err(|_| cannot(&prepared.name))?;
    // The kind of message follows the type, and so must the details given with it.
    let info = match mime.type_() {
        mime::IMAGE => AttachmentInfo::Image(BaseImageInfo {
            width: prepared.picture.as_ref().map(|p| p.width.into()),
            height: prepared.picture.as_ref().map(|p| p.height.into()),
            size,
            // In the event, which an encrypted room encrypts, and nowhere else: the
            // upload itself says a file's name and type only.
            blurhash: prepared
                .picture
                .as_ref()
                .and_then(|p| blurhash_text(&p.blurhash)),
            ..Default::default()
        }),
        mime::VIDEO => AttachmentInfo::Video(BaseVideoInfo {
            width: prepared.video.as_ref().map(|v| v.width.into()),
            height: prepared.video.as_ref().map(|v| v.height.into()),
            duration: prepared.video.as_ref().and_then(|v| v.duration),
            size,
            blurhash: prepared
                .video
                .as_ref()
                .and_then(|v| blurhash_text(&v.blurhash)),
        }),
        mime::AUDIO => AttachmentInfo::Audio(BaseAudioInfo {
            size,
            ..Default::default()
        }),
        _ => AttachmentInfo::File(BaseFileInfo { size }),
    };
    let small = match mime.type_() {
        mime::IMAGE => prepared.picture.and_then(|picture| picture.thumbnail),
        mime::VIDEO => prepared.video.and_then(|video| video.thumbnail),
        _ => None,
    };
    let thumbnail = small.and_then(|small| {
        Some(Thumbnail {
            size: UInt::new(small.bytes.len() as u64)?,
            data: small.bytes,
            content_type: small.mime.parse().ok()?,
            width: small.width.into(),
            height: small.height.into(),
        })
    });
    let config = AttachmentConfig {
        info: Some(info),
        thumbnail,
        ..Default::default()
    };
    let source = AttachmentSource::Data {
        bytes: prepared.bytes,
        filename: prepared.name,
    };
    Ok((source, mime, config))
}

/// A blurred preview as an event says it.
pub(in crate::matrix) fn blurhash_text(blurhash: &Option<BlurHash>) -> Option<String> {
    blurhash.as_ref().map(|hash| hash.as_str().to_owned())
}

fn cannot(name: &str) -> String {
    format!("Could not send {name}")
}

/// A caption as the SDK takes it with a file, and its mentions.
pub(in crate::matrix) fn caption_content(
    caption: Outgoing,
) -> (
    Option<TextMessageEventContent>,
    Option<matrix_sdk::ruma::events::Mentions>,
) {
    match caption {
        Outgoing::Text {
            plain,
            html: None,
            mentions,
        } => (Some(TextMessageEventContent::plain(plain)), mentions),
        Outgoing::Text {
            plain,
            html: Some(html),
            mentions,
        } => (Some(TextMessageEventContent::html(plain, html)), mentions),
        // The UI does not offer these as captions.
        Outgoing::Emote { .. } | Outgoing::Notice { .. } | Outgoing::Rejected(_) => (None, None),
    }
}

#[cfg(test)]
mod tests;
