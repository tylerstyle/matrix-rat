//! Files over the agent socket. One of the user's is fetched into a folder of theirs ([`fetch`]):
//! only of a message that is surely the user's, and there is no way to ask for less. One is given
//! to the room ([`give`]): whoever is told that nothing was sent can rely on it, and where that is
//! not known, it is said so ([`ClientError::Unsure`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

use super::{ClientError, Conn, DOWNLOAD, UNREADABLE, UPLOAD, WRITE, room_of};
use crate::agent::filetype;
use crate::agent::keep::{Folder, NotKept};
use crate::agent::proto::{self, Request, Standing, Trust, Upload};
use crate::agent::retry::RetryKey;
use crate::agent::take::Taken;

/// A file that was downloaded and saved.
#[derive(PartialEq, Eq, serde::Serialize)]
pub struct Saved {
    pub saved_path: PathBuf,
    /// What it is, by its bytes.
    pub mime: &'static str,
    pub bytes: usize,
    /// Of a picture, as it is shown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// What the sender calls it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Hand-written: where the user's files are, and what they are called, is private.
impl std::fmt::Debug for Saved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Saved")
            .field("mime", &self.mime)
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

/// Fetches the file of the message `event_id` of `room` and saves it in `folder`, if
/// the message is the word of one of `users`: end-to-end encrypted, from a device and
/// an identity that are verified. There is no way to ask for less than that here: a
/// file ends up on the user's disk. Returns the room's id as well.
pub async fn fetch(
    socket: &Path,
    room: &str,
    event_id: &str,
    users: &[String],
    folder: &Arc<Folder>,
) -> Result<(String, Saved), ClientError> {
    let got = async {
        let offer = Conn::open(socket).await?.offer(room, event_id).await?;
        // The judgement is about the very message whose file `serve` holds ready.
        match offer.message.standing_among(users, Trust::Verified) {
            Standing::Theirs => {}
            Standing::Doubted(why) => {
                return Err(ClientError::TurnedDown(format!(
                    "the message names the user as its sender but could not be taken as \
                     theirs ({}); its file was not fetched",
                    proto::clean_line(why, 64)
                )));
            }
            Standing::Other => {
                return Err(ClientError::TurnedDown(
                    "the message is not the user's; only files from the user are fetched"
                        .to_owned(),
                ));
            }
        }
        let (room_id, name) = (offer.room_id.clone(), offer.name.clone());
        Ok((room_id, name, offer.take().await?))
    };
    let (room_id, name, bytes) = tokio::time::timeout(DOWNLOAD, got)
        .await
        .map_err(|_| ClientError::Protocol("the download took too long"))??;
    let saved = save(folder.clone(), event_id.to_owned(), name, bytes).await?;
    Ok((room_id, saved))
}

/// Puts a file into the folder. When this is dropped before it is through (the call
/// was cancelled), nothing of the file stays.
async fn save(
    folder: Arc<Folder>,
    event_id: String,
    name: Option<String>,
    bytes: Vec<u8>,
) -> Result<Saved, ClientError> {
    struct Waiting(Arc<AtomicBool>);
    impl Drop for Waiting {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let waiting = Waiting(Arc::default());
    let unwanted = waiting.0.clone();
    // The disk is waited for on a thread of its own.
    let saved = tokio::task::spawn_blocking(move || {
        let kind = filetype::of(&bytes);
        let saved_path = folder.keep(&event_id, kind.ending, &bytes, &unwanted)?;
        let size = filetype::picture_size(&bytes);
        Ok(Saved {
            saved_path,
            mime: kind.mime,
            bytes: bytes.len(),
            width: size.map(|(width, _)| width),
            height: size.map(|(_, height)| height),
            name,
        })
    });
    saved
        .await
        .unwrap_or(Err(NotKept::Unwanted))
        .map_err(ClientError::NotKept)
}

/// What is said with a file that is sent.
#[derive(Clone, Copy, Default)]
pub struct With<'a> {
    /// The signature of the agent that sends it; `None`: nobody signs.
    pub signature: Option<&'a str>,
    /// With a signature it begins with that.
    pub caption: Option<&'a str>,
    /// The message of the room that the file answers.
    pub reply_to: Option<&'a str>,
    /// The same file may be sent again with the same key, and is there once.
    pub key: Option<&'a RetryKey>,
}

/// Hand-written: what is said is private.
impl std::fmt::Debug for With<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("With")
            .field("signature", &self.signature.is_some())
            .field("caption", &self.caption.is_some())
            .field("reply_to", &self.reply_to.is_some())
            .field("key", &self.key.is_some())
            .finish()
    }
}

/// Sends `file` to `room`: the room's id, and that of the event it became. Dropped
/// before it is through, the connection ends, and `serve` stops as well.
pub async fn give(
    socket: &Path,
    room: &str,
    with: With<'_>,
    file: Taken,
) -> Result<(String, String), ClientError> {
    // Whether `serve` has all of it: before that nothing can have been sent.
    let whole = AtomicBool::new(false);
    let given = async {
        let mut conn = Conn::open(socket).await?;
        let request = Request::Upload(Upload {
            room: room.to_owned(),
            name: file.name,
            bytes: file.bytes.len(),
            signature: with.signature.map(str::to_owned),
            caption: with.caption.map(str::to_owned),
            reply_to: with.reply_to.map(str::to_owned),
            key: with.key.cloned(),
        });
        let header = conn.ask(&request).await?;
        let room_id = room_of(&header)?;
        let wants = header.get("wants").and_then(Value::as_u64);
        if wants != Some(file.bytes.len() as u64) {
            return Err(ClientError::Protocol(UNREADABLE));
        }
        let wrote = proto::write_bytes(&mut conn.writer, &file.bytes, WRITE).await;
        if wrote.is_err() {
            // It may have said why before it closed.
            return Err(match conn.answer(Duration::from_secs(1)).await {
                Err(ClientError::Refused(refusal)) => ClientError::Refused(refusal),
                _ => ClientError::Protocol(
                    "matrix-rat serve closed the connection before it had all of the file; \
                     nothing was sent",
                ),
            });
        }
        whole.store(true, Ordering::Relaxed);
        let event_id = match conn.answer(UPLOAD).await {
            Ok(header) => header
                .get("event_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            Err(ClientError::Refused(refusal)) => return Err(ClientError::Refused(refusal)),
            Err(_) => None,
        };
        Ok((room_id, event_id.ok_or(ClientError::Unsure)?))
    };
    match tokio::time::timeout(UPLOAD, given).await {
        Ok(given) => given,
        Err(_) if whole.load(Ordering::Relaxed) => Err(ClientError::Unsure),
        Err(_) => Err(ClientError::Protocol(
            "sending the file took too long; nothing was sent",
        )),
    }
}

#[cfg(test)]
mod tests;
