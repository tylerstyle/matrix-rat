//! Sending a file for a client of the agent channel.
//!
//! It is made ready by the app's own code ([`super::super::upload`]): its size, its
//! small version and blurred preview, the server's limit. What the file is, its bytes
//! say, and not its name. It is sent like the texts here, without the send queue: the
//! caller wants to know now, and a file that could not be sent must not go out later.
//! Up to the event that names it nothing of it is seen in the room.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use matrix_sdk::Room;
use matrix_sdk::attachment::AttachmentConfig;
use matrix_sdk::room::reply::{EnforceThread, Reply};
use matrix_sdk::ruma::events::room::message::{AddMentions, TextMessageEventContent};
use matrix_sdk_ui::timeline::AttachmentSource;
use tokio::sync::OwnedSemaphorePermit;

use super::super::direct::{Door, PATIENCE};
use super::super::upload;
use super::sending::{answer, may_go};
use super::{number, single};
use crate::agent::filetype;
use crate::agent::retry::RetryKey;
use crate::picture_metadata::Metadata;
use crate::text::truncate;
use crate::upload::NotReady;

/// How long the server may take to accept a file and its message. `serve` gives up
/// before.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// A file on its way into a room, with what is said about it. All of it was checked by
/// the agent channel ([`crate::agent::proto::Upload`]).
pub struct FileToSend {
    pub name: String,
    pub bytes: Vec<u8>,
    /// What the caption begins with, or all that it says besides the file's name.
    pub signature: Option<String>,
    pub caption: Option<String>,
    pub reply_to: Option<String>,
    /// The client may send the same file again, and it is to be there once ([`number`]).
    pub key: Option<RetryKey>,
    /// The place it takes among the files under way: given back when the bytes are.
    pub place: OwnedSemaphorePermit,
}

/// Hand-written: what the file is called and what is said about it stay out of logs.
impl std::fmt::Debug for FileToSend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FileToSend({} bytes)", self.bytes.len())
    }
}

/// Sends `file` to `room` and waits for the server to accept it; the id of its event. A
/// picture goes without its metadata if `metadata` says so, or it does not go.
pub(super) async fn send(
    door: &Door,
    room: &Room,
    file: FileToSend,
    metadata: Metadata,
) -> Result<String> {
    let FileToSend {
        name,
        bytes,
        signature,
        caption,
        reply_to,
        key,
        place,
    } = file;
    // Before the server gets anything of the file.
    let reply = match reply_to {
        None => None,
        Some(id) => Some(Reply {
            event_id: single::in_room(room, &id).await?,
            enforce_thread: EnforceThread::Unthreaded,
            add_mentions: AddMentions::Yes,
        }),
    };
    let limit = upload::server_limit(&room.client()).await;
    // Reads all of the file and decodes a picture: on a thread that may. The place goes
    // along, as that thread goes on when nobody waits for it any more.
    let ready = tokio::task::spawn_blocking(move || {
        let kind = filetype::of(&bytes);
        (
            upload::ready_known(name, kind.mime, bytes, metadata, limit),
            place,
        )
    });
    let (ready, _place) = ready
        .await
        .map_err(|_| anyhow!("the file could not be made ready"))?;
    let (name, source, mime, config) = ready.map_err(|why| match why {
        NotReady::Reason(why) => anyhow!(why),
        NotReady::Metadata(name) => anyhow!(metadata_stays(&name)),
    })?;
    let AttachmentSource::Data { bytes, filename } = source else {
        bail!("the file could not be made ready");
    };
    let (caption, mentions) = said(&name, signature.as_deref(), caption.as_deref());
    let config = AttachmentConfig {
        info: config.info,
        thumbnail: config.thumbnail,
        caption,
        mentions,
        reply,
        // (At a second try the file is uploaded once more. The message is the first one, and
        // names the first upload.)
        txn_id: Some(number::of(room.room_id(), key.as_ref())),
        ..Default::default()
    };
    let send = room.send_attachment(filename, &mime, bytes, config);
    may_go(door.before_direct(room, PATIENCE).await)?;
    let sent = answer(
        door.send(UPLOAD_TIMEOUT, send.into_future()).await,
        "the file may or may not have been sent",
    )?
    .context("could not send the file")?;
    Ok(sent.event_id.to_string())
}

/// Why the picture `name` is not sent: what the user reads of the same
/// ([`crate::upload::picture_not_sent`]) says how to turn the setting off, which is not for
/// an agent to do; it hears what it can send instead.
fn metadata_stays(name: &str) -> String {
    format!(
        "{} was not sent: the user has pictures sent only without their metadata, and it could \
         not be removed from this one. A JPEG, PNG, WebP, GIF or BMP picture that is not damaged \
         can be sent",
        truncate(name, 60)
    )
}

/// What stands beside the file `name`, and who is mentioned in it: the caption with the
/// app's Markdown, as a text that is sent; without one the signature and the name, just
/// as they are.
fn said(
    name: &str,
    signature: Option<&str>,
    caption: Option<&str>,
) -> (
    Option<TextMessageEventContent>,
    Option<matrix_sdk::ruma::events::Mentions>,
) {
    match (caption, signature) {
        (Some(caption), _) => upload::caption_content(crate::format::message(caption)),
        (None, Some(signature)) => (
            Some(TextMessageEventContent::plain(format!("{signature}{name}"))),
            None,
        ),
        (None, None) => (None, None),
    }
}

#[cfg(test)]
mod tests;
