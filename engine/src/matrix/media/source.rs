//! A file by its `mxc://` address, wherever it is: in the SDK's store, or on the homeserver at
//! the address that wants our access token or at the older one. What comes from the server is
//! decrypted, and small ones are kept in the store, encrypted ones under a name of our own.

use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::encryption::MediaEncryptionInfo;
use matrix_sdk::media::{MediaFormat, MediaRequestParameters, MediaThumbnailSettings};
use matrix_sdk::ruma::api::client::media::get_content_thumbnail::v3::Method;
use matrix_sdk::ruma::events::room::MediaSource;
use matrix_sdk::ruma::{MxcUri, UInt};
use matrix_sdk_base::media::store::IgnoreMediaRetentionPolicy;
use url::Url;

use super::decrypt::decrypt_media;
use super::http::{Refused, Thumb, bounded_get_idle, media_url, open_get};
use super::{IDLE, pieces};
use crate::files::{Content, HeldDownload};
use crate::matrix::media::pieces::Checked;

/// Server name `matrix-sdk`'s send queue uses for locally cached media before upload
/// (`matrix_sdk::media::LOCAL_MXC_SERVER_NAME`, which is private).
const LOCAL_SEND_QUEUE_SERVER: &str = "send-queue.localhost";

/// Reserved synthetic server name for verified encrypted media entries cached in the SDK
/// media store under a SHA-256 digest of `(url, ciphertext_sha256, key, iv)`. Refused as
/// an incoming network `mxc://` server name (RFC 2606 `.invalid` TLD).
const VERIFIED_MEDIA_CACHE_SERVER: &str = "verified-media.invalid";

/// Whether `uri` is a send-queue local echo URI (`mxc://send-queue.localhost/...`) that
/// exists only in the local media store under [`MediaFormat::File`].
fn is_local_send_queue_uri(uri: &MxcUri) -> bool {
    uri.server_name()
        .is_ok_and(|server| server == LOCAL_SEND_QUEUE_SERVER)
}

/// Whether `uri` uses the reserved synthetic server name [`VERIFIED_MEDIA_CACHE_SERVER`].
pub(super) fn is_verified_media_cache_uri(uri: &MxcUri) -> bool {
    uri.server_name().is_ok_and(|server| {
        server
            .host()
            .eq_ignore_ascii_case(VERIFIED_MEDIA_CACHE_SERVER)
    })
}

/// Derives a synthetic cache key bound to an encrypted file's address, ciphertext SHA-256
/// digest, AES key, and IV (each length-prefixed, hashed with SHA-256). Only the one-way
/// digest enters the synthetic URI; key and IV never appear in keys or logs.
fn verified_media_cache_request(
    file: &matrix_sdk::ruma::events::room::EncryptedFile,
) -> Option<MediaRequestParameters> {
    use std::fmt::Write as _;

    use matrix_sdk::ruma::events::room::{EncryptedFileHashAlgorithm, EncryptedFileInfo};
    use sha2::{Digest, Sha256};

    let EncryptedFileInfo::V2(v2) = &file.info else {
        return None;
    };
    let sha256 = file
        .hashes
        .get(&EncryptedFileHashAlgorithm::Sha256)?
        .as_bytes();
    let mut hasher = Sha256::new();
    let update = |h: &mut Sha256, part: &[u8]| {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part);
    };
    update(&mut hasher, b"matrix-rat-verified-media-v2");
    update(&mut hasher, file.url.as_str().as_bytes());
    update(&mut hasher, sha256);
    update(&mut hasher, v2.k.as_bytes());
    update(&mut hasher, v2.iv.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    let uri =
        matrix_sdk::ruma::OwnedMxcUri::from(format!("mxc://{VERIFIED_MEDIA_CACHE_SERVER}/{hex}"));
    Some(MediaRequestParameters {
        source: MediaSource::Plain(uri),
        format: MediaFormat::File,
    })
}

/// Fetches a file (or, for an unencrypted one, a thumbnail of `thumbnail` pixels) of
/// at most `limit` bytes. The SDK's own download reads a body of any size into memory
/// and into its cache before we get to see it, so the transfer is done here; only
/// what passed the limit is put into the SDK's cache afterwards.
pub(super) async fn get(
    client: &Client,
    source: &MediaSource,
    thumbnail: Option<Thumb>,
    limit: u64,
) -> Result<Vec<u8>, Refused> {
    get_with_cache_hint(client, source, thumbnail, limit, None, true).await
}

#[cfg(test)]
async fn get_with_cache(
    client: &Client,
    source: &MediaSource,
    thumbnail: Option<Thumb>,
    limit: u64,
    cache: bool,
) -> Result<Vec<u8>, Refused> {
    get_with_cache_hint(client, source, thumbnail, limit, None, cache).await
}

