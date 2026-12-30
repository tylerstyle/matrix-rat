//! A file is made ready to be sent: its type and what goes with it, and a picture's metadata is taken out
//! where the user wants that. A large file is not read as a whole: its first bytes have to do.

use super::bytes_name;
use super::disk::{prepare, prepare_as};
#[cfg(not(target_family = "wasm"))]
use super::disk::{prepare_as_with_progress, prepare_with_progress};
use super::file_type::mime_type;
use super::picture::{Picture, fits_the_box, picture, validated_blurhash, validated_thumbnail};
use super::refused::{NotReady, too_large};
use super::video::{Video, as_mp4, video_details};
use crate::files::{BrowserThumbnail, Source, VideoMeta};
use crate::movie::Movie;
use crate::picture_metadata::{self, Metadata};

/// A file read into memory, with what the message about it will say.
pub struct Prepared {
    pub name: String,
    pub bytes: Vec<u8>,
    pub mime: String,
    pub picture: Option<Picture>,
    pub video: Option<Video>,
}

/// [`prepare`] for a file given as its bytes, called `name` (as shown: see
/// [`bytes_name`]); `hint` is the type it was given with, if any. Within `limit`, as
/// a file read from disk. A picture's small version is `small` when the browser made
/// one; natively one is made here, slow for a large picture (decoding): not for the
/// worker's loop natively. In the browser no picture is decoded here ([`DECODE_HERE`]).
pub fn prepare_bytes(
    name: String,
    hint: &str,
    data: &[u8],
    video: Option<&VideoMeta>,
    small: Option<&BrowserThumbnail>,
    metadata: Metadata,
    limit: Option<u64>,
) -> Result<Prepared, NotReady> {
    if let Some(reason) = too_large(&name, data.len() as u64, limit) {
        return Err(reason.into());
    }
    let small = Small::for_bytes(small, DECODE_HERE);
    prepared(name, data.to_vec(), Some(hint), video, small, metadata)
}

/// [`prepare_bytes`] for a file whose type is known from its bytes (`mime`): its name
/// does not make it anything else. For the files of programs (`matrix-rat serve`).
#[cfg(not(target_family = "wasm"))]
pub fn prepare_known(
    name: String,
    mime: &str,
    data: Vec<u8>,
    metadata: Metadata,
    limit: Option<u64>,
) -> Result<Prepared, NotReady> {
    if let Some(reason) = too_large(&name, data.len() as u64, limit) {
        return Err(reason.into());
    }
    let kind = Kind::Known(mime);
    prepared_as(name, data, kind, None, Small::Decode, metadata)
}

/// Whether a picture given as its bytes is decoded here for its small version. Natively
/// yes, on a blocking thread. In the browser never: a phone's 48 MP photo would take
/// some 150 MB of wasm memory to decode and as much again to turn upright, in a memory
/// that never shrinks (an iPhone reloads the page). The browser makes the small version
/// itself, outside that memory ([`small_version_box`](super::small_version_box)); without one, the picture goes
/// with its size only.
const DECODE_HERE: bool = !cfg!(target_family = "wasm");

/// How the type of a file is found.
#[derive(Clone, Copy)]
enum Kind<'a> {
    /// A picture by its content, else by its name, then by the type it was given with
    /// (`hint`), then by whether it looks like text.
    Told { hint: Option<&'a str> },
    /// It is known, and it is this.
    #[cfg_attr(
        target_family = "wasm",
        expect(dead_code, reason = "only `serve` knows it, which the browser has not")
    )]
    Known(&'a str),
}

/// Where a picture's small version comes from.
#[derive(Clone, Copy, Debug)]
pub(super) enum Small<'a> {
    /// Made here, by decoding the picture.
    Decode,
    /// What the browser made, if anything: checked, never decoded.
    Given(Option<&'a BrowserThumbnail>),
}

impl<'a> Small<'a> {
    /// For a file given as its bytes, with what the browser made (`given`), where
    /// pictures are decoded for their small version (`decode_here`) or not.
    fn for_bytes(given: Option<&'a BrowserThumbnail>, decode_here: bool) -> Self {
        match given {
            Some(given) => Self::Given(Some(given)),
            None if decode_here => Self::Decode,
            None => Self::Given(None),
        }
    }
}

/// [`prepare`] or [`prepare_bytes`], whichever `source` needs: under the name the file
/// is shown with.
pub fn prepare_source(
    source: &Source,
    metadata: Metadata,
    limit: Option<u64>,
) -> Result<Prepared, NotReady> {
    match source {
        Source::Path(path) => prepare(path, metadata, limit),
        Source::Bytes {
            name,
            mime,
            data,
            video,
            small,
        } => prepare_bytes(
            bytes_name(name),
            mime,
            data,
            video.as_ref(),
            small.as_ref(),
            metadata,
            limit,
        ),
        Source::Picked(file) => Err(sent_in_slices(&bytes_name(file.name())).into()),
    }
}

