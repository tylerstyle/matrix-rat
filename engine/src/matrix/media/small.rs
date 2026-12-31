//! The small pictures that are known by their address alone: of rooms and people, and custom
//! emoji. They have turns of their own, so that the pictures of the chat do not wait for them.

use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::MxcUri;
use matrix_sdk::ruma::events::room::MediaSource;

use super::http::{Refused, Thumb};
#[cfg(not(target_family = "wasm"))]
use super::picture::spawn_blocking_holding_slot;
use super::source::{drawn, get};
use super::{FAILED, Media};
#[cfg(not(target_family = "wasm"))]
use crate::images::Decoded;
use crate::images::{self, AVATAR_PIXELS, EMOTE_PIXELS};
use crate::matrix::MatrixEvent;
use crate::rt;

/// For a picture of a room or person, or a custom emoji.
const SMALL_TIMEOUT: Duration = Duration::from_secs(20);

/// An avatar larger than this is not worth showing in two cells. Tighter on wasm32 (`1 MiB`,
/// `images M3`) to bound un-thumbnailed fallback avatar download memory.
const AVATAR_DOWNLOAD: u64 = if cfg!(target_family = "wasm") {
    1024 * 1024
} else {
    2 * 1024 * 1024
};

/// Nor is a custom emoji; its thumbnail is a few kB.
const EMOTE_DOWNLOAD: u64 = 1024 * 1024;

impl Media {
    /// Fetches the small square picture of a room or person; the outcome arrives as
    /// [`MatrixEvent::Avatar`] on native terminals, or [`MatrixEvent::AvatarBytes`] on
    /// the browser (header-checked compressed bytes decoded natively by the browser's
    /// `<img>` / `createImageBitmap`, never by Rust pixel decoders in wasm). `url` is its
    /// `mxc://` address.
    pub fn fetch_avatar(&self, url: String) {
        self.fetch_small(Small::Avatar, url);
    }

    /// Fetches a picture that is known by its address alone.
    fn fetch_small(&self, small: Small, url: String) {
        let (label, slots) = match small {
            Small::Avatar => ("media::avatar", &self.avatar_slots),
            Small::Emote => ("media::emote", &self.emote_slots),
        };
        let id = (format!("{label} {url}"), false);
        let (client, slots, of) = (self.client.clone(), slots.clone(), url.clone());
        let work = async move {
            let slot = slots.acquire_owned().await.map_err(|_| FAILED.to_owned())?;
            let loaded = rt::timeout(SMALL_TIMEOUT, load_small(&client, small, &of, slot)).await;
            loaded.unwrap_or_else(|_| Err(FAILED.to_owned()))
        };
        let event = move |loaded| small.event(url, loaded);
        self.once(label, id, event, Err(FAILED.to_owned()), work);
    }

    /// Fetches the picture of a custom emoji as a small thumbnail; the outcome arrives as
    /// [`MatrixEvent::EmotePicture`] on native terminals, or [`MatrixEvent::EmoteBytes`]
    /// on the browser (header-checked compressed bytes decoded natively by the browser's
    /// `<img>`, never by Rust pixel decoders in wasm). `url` is its `mxc://` address, from
    /// a message, reaction, or pack: anything else is refused without a request.
    pub fn fetch_emote(&self, url: String) {
        if !crate::matrix::is_valid_mxc(&url) {
            let _ = self.events.send(MatrixEvent::EmotePicture {
                url,
                result: Err(FAILED.to_owned()),
            });
            return;
        }
        self.fetch_small(Small::Emote, url);
    }
}

/// A small picture that is known by its address alone, and shown wherever that stands.
#[derive(Clone, Copy)]
enum Small {
    /// Of a room or a person: cut to a square.
    Avatar,
    /// A custom emoji: scaled rather than cut, so a wide one stays whole.
    Emote,
}

/// What is made of a small picture: natively its pixels.
#[cfg(not(target_family = "wasm"))]
type SmallPicture = Decoded;

/// In the browser its file, which the browser decodes itself, in an `<img>` or by
/// `createImageBitmap`: only its beginning was looked at here.
#[cfg(target_family = "wasm")]
type SmallPicture = BrowserSmall;

#[cfg(any(target_family = "wasm", test))]
struct BrowserSmall {
    bytes: Vec<u8>,
    mime: &'static str,
    original: (u32, u32),
}