/// Like [`get`], letting callers pass an optional declared-size hint (for pre-reservation
/// when `Content-Length` is missing) and opt out of cloning downloaded bytes into the SDK
/// media store (used for large browser videos/saves/forwards; existing store entries such
/// as local send-queue echoes are still read first).
pub(super) async fn get_with_cache_hint(
    client: &Client,
    source: &MediaSource,
    thumbnail: Option<Thumb>,
    limit: u64,
    size_hint: Option<u64>,
    cache: bool,
) -> Result<Vec<u8>, Refused> {
    get_within(client, source, thumbnail, limit, size_hint, cache, IDLE).await
}

/// The `mxc://` address of `source`.
pub(super) fn address(source: &MediaSource) -> &MxcUri {
    match source {
        MediaSource::Plain(uri) => uri,
        MediaSource::Encrypted(file) => &file.url,
    }
}

/// What `ask` gets at the address of `uri` (or of its thumbnail) on the homeserver: at the one
/// that wants our access token, and where the server does not know that (`None`), as an older
/// one does not, at the one that needs none. `ask` is given the address and whether it wants the
/// token.
pub(super) async fn at_either_address<T, F>(
    client: &Client,
    uri: &MxcUri,
    thumbnail: Option<Thumb>,
    ask: impl Fn(Url, bool) -> F,
) -> Result<T, Refused>
where
    F: Future<Output = Result<Option<T>, Refused>>,
{
    for authenticated in [true, false] {
        let url = media_url(client, uri, thumbnail, authenticated)?;
        if let Some(got) = ask(url, authenticated).await? {
            return Ok(got);
        }
    }
    Err(Refused::Failed)
}

/// What the SDK's store has of `source` (of at most `limit` bytes), if anything, and the
/// name it is kept there by. Refused where it is not to be asked for on the server either.
pub(super) async fn from_store(
    client: &Client,
    source: &MediaSource,
    thumbnail: Option<Thumb>,
    limit: u64,
) -> Result<(Option<Vec<u8>>, Option<MediaRequestParameters>), Refused> {
    let uri = address(source);
    if is_verified_media_cache_uri(uri) {
        return Err(Refused::Failed);
    }
    let local = is_local_send_queue_uri(uri);
    // The SDK media store keys raw entries only by `(mxc_uri, MediaFormat)`. Remote
    // encrypted sources use a synthetic key bound to `(url, ciphertext_sha256, key, iv)`
    // populated only after decryption and SHA-256 verification succeed; local send-queue
    // echoes exist only in the store under their `send-queue.localhost` URI.
    let cache_request = if local {
        Some(MediaRequestParameters {
            source: source.clone(),
            format: MediaFormat::File,
        })
    } else {
        match source {
            MediaSource::Plain(_) => Some(MediaRequestParameters {
                source: source.clone(),
                format: match thumbnail {
                    Some(thumb) => MediaFormat::Thumbnail(MediaThumbnailSettings::with_method(
                        if thumb.crop {
                            Method::Crop
                        } else {
                            Method::Scale
                        },
                        UInt::from(thumb.width),
                        UInt::from(thumb.height),
                    )),
                    None => MediaFormat::File,
                },
            }),
            MediaSource::Encrypted(file) => verified_media_cache_request(file),
        }
    };
    if let Some(request) = &cache_request
        && let Ok(store) = client.media_store().lock().await
        && let Ok(Some(bytes)) = store.get_media_content(request).await
    {
        return if bytes.len() as u64 > limit {
            Err(Refused::TooLarge(Some(bytes.len() as u64)))
        } else {
            Ok((Some(bytes), cache_request))
        };
    }
    if local {
        // Local send-queue media cannot exist on the homeserver; never send HTTP
        // requests for `send-queue.localhost`.
        return Err(Refused::Failed);
    }
    Ok((None, cache_request))
}

/// [`get_with_cache_hint`], given up after `idle` without progress.
pub(super) async fn get_within(
    client: &Client,
    source: &MediaSource,
    thumbnail: Option<Thumb>,
    limit: u64,
    size_hint: Option<u64>,
    cache: bool,
    idle: Duration,
) -> Result<Vec<u8>, Refused> {
    let (kept, cache_request) = from_store(client, source, thumbnail, limit).await?;
    if let Some(bytes) = kept {
        return Ok(bytes);
    }
    let download =
        |url, authenticated| bounded_get_idle(client, url, authenticated, limit, size_hint, idle);
    let bytes = at_either_address(client, address(source), thumbnail, download).await?;
    let bytes = match source {
        MediaSource::Plain(_) => bytes,
        // As large as the encrypted file; the hash is checked at the end.
        MediaSource::Encrypted(file) => {
            let info = MediaEncryptionInfo::from((**file).clone());
            decrypt_media(bytes, info).await?
        }
    };
    if cache
        && cacheable(bytes.len())
        && let Some(request) = &cache_request
        && let Ok(store) = client.media_store().lock().await
    {
        let _ = store
            .add_media_content(request, bytes.clone(), IgnoreMediaRetentionPolicy::No)
            .await;
    }
    Ok(bytes)
}