/// [`prepare_source`] with open/chunk-read/decode progress callbacks for disk paths, each
/// answering whether to go on.
#[cfg(not(target_family = "wasm"))]
pub fn prepare_source_with_progress(
    source: &Source,
    metadata: Metadata,
    limit: Option<u64>,
    on_opened: impl FnMut() -> bool,
    on_progress: impl FnMut(usize) -> bool,
    on_decoding: impl FnMut() -> bool,
) -> Result<Prepared, NotReady> {
    match source {
        Source::Path(path) => {
            prepare_with_progress(path, metadata, limit, on_opened, on_progress, on_decoding)
        }
        Source::Bytes { .. } | Source::Picked(_) => prepare_source(source, metadata, limit),
    }
}

/// [`prepare_source_as`] with open/chunk-read/decode progress callbacks for disk paths,
/// each answering whether to go on.
#[cfg(not(target_family = "wasm"))]
pub fn prepare_source_as_with_progress(
    source: &Source,
    name: String,
    metadata: Metadata,
    limit: Option<u64>,
    on_opened: impl FnMut() -> bool,
    on_progress: impl FnMut(usize) -> bool,
    on_decoding: impl FnMut() -> bool,
) -> Result<Prepared, NotReady> {
    match source {
        Source::Path(path) => prepare_as_with_progress(
            path,
            name,
            metadata,
            limit,
            on_opened,
            on_progress,
            on_decoding,
        ),
        Source::Bytes { .. } | Source::Picked(_) => {
            prepare_source_as(source, name, metadata, limit)
        }
    }
}

/// Why a big file is not read whole: it goes its own way (`matrix::big_upload`), never
/// this one. Only said if something sent one here all the same.
fn sent_in_slices(name: &str) -> String {
    format!("{name} is too large to be read at once")
}

/// Why a big file the browser holds ([`crate::files::PickedFile`]) is no avatar: no
/// picture is that large, and it is never read whole.
pub fn too_large_for_a_picture(file: &crate::files::PickedFile) -> String {
    format!("{} is too large for a picture", bytes_name(file.name()))
}

/// [`prepare_source`] for a file that is called `name` whatever it was given as.
pub fn prepare_source_as(
    source: &Source,
    name: String,
    metadata: Metadata,
    limit: Option<u64>,
) -> Result<Prepared, NotReady> {
    match source {
        Source::Path(path) => prepare_as(path, name, metadata, limit),
        Source::Bytes {
            mime,
            data,
            video,
            small,
            ..
        } => prepare_bytes(
            name,
            mime,
            data,
            video.as_ref(),
            small.as_ref(),
            metadata,
            limit,
        ),
        Source::Picked(_) => Err(sent_in_slices(&name).into()),
    }
}

/// A file's bytes, read, with what the message about it will say: its type (for a
/// picture this app can read, by its content; else by its name, then by `hint`, then
/// by whether it looks like text), and for a picture its size and a small version
/// (made here or given: `small`).
/// A QuickTime video whose tracks an MP4 holds (an iPhone's .mov) goes as an MP4, its
/// brand rewritten in place ([`crate::movie`]): the mautrix bridges refuse QuickTime.
/// A video's size and length are the browser's (`video`), else read from the file; a
/// length the browser could not tell is the file's too.
///
/// With [`Metadata::Remove`] a picture goes without what its camera or an editor wrote
/// into it, the place where it was taken too ([`crate::picture_metadata`]), or it does not
/// go: its bytes are cleaned before anything else is made of them, and what cannot be
/// cleaned is refused here, before a type nobody can read makes it a plain file. Else, and
/// for every file that is no picture, all in it stays as it is.
pub(super) fn prepared(
    name: String,
    bytes: Vec<u8>,
    hint: Option<&str>,
    video: Option<&VideoMeta>,
    small: Small<'_>,
    metadata: Metadata,
) -> Result<Prepared, NotReady> {
    prepared_as(name, bytes, Kind::Told { hint }, video, small, metadata)
}