impl Small {
    fn thumbnail(self) -> Thumb {
        match self {
            Self::Avatar => Thumb::crop(AVATAR_PIXELS),
            Self::Emote => Thumb::scale(EMOTE_PIXELS),
        }
    }

    /// The most bytes one may have, its thumbnail as well as its file.
    fn limit(self) -> u64 {
        match self {
            Self::Avatar => AVATAR_DOWNLOAD,
            Self::Emote => EMOTE_DOWNLOAD,
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn decode(self, bytes: &[u8], deadline: Option<std::time::Instant>) -> Result<Decoded, String> {
        match self {
            Self::Avatar => images::decode_avatar_within(bytes, deadline),
            Self::Emote => images::decode_within(bytes, EMOTE_PIXELS, deadline),
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn event(self, url: String, result: Result<SmallPicture, String>) -> MatrixEvent {
        match self {
            Self::Avatar => MatrixEvent::Avatar { url, result },
            Self::Emote => MatrixEvent::EmotePicture { url, result },
        }
    }

    #[cfg(target_family = "wasm")]
    fn event(self, url: String, result: Result<SmallPicture, String>) -> MatrixEvent {
        match (self, result) {
            (
                Self::Avatar,
                Ok(BrowserSmall {
                    bytes,
                    mime,
                    original,
                }),
            ) => MatrixEvent::AvatarBytes {
                url,
                bytes,
                mime,
                original,
            },
            (
                Self::Emote,
                Ok(BrowserSmall {
                    bytes,
                    mime,
                    original,
                }),
            ) => MatrixEvent::EmoteBytes {
                url,
                bytes,
                mime,
                original,
            },
            (Self::Avatar, Err(reason)) => MatrixEvent::Avatar {
                url,
                result: Err(reason),
            },
            (Self::Emote, Err(reason)) => MatrixEvent::EmotePicture {
                url,
                result: Err(reason),
            },
        }
    }
}

/// The bytes of a small picture: a thumbnail of the server's (which one is said with them), or
/// the file itself where the server has none.
async fn download_small(
    client: &Client,
    small: Small,
    source: &MediaSource,
) -> Result<(Vec<u8>, Option<Thumb>), String> {
    let thumbnail = Some(small.thumbnail());
    let (got, thumbnail) = match get(client, source, thumbnail, small.limit()).await {
        Err(Refused::Failed | Refused::Busy) => {
            (get(client, source, None, small.limit()).await, None)
        }
        // (A thumbnail over the limit means the file is too: no second try.)
        got => (got, thumbnail),
    };
    let bytes = got.map_err(|refused| refused.reason())?;
    Ok((bytes, thumbnail))
}

/// The source of a small picture, which nobody encrypts.
fn source_of(url: &str) -> MediaSource {
    MediaSource::Plain(<&MxcUri>::from(url).to_owned())
}

/// Keeps `slot` until it is decoded, also if nobody waits any more.
#[cfg(not(target_family = "wasm"))]
async fn load_small(
    client: &Client,
    small: Small,
    url: &str,
    slot: tokio::sync::OwnedSemaphorePermit,
) -> Result<SmallPicture, String> {
    let deadline = std::time::Instant::now().checked_add(SMALL_TIMEOUT);
    let source = source_of(url);
    let (bytes, thumbnail) = download_small(client, small, &source).await?;
    let decoded = spawn_blocking_holding_slot(slot, move || small.decode(&bytes, deadline))
        .await
        .map_err(|_| FAILED.to_owned())?;
    drawn(client, &source, thumbnail, decoded).await
}

#[cfg(target_family = "wasm")]
async fn load_small(
    client: &Client,
    small: Small,
    url: &str,
    _slot: tokio::sync::OwnedSemaphorePermit,
) -> Result<SmallPicture, String> {
    let source = source_of(url);
    let (bytes, thumbnail) = download_small(client, small, &source).await?;
    drawn(client, &source, thumbnail, checked_small(bytes)).await
}

/// Reads the beginning of a small picture and nothing more of it.
#[cfg(any(target_family = "wasm", test))]
fn checked_small(bytes: Vec<u8>) -> Result<BrowserSmall, String> {
    let header = images::check_browser_avatar_header(&bytes)?;
    Ok(BrowserSmall {
        bytes,
        mime: header.mime,
        original: header.oriented_dimensions,
    })
}

#[cfg(test)]
mod tests;
