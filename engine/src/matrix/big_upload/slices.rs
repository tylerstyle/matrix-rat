//! A big file is read slice by slice, encrypted as it comes in an encrypted room, and gathered
//! outside the app's memory ([`Io`]). A picture is cleaned of its metadata on the way, and a
//! video's size and length are read from it.

use std::io::Read;
#[cfg(not(target_family = "wasm"))]
use std::sync::Arc;

use matrix_sdk::Client;
use matrix_sdk::encryption::MediaEncryptionInfo;
use matrix_sdk::ruma::OwnedMxcUri;
use matrix_sdk_base::crypto::AttachmentEncryptor;

#[cfg(target_family = "wasm")]
use super::browser;
use crate::files::PickedFile;
#[cfg(not(target_family = "wasm"))]
use crate::logsafe;
use crate::movie::{self, Movie};
use crate::picture_metadata::{self, Metadata, What};
use crate::upload::{self, BigFile};

/// How much of a file is read, encrypted and gathered at a time: a few megabytes. AES
/// runs at some tens of megabytes a second in the browser (no help from the processor
/// there), so a slice holds the page's thread for tens of milliseconds at most.
pub(super) const SLICE: usize = 2 * 1024 * 1024;

/// The most of a video's `moov` box that is read to learn its size and length: a
/// phone's is well under a megabyte for an hour of video.
const MAX_MOOV: u64 = 8 << 20;

/// What a big upload needs of the place it runs: the file, read slice by slice; a
/// place outside the app's memory where what goes out is gathered, in order; and the
/// upload of that.
pub(super) trait Io {
    /// `len` bytes of the file from `at`, into `into` (in place of what it held): all of
    /// them, or why not.
    async fn read(&mut self, at: u64, len: usize, into: &mut Vec<u8>) -> Result<(), String>;
    /// Adds `bytes` to what goes out.
    fn keep(&mut self, bytes: &[u8]) -> Result<(), String>;
    /// Adds the file from `at` to its end, as it is, to what goes out (an unencrypted
    /// room: nothing of it is read).
    fn keep_rest(&mut self, at: u64) -> Result<(), String>;
    /// Uploads what was gathered, as `content_type`; `progress` is told the bytes sent
    /// so far and in all as they go.
    async fn upload(
        &mut self,
        client: &Client,
        content_type: &str,
        progress: impl FnMut(u64, u64),
    ) -> Result<OwnedMxcUri, UploadError>;
}

/// Why an upload did not work.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum UploadError {
    /// The server did not take the session's token (401): a renewed one may do. Only
    /// the browser's own upload sees one: natively the SDK uploads, and renews itself.
    #[cfg_attr(
        not(any(target_family = "wasm", test)),
        expect(dead_code, reason = "only the browser's upload reads a 401")
    )]
    Unauthorized,
    /// Anything else: why, in a few words for the user.
    Failed(String),
}

#[cfg(target_family = "wasm")]
pub(super) type PlatformIo = browser::BrowserIo;

#[cfg(not(target_family = "wasm"))]
pub(super) type PlatformIo = MemoryIo;

/// What was gathered of a big file, ready to go.
pub(super) struct Gathered {
    pub(super) big: BigFile,
    /// The file's size, a picture's once it is cleaned: what goes out is as long (AES-CTR
    /// adds nothing).
    pub(super) size: u64,
    /// The key and the hash of what goes out, in an encrypted room.
    pub(super) keys: Option<MediaEncryptionInfo>,
}