fn prepared_as(
    mut name: String,
    mut bytes: Vec<u8>,
    kind: Kind<'_>,
    video: Option<&VideoMeta>,
    small: Small<'_>,
    metadata: Metadata,
) -> Result<Prepared, NotReady> {
    if metadata == Metadata::Remove {
        let hint = match kind {
            Kind::Told { hint } => hint,
            Kind::Known(mime) => Some(mime),
        };
        match picture_metadata::clean(&name, hint, bytes) {
            Ok(clean) => bytes = clean,
            Err(picture_metadata::CannotClean) => return Err(NotReady::Metadata(name)),
        }
    }
    let format = image::guess_format(&bytes).ok().filter(|_| match kind {
        Kind::Told { .. } => true,
        Kind::Known(mime) => mime.starts_with("image/"),
    });
    let picture = format.and_then(|format| match small {
        Small::Decode => picture(&bytes, format, true),
        Small::Given(given) => picture(&bytes, format, false).map(|mut picture| {
            // A picture that is small already is its own small version; else only one
            // that saves anything goes along.
            if !fits_the_box(picture.width, picture.height) {
                picture.blurhash = given.and_then(validated_blurhash);
                picture.thumbnail = given
                    .and_then(validated_thumbnail)
                    .filter(|small| small.bytes.len() < bytes.len());
            }
            picture
        }),
    });
    let mut mime = match (kind, &picture, format) {
        (Kind::Known(mime), ..) => mime.to_owned(),
        (Kind::Told { .. }, Some(_), Some(format)) => format.to_mime_type().to_owned(),
        (Kind::Told { hint }, ..) => mime_type(&name, &bytes, hint),
    };
    let is_video = picture.is_none() && mime.starts_with("video/");
    let movie = is_video.then(|| Movie::read(&bytes)).flatten();
    if let Some(mp4) = as_mp4(&mut bytes, movie, &mut name) {
        mime = mp4.to_owned();
    }
    let video = is_video.then(|| video_details(video, movie)).flatten();
    Ok(Prepared {
        name,
        bytes,
        mime,
        picture,
        video,
    })
}

/// What the message about a big file (or a multi-file spillover held by the page) says,
/// which is read in slices (`matrix::big_upload`): its name and type come from its name,
/// the type it was given (`hint`) and its first bytes (`head`). A picture strictly larger
/// than [`crate::files::BIG_FILE`] is sent as a file (never decoded); a smaller picture
/// that spilled out of the browser's in-memory batch keeps its header dimensions and
/// browser-made thumbnail so it still goes as an image message. A video's size and length
/// are found as for any video, from what the browser found (`video`) and its boxes
/// (`movie`); and a QuickTime one that an MP4 holds goes as an MP4, `head` rewritten in
/// place.
pub struct BigFile {
    pub name: String,
    pub mime: String,
    /// `true` when this spilled `<= BIG_FILE` file should go out as `m.image` (matching
    /// the in-memory `matrix::upload` path), even if its header could not be parsed for
    /// dimensions (e.g. HEIC/AVIF or an extended-XMP JPEG/WebP). Files strictly larger
    /// than `BIG_FILE` always have `is_image == false` and go as `m.file`.
    pub is_image: bool,
    pub picture: Option<Picture>,
    pub video: Option<Video>,
    /// `head` was rewritten: it goes out in place of the file's first bytes.
    pub rewritten: bool,
}

/// The type of a big file called `name` (shown as [`bytes_name`] makes it), given as
/// `hint`, whose first bytes are `head`: what [`big_file`] starts from, and whether it
/// is a video, whose boxes are then read.
pub fn big_file_type(name: &str, hint: &str, head: &[u8]) -> String {
    mime_type(name, head, Some(hint))
}

/// [`BigFile`] for a file of `size` bytes and type `mime` (as [`big_file_type`] found).
pub fn big_file(
    mut name: String,
    mut mime: String,
    size: u64,
    head: &mut [u8],
    movie: Option<Movie>,
    video: Option<&VideoMeta>,
    small: Option<&BrowserThumbnail>,
) -> BigFile {
    let picture = if size <= crate::files::BIG_FILE {
        let format = image::guess_format(head).ok();
        let pic = format.and_then(|format| {
            picture(head, format, false).map(|mut pic| {
                if !fits_the_box(pic.width, pic.height) {
                    pic.blurhash = small.and_then(validated_blurhash);
                    pic.thumbnail = small
                        .and_then(validated_thumbnail)
                        .filter(|thumb| (thumb.bytes.len() as u64) < size);
                }
                pic
            })
        });
        if pic.is_some()
            && let Some(format) = format
        {
            mime = format.to_mime_type().to_owned();
        }
        pic
    } else {
        None
    };
    let is_image =
        size <= crate::files::BIG_FILE && (picture.is_some() || mime.starts_with("image/"));
    let is_video = !is_image && mime.starts_with("video/");
    let mp4 = if is_video {
        as_mp4(head, movie, &mut name)
    } else {
        None
    };
    if let Some(mp4) = mp4 {
        mime = mp4.to_owned();
    }
    BigFile {
        is_image,
        picture,
        video: is_video.then(|| video_details(video, movie)).flatten(),
        name,
        mime,
        rewritten: mp4.is_some(),
    }
}

/// Whether `source`, bytes in memory, can be sent with its metadata removed
/// ([`Metadata::Remove`]), or is no picture: [`can_be_cleaned`](super::can_be_cleaned) for the browser's files.
pub fn bytes_can_be_cleaned(source: &Source) -> Result<(), NotReady> {
    let Source::Bytes {
        name, mime, data, ..
    } = source
    else {
        return Ok(());
    };
    picture_metadata::check(name, Some(mime), data)
        .map_err(|picture_metadata::CannotClean| NotReady::Metadata(bytes_name(name)))
}

#[cfg(test)]
mod tests;
