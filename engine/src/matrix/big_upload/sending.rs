//! One big file on its way: it is gathered, uploaded, with a small picture of it, and the
//! message about it goes to the send queue, in its turn among what was sent to the room before.

use std::sync::Arc;

use matrix_sdk::ruma::events::room::message::{
    AudioInfo, AudioMessageEventContent, FileInfo, FileMessageEventContent,
    ImageMessageEventContent, MessageType, RoomMessageEventContentWithoutRelation,
    TextMessageEventContent, VideoInfo, VideoMessageEventContent,
};
use matrix_sdk::ruma::events::room::{EncryptedFile, ImageInfo, MediaSource, ThumbnailInfo};
use matrix_sdk::ruma::{OwnedMxcUri, UInt};
use matrix_sdk::{Client, Room};
use matrix_sdk_ui::timeline::Timeline;
use tokio::sync::oneshot;

use super::control::Control;
use super::notes::UnderWay;
#[cfg(any(target_family = "wasm", test))]
use super::server_answer::answer;
use super::slices::{Io, PlatformIo, UploadError, gather};
use super::{BigUploadState, update};
use crate::files::PickedFile;
use crate::format::Outgoing;
use crate::logsafe;
use crate::matrix::direct::{Door, Unsaid};
use crate::matrix::lanes::{Answer, Lanes, Rest, Turn};
use crate::matrix::on_server;
use crate::matrix::rooms::to_send::placed;
use crate::picture_metadata::Metadata;
use crate::upload::{self, BigFile, Thumbnail};

/// Content type of what goes out of an encrypted room: no one but its members can tell.
const ENCRYPTED_TYPE: &str = "application/octet-stream";

/// Why an upload failed when the server refused the session, even after it was renewed.
const SESSION_REFUSED: &str = "the server did not accept this session";

/// A [`super::BigUploadCmd::Start`], taken apart.
pub struct Started {
    pub upload: u64,
    pub attempt: u32,
    pub file: PickedFile,
    pub caption: Option<Outgoing>,
    /// The thread it goes to, if it is not the room itself.
    pub thread: Option<String>,
    pub reply_to: Option<String>,
    pub metadata: Metadata,
}