/// Reads the file in slices and gathers what goes out: in an encrypted room each slice
/// encrypted as it comes; in another the file as it is (its first slice rewritten when
/// it is a QuickTime video that goes as an MP4). What its message says is found on the
/// way: the type from the first slice, a video's size and length from its boxes.
///
/// With [`Metadata::Remove`] a picture is read whole, once and into one buffer, and
/// cleaned there before anything is made of it or gathered: it takes no more memory than a
/// picture that did not wait as a picked file, as one larger than
/// [`crate::files::BIG_FILE`] is refused, like one that cannot be cleaned.
pub(super) async fn gather<I: Io>(
    io: &mut I,
    file: &PickedFile,
    metadata: Metadata,
    encrypted: bool,
) -> Result<Gathered, String> {
    let mut size = file.size();
    let name = upload::bytes_name(file.name());
    let unreadable = format!("{name} could not be read (was it changed or moved?)");
    let mut slice = Vec::with_capacity(SLICE.min(usize::try_from(size).unwrap_or(SLICE)));
    io.read(0, slice_len(0, size), &mut slice)
        .await
        .map_err(|_| unreadable.clone())?;
    let what = match metadata {
        Metadata::Keep => What::Other,
        Metadata::Remove => picture_metadata::what(&name, Some(file.mime()), &slice),
    };
    let cleaned = match what {
        What::Other => false,
        What::Uncleanable => return Err(upload::picture_stays(upload::METADATA_STAYS)),
        What::Cleanable(_) if size > crate::files::BIG_FILE => {
            return Err(upload::picture_stays(&upload::too_large_to_clean()));
        }
        What::Cleanable(_) => {
            slice.reserve_exact(
                usize::try_from(size)
                    .unwrap_or(0)
                    .saturating_sub(slice.len()),
            );
            let mut next = Vec::new();
            while (slice.len() as u64) < size {
                let at = slice.len() as u64;
                io.read(at, slice_len(at, size), &mut next)
                    .await
                    .map_err(|_| unreadable.clone())?;
                slice.extend_from_slice(&next);
            }
            slice = picture_metadata::clean(&name, Some(file.mime()), slice).map_err(
                |picture_metadata::CannotClean| upload::picture_stays(upload::METADATA_STAYS),
            )?;
            size = slice.len() as u64;
            true
        }
    };
    let mime = upload::big_file_type(&name, file.mime(), &slice);
    let movie = if mime.starts_with("video/") {
        read_movie(io, &slice, size).await
    } else {
        None
    };
    let big = upload::big_file(
        name,
        mime,
        size,
        &mut slice,
        movie,
        file.video(),
        file.small(),
    );
    if !encrypted {
        if cleaned {
            io.keep(&slice)?;
        } else if big.rewritten {
            io.keep(&slice)?;
            io.keep_rest(slice.len() as u64)?;
        } else {
            io.keep_rest(0)?;
        }
        return Ok(Gathered {
            big,
            size,
            keys: None,
        });
    }
    let mut encryptor = SliceEncryptor::new();
    let mut at = 0;
    loop {
        // One slice, or all of a cleaned picture: a slice of it at a time then.
        for part in slice.chunks_mut(SLICE) {
            encryptor.encrypt(part).map_err(|_| unreadable.clone())?;
            io.keep(part)?;
        }
        at += slice.len() as u64;
        if at >= size {
            break;
        }
        io.read(at, slice_len(at, size), &mut slice)
            .await
            .map_err(|_| unreadable.clone())?;
    }
    Ok(Gathered {
        big,
        size,
        keys: Some(encryptor.finish()),
    })
}

/// How long the slice from `at` of a file of `size` bytes is.
fn slice_len(at: u64, size: u64) -> usize {
    usize::try_from(size.saturating_sub(at)).map_or(SLICE, |rest| rest.min(SLICE))
}

/// A video's boxes, read from the file a few bytes at a time as [`Movie::read_from`]
/// reads them from a disk: its `ftyp` (which comes first, in `head`), then box after
/// box until `moov`, which is read whole unless it is larger than [`MAX_MOOV`]. `None`
/// as there.
async fn read_movie<I: Io>(io: &mut I, head: &[u8], size: u64) -> Option<Movie> {
    let (kind, header, length) = movie::header(head, size)?;
    if kind != *b"ftyp" || length > movie::MAX_FTYP {
        return None;
    }
    let ftyp = head.get(usize::try_from(header).ok()?..usize::try_from(length).ok()?)?;
    let mut at = length;
    let mut buffer = Vec::new();
    for _ in 0..movie::MAX_BOXES {
        let rest = size.checked_sub(at)?;
        io.read(at, usize::try_from(rest.min(16)).ok()?, &mut buffer)
            .await
            .ok()?;
        let (kind, header, length) = movie::header(&buffer, rest)?;
        if kind == *b"moov" {
            let body = length - header;
            if body > MAX_MOOV {
                return None;
            }
            io.read(at + header, usize::try_from(body).ok()?, &mut buffer)
                .await
                .ok()?;
            return Movie::from_boxes(ftyp, &buffer);
        }
        at += length;
    }
    None
}