/// What [`get_outside`] got.
pub(super) enum Downloaded {
    /// The SDK's store had it: a small file, or the echo of one being sent.
    Kept(Vec<u8>),
    /// It came from the server.
    Checked(Checked),
}

impl Downloaded {
    pub(super) fn size(&self) -> u64 {
        match self {
            Self::Kept(bytes) => bytes.len() as u64,
            Self::Checked(checked) => checked.size(),
        }
    }

    /// Its first bytes: as many as [`get_outside`] was asked for, or all there are.
    pub(super) fn first(&self) -> &[u8] {
        match self {
            Self::Kept(bytes) => bytes,
            Self::Checked(checked) => checked.first(),
        }
    }
}

impl From<Downloaded> for Content {
    fn from(downloaded: Downloaded) -> Self {
        match downloaded {
            Downloaded::Kept(bytes) => Self::Bytes(bytes),
            Downloaded::Checked(checked) => Self::Held(HeldDownload::new(checked)),
        }
    }
}

/// Fetches a file of at most `limit` bytes for the browser's downloads or its player, as
/// [`get`] does, but not into the app's memory: it goes through it in pieces, which wait
/// outside until all came and the check sum of an encrypted one fitted
/// ([`pieces::pass`]). What the SDK's store has is taken from there; nothing is added to
/// it. Given up after `idle` without progress. `first`: how many of its first bytes the
/// caller goes by.
pub(super) async fn get_outside(
    client: &Client,
    source: &MediaSource,
    limit: u64,
    idle: Duration,
    first: usize,
) -> Result<Downloaded, Refused> {
    if let (Some(bytes), _) = from_store(client, source, None, limit).await? {
        return Ok(Downloaded::Kept(bytes));
    }
    let open = |url, authenticated| open_get(client, url, authenticated, limit, idle);
    let answer = at_either_address(client, address(source), None, open).await?;
    #[cfg(target_family = "wasm")]
    let (incoming, outside) = (pieces::Answered::new(answer), pieces::Blobs::new());
    #[cfg(not(target_family = "wasm"))]
    let (incoming, outside) = (answer, pieces::Memory::default());
    let key = match source {
        MediaSource::Plain(_) => None,
        MediaSource::Encrypted(file) => Some(MediaEncryptionInfo::from((**file).clone())),
    };
    pieces::pass(incoming, outside, key, limit, idle, first)
        .await
        .map(Downloaded::Checked)
}

/// The file of an encrypted message, for the agent channel: at most `limit` bytes,
/// fetched from the server, decrypted, and checked against the hash that the message
/// carries. The SDK's cache is neither asked nor filled: it goes by the file's address,
/// and what lies there may have come from another message that names the same one.
#[cfg(not(target_family = "wasm"))]
pub(in crate::matrix) async fn fetch_encrypted(
    client: &Client,
    file: &matrix_sdk::ruma::events::room::EncryptedFile,
    limit: u64,
) -> Result<Vec<u8>, Refused> {
    if is_local_send_queue_uri(&file.url) || is_verified_media_cache_uri(&file.url) {
        return Err(Refused::Failed);
    }
    let download =
        |url, authenticated| bounded_get_idle(client, url, authenticated, limit, None, IDLE);
    let bytes = at_either_address(client, &file.url, None, download).await?;
    decrypt_media(bytes, MediaEncryptionInfo::from(file.clone())).await
}

/// Whether a download of `len` bytes goes into the SDK's cache. In the browser not when
/// it is large: its store keeps nothing that large (`matrix::media_store`), and the copy
/// made for it would only take the page's memory.
#[cfg(target_family = "wasm")]
fn cacheable(len: usize) -> bool {
    len <= crate::matrix::media_store::SMALL
}

/// Native `SqliteMediaStore`'s default retention policy drops files above 20 MiB; skip
/// cloning larger downloads before `add_media_content` so large videos/files are not
/// duplicated in RAM only to be rejected by the store.
#[cfg(not(target_family = "wasm"))]
const NATIVE_CACHE_MAX_BYTES: usize = 20 * 1024 * 1024;

#[cfg(not(target_family = "wasm"))]
fn cacheable(len: usize) -> bool {
    len <= NATIVE_CACHE_MAX_BYTES
}

#[cfg(test)]
mod tests;