/// Uploads the file and hands the message about it to the send queue, in the lane of its room;
/// or why not. What became of the message in the lane has been told by then, and is the answer.
pub(super) async fn send(
    client: &Client,
    timeline: &Arc<Timeline>,
    command: Started,
    tell: &impl Fn(BigUploadState),
    (control, rest): (&Arc<Control>, Rest),
    (door, lanes, events, under_way): (&Door, &Lanes, &crate::matrix::MatrixEventTx, &UnderWay),
) -> Result<Option<BigUploadState>, String> {
    let room = timeline.room();
    // (Asked of a room that was joined just now. The file stays, to be sent again.)
    let encrypted = door.encrypted_whenever(room, on_server::ENCRYPTED).await;
    let encrypted = encrypted.map_err(|unsaid| match unsaid {
        Unsaid::Blocked(blocked) => blocked.to_string(),
        Unsaid::Late | Unsaid::Failed(_) => {
            "the room could not be asked whether it is encrypted".to_owned()
        }
    })?;
    if encrypted {
        tell(BigUploadState::Encrypting);
    }
    let mut io = PlatformIo::new(&command.file)?;
    let gathered = gather(&mut io, &command.file, command.metadata, encrypted).await?;
    let content_type = match gathered.keys {
        Some(_) => ENCRYPTED_TYPE,
        None => gathered.big.mime.as_str(),
    };
    let mut shown = None;
    let progress = |sent: u64, total: u64| {
        // A whole percent at a time: the app redraws for each.
        let percent = sent.min(total).saturating_mul(100).checked_div(total);
        if shown != Some(percent) {
            shown = Some(percent);
            tell(BigUploadState::Uploading { sent, total });
        }
    };
    let uri = upload_renewing(&mut io, client, (door, room), content_type, progress).await?;
    drop(io);
    let source = match gathered.keys {
        Some(keys) => MediaSource::Encrypted(Box::new(EncryptedFile::new(
            uri,
            keys.encryption_info,
            keys.hashes,
        ))),
        None => MediaSource::Plain(uri),
    };
    let small_version = gathered
        .big
        .picture
        .as_ref()
        .and_then(|p| p.thumbnail.as_ref())
        .or_else(|| {
            gathered
                .big
                .video
                .as_ref()
                .and_then(|v| v.thumbnail.as_ref())
        });
    let poster = match small_version {
        Some(small) => {
            may_go_on((door, room)).await?;
            poster(client, encrypted, small).await
        }
        None => None,
    };
    let (caption, mentions) = command
        .caption
        .map(crate::matrix::upload::caption_content)
        .unwrap_or((None, None));
    let mut content = RoomMessageEventContentWithoutRelation::new(message_type(
        &gathered.big,
        gathered.size,
        source,
        caption,
        poster,
    ));
    if let Some(mentions) = mentions {
        content = content.add_mentions(mentions);
    }
    let (upload, attempt) = (command.upload, command.attempt);
    let (queued, was_queued) = oneshot::channel();
    let piece = {
        let (timeline, control) = (Arc::clone(timeline), Arc::clone(control));
        let under_way = under_way.clone();
        let (thread, reply_to) = (command.thread.clone(), command.reply_to);
        move |mut turn: Turn, mut answer: Answer| async move {
            let content = placed(&timeline, thread.as_deref(), content, reply_to.as_deref());
            let content = match turn.load("the message you answer", content).await {
                Some(Ok(content)) => content,
                Some(Err(err)) => {
                    let _ = queued.send(Err(format!("{err:#}")));
                    return;
                }
                None => return,
            };
            let queue = async {
                // From here it goes: a cancel that comes now is answered once it is in the
                // queue.
                if !control.begin_queueing() {
                    return Err("cancelled".to_owned());
                }
                // First, as the page may be closed or killed in the middle of it.
                under_way.handed(upload, true).await;
                let queued = timeline.send(content.into()).await;
                queued.map(drop).map_err(|err| {
                    tracing::warn!(why = %logsafe::kind(&err), "could not queue the message about a big file");
                    NOT_QUEUED.to_owned()
                })
            };
            if let Some(outcome) = turn.write(timeline.room(), &mut answer, queue).await {
                // Told here: the upload's own task is gone where the worker has crashed meanwhile.
                let state = control.end(outcome);
                match state.clone() {
                    Some(state) => answer.give(update(upload, attempt, state)),
                    None => answer.done(),
                }
                let _ = queued.send(Ok(state));
            }
        }
    };
    let unsure = move || update(upload, attempt, BigUploadState::Unsure);
    let answer = Answer::elsewhere_or(events.clone(), unsure);
    lanes.push(room.room_id(), command.thread, rest, answer, piece);
    match was_queued.await {
        Ok(ended) => ended,
        Err(_) if control.unsure() => Ok(None),
        // The session stopped before its turn came, or the room was left.
        Err(_) => Err(NOT_QUEUED.to_owned()),
    }
}

/// Why a file that was uploaded was not sent all the same.
const NOT_QUEUED: &str = "the message about it could not be queued";

/// Ends when something may go up for `room` at the `door`, whenever that is, or says that the user
/// has left it.
async fn may_go_on((door, room): (&Door, &Room)) -> Result<(), String> {
    door.opens(room)
        .await
        .map_err(|blocked| blocked.to_string())
}

/// Uploads what `io` gathered for a room; a session the server does not accept is renewed once
/// (where it can be: `refresh_access_token`) and the upload tried again.
async fn upload_renewing<I: Io>(
    io: &mut I,
    client: &Client,
    place: (&Door, &Room),
    content_type: &str,
    mut progress: impl FnMut(u64, u64),
) -> Result<OwnedMxcUri, String> {
    may_go_on(place).await?;
    match io.upload(client, content_type, &mut progress).await {
        Ok(uri) => return Ok(uri),
        Err(UploadError::Failed(why)) => return Err(why),
        Err(UploadError::Unauthorized) => {}
    }
    // (A page that has lost its place could not save the new tokens, and the old ones would be
    // used up.)
    may_go_on(place).await?;
    if let Err(err) = client.refresh_access_token().await {
        tracing::warn!(why = %logsafe::kind(&err), "could not renew the session for a big upload");
        return Err(SESSION_REFUSED.to_owned());
    }
    may_go_on(place).await?;
    match io.upload(client, content_type, &mut progress).await {
        Ok(uri) => Ok(uri),
        Err(UploadError::Failed(why)) => Err(why),
        Err(UploadError::Unauthorized) => Err(SESSION_REFUSED.to_owned()),
    }
}