/// AES-CTR over a file's slices, one after another, with the SHA-256 of what comes
/// out: the SDK's [`AttachmentEncryptor`], which encrypts what it reads from a reader.
/// A slice is already where it goes; the reader ([`InPlace`]) only says so, and the
/// encryptor encrypts it there: no copy is made, and nothing waits for a reader.
struct SliceEncryptor(AttachmentEncryptor<'static, InPlace>);

/// A reader that has read what its buffer holds already: all of it.
struct InPlace;

impl Read for InPlace {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        Ok(buf.len())
    }
}

impl SliceEncryptor {
    fn new() -> Self {
        // The encryptor borrows its reader for as long as it lives. This one holds
        // nothing: a box of it takes no memory, and is leaked for nothing.
        Self(AttachmentEncryptor::new(Box::leak(Box::new(InPlace))))
    }

    /// Encrypts `slice` in place: the next part of the file.
    fn encrypt(&mut self, slice: &mut [u8]) -> std::io::Result<()> {
        self.0.read_exact(slice)
    }

    /// The key, and the hash of all that came out.
    fn finish(self) -> MediaEncryptionInfo {
        self.0.finish()
    }
}

/// Natively a big file's bytes are in memory (only tests make one), and the SDK uploads
/// them: what the browser does with its own file, its `Blob` and XMLHttpRequest
/// (`browser::BrowserIo`), done the plain way.
#[cfg(not(target_family = "wasm"))]
pub(super) struct MemoryIo {
    file: Arc<[u8]>,
    out: Vec<u8>,
}

#[cfg(not(target_family = "wasm"))]
impl MemoryIo {
    pub(super) fn new(file: &PickedFile) -> Result<Self, String> {
        Ok(Self {
            file: Arc::clone(file.bytes()),
            out: Vec::new(),
        })
    }
}

#[cfg(not(target_family = "wasm"))]
impl Io for MemoryIo {
    async fn read(&mut self, at: u64, len: usize, into: &mut Vec<u8>) -> Result<(), String> {
        let at = usize::try_from(at).map_err(|_| "past its end".to_owned())?;
        let bytes = at
            .checked_add(len)
            .and_then(|end| self.file.get(at..end))
            .ok_or_else(|| "past its end".to_owned())?;
        into.clear();
        into.extend_from_slice(bytes);
        Ok(())
    }

    fn keep(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.out.extend_from_slice(bytes);
        Ok(())
    }

    fn keep_rest(&mut self, at: u64) -> Result<(), String> {
        let rest = usize::try_from(at)
            .ok()
            .and_then(|at| self.file.get(at..))
            .ok_or_else(|| "past its end".to_owned())?;
        self.out.extend_from_slice(rest);
        Ok(())
    }

    async fn upload(
        &mut self,
        client: &Client,
        content_type: &str,
        mut progress: impl FnMut(u64, u64),
    ) -> Result<OwnedMxcUri, UploadError> {
        let mime: mime::Mime = content_type
            .parse()
            .map_err(|_| UploadError::Failed("its type cannot be sent".to_owned()))?;
        let total = self.out.len() as u64;
        progress(0, total);
        // The SDK renews the session itself here.
        let answer = client
            .media()
            .upload(&mime, self.out.clone(), None)
            .await
            .map_err(|err| {
                tracing::warn!(why = %logsafe::kind(&err), "could not upload a big file");
                UploadError::Failed(crate::matrix::upload::failure_reason(&err))
            })?;
        progress(total, total);
        Ok(answer.content_uri)
    }
}

#[cfg(test)]
mod tests;