/// Uploads a video's poster, the SDK's way (it is small), encrypted in an encrypted
/// room. `None` if it cannot be: the video goes without one.
async fn poster(
    client: &Client,
    encrypted: bool,
    small: &Thumbnail,
) -> Option<(MediaSource, Box<ThumbnailInfo>)> {
    let mime: mime::Mime = small.mime.parse().ok()?;
    let source = if encrypted {
        let mut reader = std::io::Cursor::new(&small.bytes);
        match client.upload_encrypted_file(&mut reader).await {
            Ok(file) => MediaSource::Encrypted(Box::new(file)),
            Err(err) => {
                tracing::warn!(why = %logsafe::kind(&err), "could not upload a video's poster");
                return None;
            }
        }
    } else {
        match client
            .media()
            .upload(&mime, small.bytes.clone(), None)
            .await
        {
            Ok(answer) => MediaSource::Plain(answer.content_uri),
            Err(err) => {
                tracing::warn!(why = %logsafe::kind(&err), "could not upload a video's poster");
                return None;
            }
        }
    };
    let mut info = ThumbnailInfo::new();
    info.width = Some(small.width.into());
    info.height = Some(small.height.into());
    info.mimetype = Some(small.mime.to_owned());
    info.size = UInt::new(small.bytes.len() as u64);
    Some((source, Box::new(info)))
}

/// The message about a big or spilled file of `size` bytes found at `source`, as the SDK
/// makes one for a file it sends (`make_media_type` in matrix-sdk 0.21.0, after MSC2530):
/// with a caption, the caption is its body and the name its file name; without, the name
/// is its body. Spilled pictures up to [`crate::files::BIG_FILE`] go out as `m.image`
/// (with dimensions and thumbnail when parsed, or without dimensions for formats such as
/// HEIC); pictures strictly larger than `BIG_FILE` go as `m.file` so clients do not auto-
/// decode them inline.
fn message_type(
    big: &BigFile,
    size: u64,
    source: MediaSource,
    caption: Option<TextMessageEventContent>,
    poster: Option<(MediaSource, Box<ThumbnailInfo>)>,
) -> MessageType {
    let (body, formatted, filename) = match caption {
        Some(TextMessageEventContent {
            body, formatted, ..
        }) => (body, formatted, Some(big.name.clone())),
        None => (big.name.clone(), None, None),
    };
    let size = UInt::new(size);
    let mimetype = Some(big.mime.clone());
    if big.is_image {
        let (thumbnail_source, thumbnail_info) = poster.unzip();
        let mut info = ImageInfo::new();
        info.mimetype = mimetype;
        info.size = size;
        if let Some(picture) = &big.picture {
            info.width = Some(picture.width.into());
            info.height = Some(picture.height.into());
            info.blurhash = crate::matrix::upload::blurhash_text(&picture.blurhash);
        }
        info.thumbnail_source = thumbnail_source;
        info.thumbnail_info = thumbnail_info;
        let mut content = ImageMessageEventContent::new(body, source);
        content.info = Some(Box::new(info));
        content.formatted = formatted;
        content.filename = filename;
        return MessageType::Image(content);
    }
    match big.mime.split('/').next() {
        Some("video") => {
            let (thumbnail_source, thumbnail_info) = poster.unzip();
            let mut info = VideoInfo::new();
            info.mimetype = mimetype;
            info.size = size;
            if let Some(video) = &big.video {
                info.width = Some(video.width.into());
                info.height = Some(video.height.into());
                info.duration = video.duration;
                info.blurhash = crate::matrix::upload::blurhash_text(&video.blurhash);
            }
            info.thumbnail_source = thumbnail_source;
            info.thumbnail_info = thumbnail_info;
            let mut content = VideoMessageEventContent::new(body, source);
            content.info = Some(Box::new(info));
            content.formatted = formatted;
            content.filename = filename;
            MessageType::Video(content)
        }
        Some("audio") => {
            let mut info = AudioInfo::new();
            info.mimetype = mimetype;
            info.size = size;
            let mut content = AudioMessageEventContent::new(body, source);
            content.info = Some(Box::new(info));
            content.formatted = formatted;
            content.filename = filename;
            MessageType::Audio(content)
        }
        Some(_) | None => {
            let mut info = FileInfo::new();
            info.mimetype = mimetype;
            info.size = size;
            let mut content = FileMessageEventContent::new(body, source);
            content.info = Some(Box::new(info));
            content.formatted = formatted;
            content.filename = filename;
            MessageType::File(content)
        }
    }
}

#[cfg(test)]
mod tests;
