//! Sending files, the part that needs no Matrix: recognising dropped paths, checking a
//! chosen file, completing a path being typed, and getting a file ready for upload
//! (its type, and for a picture its size and a small version), from a path or from
//! bytes in memory ([`Source`]).
//!
//! The types, the limits, the words of a command or a paste and what a file's bytes
//! are come from here; everything that looks at the disk or the home folder is in
//! [`disk`].

#[cfg(not(target_family = "wasm"))]
mod disk;
/// The browser has no disk to look at: no path names a file there, a paste is text,
/// and nothing is read (it sends what its file picker gives, as [`Source::Bytes`]).
#[cfg(target_family = "wasm")]
mod disk {
    use std::path::{Path, PathBuf};

    use super::{Chosen, Completion, Metadata, NotReady, Prepared};

    const NO_DISK: &str = "There are no files on a disk here.";

    pub fn check(_path: &Path) -> Result<Chosen, String> {
        Err(NO_DISK.to_owned())
    }

    pub fn dropped_files_with_hook(_text: &str, _on_path: &dyn Fn(&Path)) -> Option<Vec<PathBuf>> {
        None
    }

    pub fn looks_like_dropped_paths(_text: &str) -> bool {
        false
    }

    pub fn command_files_with_hook(
        _argument: &str,
        _on_path: &dyn Fn(&Path),
    ) -> Result<Vec<Chosen>, String> {
        Err(NO_DISK.to_owned())
    }

    pub fn complete(_typed: &str, _may_follow: &dyn Fn(&Path) -> bool) -> Option<Completion> {
        None
    }

    pub fn prepare(
        _path: &Path,
        _metadata: Metadata,
        _limit: Option<u64>,
    ) -> Result<Prepared, NotReady> {
        Err(NO_DISK.to_owned().into())
    }

    pub fn avatar_header_check(
        _path: &Path,
        _limit: Option<u64>,
        _on_opened: impl FnOnce(),
    ) -> Result<(), String> {
        Err(NO_DISK.to_owned())
    }

    pub fn prepare_as(
        _path: &Path,
        _name: String,
        _metadata: Metadata,
        _limit: Option<u64>,
    ) -> Result<Prepared, NotReady> {
        Err(NO_DISK.to_owned().into())
    }
}

use std::io::Cursor;
use std::path::Path;
use std::time::Duration;

use image::{ImageDecoder, ImageReader, Limits};

pub use crate::files::Source;
use crate::files::{BrowserThumbnail, LARGE_FILE, VideoMeta};
use crate::images::{BlurHash, MAX_DECODE_ALLOC, MAX_DECODE_SIDE, human_size_down, human_size_up};
use crate::movie::Movie;
use crate::picture_metadata::{self, Metadata};
use crate::text::{sanitize_line, truncate};

pub use disk::{
    avatar_header_check, check, command_files_with_hook, complete, dropped_files_with_hook,
    looks_like_dropped_paths, prepare, prepare_as,
};
#[cfg(not(target_family = "wasm"))]
pub use disk::{
    can_be_cleaned, candidate_command_paths, candidate_complete_dir, candidate_dropped_paths,
    prepare_as_with_progress, prepare_with_progress,
};

/// What is accepted when the server's own limit could not be asked for: the whole file
/// passes through memory.
pub const FALLBACK_LIMIT: u64 = LARGE_FILE;
/// The box a picture's or video poster's small version fits into, as other Matrix apps
/// make them.
pub const THUMBNAIL: (u32, u32) = (800, 600);
/// Hard upper bound on a browser-extracted video poster thumbnail's encoded bytes (1 MiB).
pub const MAX_VIDEO_THUMBNAIL_BYTES: usize = 1024 * 1024;

/// A file the user picked, as shown in the composer before it is sent.
#[derive(Clone, PartialEq, Eq)]
pub struct Chosen {
    pub source: Source,
    /// Safe to show.
    pub name: String,
    pub size: u64,
}

/// Hand-written: the path and the name of a file can say a lot about the user.
impl std::fmt::Debug for Chosen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Chosen({} bytes)", self.size)
    }
}

impl Chosen {
    /// The file's path, if it is one on this machine's disk.
    pub fn path(&self) -> Option<&Path> {
        self.source.path()
    }
}

/// A file from either source, as the composer shows it; or why it cannot be sent (a
/// path: as [`check`] says). Bytes are taken as they are: only their size is asked, by
/// whoever takes them.
pub fn chosen(source: Source) -> Result<Chosen, String> {
    match source {
        Source::Path(path) => check(&path),
        Source::Bytes {
            ref name, ref data, ..
        } => Ok(Chosen {
            name: bytes_name(name),
            size: data.len() as u64,
            source,
        }),
        Source::Picked(ref file) => Ok(Chosen {
            name: bytes_name(file.name()),
            size: file.size(),
            source,
        }),
    }
}

/// The name of a file given as bytes, safe to show and to send: what the browser says
/// is only the file's own name, but nothing stops it from carrying a path or control
/// characters.
pub fn bytes_name(name: &str) -> String {
    let name = sanitize_line(name);
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default().trim();
    if last.is_empty() || last == "." || last == ".." {
        "file".to_owned()
    } else {
        last.to_owned()
    }
}

#[cfg(any(not(target_family = "wasm"), test))]
fn display_name(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|name| sanitize_line(&name.to_string_lossy()))
        .unwrap_or_default();
    if name.trim().is_empty() {
        "file".to_owned()
    } else {
        name
    }
}

/// A file's name where the user is told why it was refused: a long one is cut, so that on a
/// phone the reason after it is seen as well (two lines of 41 columns).
pub(crate) fn told_name(name: &str) -> String {
    truncate(name, 30)
}

/// [`told_name`] of `source`.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn told_name_of(source: &Source) -> String {
    told_name(&match source {
        Source::Path(path) => display_name(path),
        Source::Bytes { name, .. } => bytes_name(name),
        Source::Picked(file) => bytes_name(file.name()),
    })
}

#[cfg(any(not(target_family = "wasm"), test))]
fn unreadable(name: &str, err: &std::io::Error) -> String {
    use std::io::ErrorKind::{NotFound, PermissionDenied};
    let name = told_name(name);
    #[expect(clippy::wildcard_enum_match_arm, reason = "foreign std::io::ErrorKind")]
    match err.kind() {
        NotFound => format!("{name} does not exist"),
        PermissionDenied => format!("{name} cannot be read (permission denied)"),
        _ => format!("{name} cannot be read"),
    }
}

/// Why the browser does not take a file of `size` bytes under `limit` (100 MB for
/// archives and phone downloads; 250 MB for desktop downloads, docs/developers/WEB-PHASE-2.md §4).
/// What it sends has its own: [`too_large_to_send`]. In these refusals the size is
/// rounded up and the limit down, so that the one never reads as the other.
pub fn too_large_for_limit(name: &str, size: u64, limit: u64) -> Option<String> {
    (size > limit).then(|| {
        format!(
            "{name} is too large: {}, the browser takes up to {}",
            human_size_up(size),
            human_size_down(limit)
        )
    })
}

/// Why the browser does not send a file of `size` bytes: over what it sends of one file
/// ([`crate::files::BROWSER_SEND_LIMIT`], on a phone as on a computer). It says where
/// the file can be sent from instead.
pub fn too_large_to_send(name: &str, size: u64) -> Option<String> {
    let limit = crate::files::BROWSER_SEND_LIMIT;
    (size > limit).then(|| {
        format!(
            "{name} is {}, too large to send from the browser (limit {}). Send it with the \
             terminal app instead.",
            human_size_up(size),
            human_size_down(limit)
        )
    })
}

/// Why a file of `size` bytes is refused, if it is. `limit` is the server's, if known.
pub fn too_large(name: &str, size: u64, limit: Option<u64>) -> Option<String> {
    let name = told_name(name);
    match limit {
        Some(limit) if size > limit => Some(format!(
            "{name} is too large: {}, the server takes up to {}",
            human_size_up(size),
            human_size_down(limit)
        )),
        None if size > FALLBACK_LIMIT => Some(format!(
            "{name} is too large: {}, and the server's limit is not known (up to {} is tried)",
            human_size_up(size),
            human_size_down(FALLBACK_LIMIT)
        )),
        _ => None,
    }
}

// ----- dropped and pasted paths ------------------------------------------------------

/// Splits like a shell would: quotes group, a backslash takes the next character
/// literally. `None` for an unfinished quote.
#[cfg(any(not(target_family = "wasm"), test))]
fn shell_words(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            c @ ('"' | '\\' | '$' | '`') => word.push(c),
                            c => {
                                word.push('\\');
                                word.push(c);
                            }
                        },
                        c => word.push(c),
                    }
                }
            }
            '\\' => {
                in_word = true;
                word.push(chars.next()?);
            }
            c if c.is_whitespace() => {
                if std::mem::take(&mut in_word) {
                    words.push(std::mem::take(&mut word));
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Some(words)
}

// ----- the /upload command -----------------------------------------------------------

/// Whether something is written below `text`'s first paragraph. A command with a text below
/// it is more than a command: what waits in a conversation when a message for it comes along
/// from elsewhere is above that. The text is a draft like any other, to be kept and stored.
pub fn has_text_below(text: &str) -> bool {
    text.trim().contains("\n\n")
}

/// Whether `text` is an `/upload` command with a text below it: that is not run, as it cannot
/// be told whether the text is the file's caption.
pub fn is_command_with_text_below(text: &str) -> bool {
    let first = text.trim().split("\n\n").next();
    has_text_below(text) && first.and_then(command_argument).is_some()
}

/// The argument of `/upload` (or `/file`) if `input` is that command, and nothing else.
pub fn command_argument(input: &str) -> Option<&str> {
    if has_text_below(input) {
        return None;
    }
    let rest = input.trim_start().strip_prefix('/')?;
    let rest = ["upload", "file"]
        .iter()
        .find_map(|name| rest.strip_prefix(name))?;
    if rest.is_empty() {
        Some("")
    } else {
        rest.starts_with(char::is_whitespace)
            .then(|| rest.trim_start())
    }
}

/// What Tab makes of a path being typed.
// Tests compare it with `assert_eq!`: there it shows everything, for a failure to be read.
#[cfg_attr(test, derive(Debug))]
#[derive(Clone, PartialEq, Eq)]
pub struct Completion {
    /// The path, extended as far as it is certain.
    pub text: String,
    /// What could follow, when there is more than one possibility.
    pub options: Vec<String>,
}

/// Outside tests: the paths stay out of logs.
#[cfg(not(test))]
impl std::fmt::Debug for Completion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Completion")
            .field("options", &self.options.len())
            .finish_non_exhaustive()
    }
}

// ----- getting a file ready ----------------------------------------------------------

/// Why a file is not sent.
#[derive(Clone, PartialEq, Eq)]
pub enum NotReady {
    /// Why, as a sentence for the user (without its full stop, as all of them here).
    Reason(String),
    /// It is a picture, called this, whose metadata was to be removed
    /// ([`Metadata::Remove`]), and it cannot be. Told apart from the rest: nothing of a
    /// send goes then, and an agent hears it in other words than the user, who can turn
    /// the setting off.
    Metadata(String),
}

impl From<String> for NotReady {
    fn from(reason: String) -> Self {
        Self::Reason(reason)
    }
}

/// Hand-written: a reason names the file.
impl std::fmt::Debug for NotReady {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Reason(_) => "NotReady::Reason",
            Self::Metadata(_) => "NotReady::Metadata",
        })
    }
}

impl NotReady {
    /// As a sentence for the user.
    pub fn told(self) -> String {
        match self {
            Self::Reason(reason) => reason,
            Self::Metadata(name) => picture_not_sent(&name, METADATA_STAYS),
        }
    }
}

/// Why a picture is not sent while the metadata of pictures is to be removed (the setting
/// `remove_picture_metadata`): it cannot be removed from this one.
pub const METADATA_STAYS: &str = "its metadata could not be removed";

/// [`METADATA_STAYS`] for a picture that the browser never holds whole
/// ([`crate::files::BIG_FILE`]).
pub fn too_large_to_clean() -> String {
    format!(
        "too large for the browser to remove its metadata (over {})",
        human_size_down(crate::files::BIG_FILE)
    )
}

/// What to do about either.
const SEND_AS_IT_IS: &str = "Turn off Remove picture metadata to send it as it is";

/// `why` a picture was not sent, and what to do about it, where it is seen which picture
/// is meant.
pub fn picture_stays(why: &str) -> String {
    format!("{why}. {SEND_AS_IT_IS}")
}

/// The picture `name` was not sent, and `why`. That comes first: a phone shows little more
/// than half a line of it until it is tapped.
pub fn picture_not_sent(name: &str, why: &str) -> String {
    format!("Not sent, {why}: {}. {SEND_AS_IT_IS}", truncate(name, 40))
}

/// A file read into memory, with what the message about it will say.
pub struct Prepared {
    pub name: String,
    pub bytes: Vec<u8>,
    pub mime: String,
    pub picture: Option<Picture>,
    pub video: Option<Video>,
}

pub struct Picture {
    /// Pixel size as it is meant to be seen (after turning a camera's picture upright).
    pub width: u32,
    pub height: u32,
    pub thumbnail: Option<Thumbnail>,
    /// A blurred preview, where its pixels were at hand: only for a picture that was
    /// made smaller, whether that small version is worth sending or not. Content, as
    /// the picture is: it goes into the event and nowhere else.
    pub blurhash: Option<BlurHash>,
}

pub struct Video {
    pub width: u32,
    pub height: u32,
    pub duration: Option<Duration>,
    pub thumbnail: Option<Thumbnail>,
    /// A blurred preview of its small version ([`Picture::blurhash`]).
    pub blurhash: Option<BlurHash>,
}

pub struct Thumbnail {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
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
/// itself, outside that memory ([`small_version_box`]); without one, the picture goes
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
enum Small<'a> {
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

/// What a video file says of its size and length, within the same bounds as the
/// browser's; no small version (the terminal makes none).
fn movie_video(movie: Movie) -> Option<Video> {
    if movie.width == 0
        || movie.height == 0
        || movie.width > MAX_DECODE_SIDE
        || movie.height > MAX_DECODE_SIDE
    {
        return None;
    }
    Some(Video {
        width: movie.width,
        height: movie.height,
        duration: movie.duration.and_then(crate::audio::bounded_duration),
        thumbnail: None,
        blurhash: None,
    })
}

/// `name` with `.mp4` for its `.mov` (or `.qt`): the file is an MP4 now. A name that is
/// only the ending (`.mov`, a hidden file's) is no such name, and stays.
fn mp4_name(name: String) -> String {
    match name.rsplit_once('.') {
        Some((stem, extension))
            if !stem.is_empty()
                && (extension.eq_ignore_ascii_case("mov")
                    || extension.eq_ignore_ascii_case("qt")) =>
        {
            format!("{stem}.mp4")
        }
        _ => name,
    }
}

/// Validates browser-extracted video metadata against engine bounds (fail-open).
fn validated_video(meta: &VideoMeta) -> Option<Video> {
    if meta.width == 0
        || meta.height == 0
        || meta.width > MAX_DECODE_SIDE
        || meta.height > MAX_DECODE_SIDE
    {
        return None;
    }
    let duration = meta
        .duration
        .filter(|d| !d.is_zero())
        .and_then(crate::audio::bounded_duration);
    let thumbnail = meta.thumbnail.as_ref().and_then(validated_thumbnail);
    Some(Video {
        width: meta.width,
        height: meta.height,
        duration,
        thumbnail,
        blurhash: meta.thumbnail.as_ref().and_then(validated_blurhash),
    })
}

impl BrowserThumbnail {
    /// Whether it is within the engine's bounds for a small version: in the box, at most
    /// [`MAX_VIDEO_THUMBNAIL_BYTES`], and a JPEG or PNG by its first bytes, as its type
    /// says. The browser checks what it made with this as well.
    pub fn within_bounds(&self) -> bool {
        let magic_matches = match self.mime {
            "image/jpeg" => self.bytes.starts_with(&[0xff, 0xd8, 0xff]),
            "image/png" => self.bytes.starts_with(&[0x89, b'P', b'N', b'G']),
            _ => false,
        };
        self.width != 0
            && self.height != 0
            && self.width <= THUMBNAIL.0
            && self.height <= THUMBNAIL.1
            && self.bytes.len() <= MAX_VIDEO_THUMBNAIL_BYTES
            && magic_matches
    }
}

/// A small version the browser made (a video's poster, a picture's), when it is
/// [within bounds](BrowserThumbnail::within_bounds). `None` (and no small version, the
/// file still sent) for anything else.
fn validated_thumbnail(small: &BrowserThumbnail) -> Option<Thumbnail> {
    small.within_bounds().then(|| Thumbnail {
        bytes: small.bytes.to_vec(),
        mime: small.mime,
        width: small.width,
        height: small.height,
    })
}

/// The blurred preview of a small version that passes the same check.
fn validated_blurhash(small: &BrowserThumbnail) -> Option<BlurHash> {
    small.blurhash.clone().filter(|_| small.within_bounds())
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
fn prepared(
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

/// A QuickTime video whose tracks an MP4 holds (an iPhone's .mov), as [`Movie`] read
/// it, made an MP4: the brand in its first bytes (`head`, where its `ftyp` box is)
/// rewritten in place, and its `name` given `.mp4`. Its new type; `None` (and nothing
/// changed) for any other file.
fn as_mp4(head: &mut [u8], movie: Option<Movie>, name: &mut String) -> Option<&'static str> {
    if movie.is_some_and(|movie| movie.mp4_in_all_but_brand())
        && crate::movie::quicktime_to_mp4(head)
    {
        *name = mp4_name(std::mem::take(name));
        Some("video/mp4")
    } else {
        None
    }
}

/// A video's size and length (and poster): what the browser found (`video`), else
/// what the file says (`movie`); a length the browser could not tell is the file's.
fn video_details(video: Option<&VideoMeta>, movie: Option<Movie>) -> Option<Video> {
    match video.and_then(validated_video) {
        Some(given) => Some(Video {
            duration: given.duration.or_else(|| {
                movie
                    .and_then(|movie| movie.duration)
                    .and_then(crate::audio::bounded_duration)
            }),
            ..given
        }),
        None => movie.and_then(movie_video),
    }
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

/// The type of a picture this app can read, by its content; `None` for anything else.
/// What [`prepare`] makes a picture of, without the small version: the header only.
pub fn picture_type(bytes: &[u8]) -> Option<&'static str> {
    let format = image::guess_format(bytes).ok()?;
    picture(bytes, format, false)?;
    Some(format.to_mime_type()).filter(|mime| mime.starts_with("image/"))
}

/// Whether `source`, bytes in memory, can be sent with its metadata removed
/// ([`Metadata::Remove`]), or is no picture: [`can_be_cleaned`] for the browser's files.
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

/// Whether bytes called `name` can be an avatar, as a path is checked for one
/// (`App`'s `validate_avatar_path`): within `limit`, and a picture this app can read,
/// by its content (the file picker's `accept` and the type it was given are no check).
/// Its type; or why not, as a sentence for the user.
pub fn avatar_type(name: &str, data: &[u8], limit: Option<u64>) -> Result<&'static str, String> {
    if let Some(reason) = too_large(name, data.len() as u64, limit) {
        return Err(reason);
    }
    picture_type(data).ok_or_else(|| format!("{name} is not a supported image"))
}

/// `None` for anything this app cannot read as a picture; it is then sent as a file
/// of its type like any other. `small`: with a small version, when one is worth it.
fn picture(bytes: &[u8], format: image::ImageFormat, small: bool) -> Option<Picture> {
    if !small {
        let Size {
            shown: (width, height),
            ..
        } = size(bytes, format)?;
        return Some(Picture {
            width,
            height,
            thumbnail: None,
            blurhash: None,
        });
    }
    let Header {
        decoder,
        stored: (width, height),
        orientation,
        shown: (shown_width, shown_height),
    } = header(bytes, format)?;
    let mut picture = Picture {
        width: shown_width,
        height: shown_height,
        thumbnail: None,
        blurhash: None,
    };
    // A picture that is small already is its own small version.
    if fits_the_box(shown_width, shown_height) {
        return Some(picture);
    }
    // Whatever the file's own format, turning and scaling may need four bytes a pixel.
    let as_rgba = u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(4);
    if decoder.total_bytes().max(as_rgba) > MAX_DECODE_ALLOC {
        return Some(picture);
    }
    let decoded = crate::images::decode_pixels(decoder, bytes, Some(format), MAX_DECODE_ALLOC);
    let Ok(mut image) = decoded else {
        // Damaged somewhere past its header, or too much to decode: still the user's file
        // to send.
        return Some(picture);
    };
    image.apply_orientation(orientation);
    let small = image.thumbnail(THUMBNAIL.0, THUMBNAIL.1);
    picture.blurhash = BlurHash::of(&small);
    let mut out = Vec::new();
    let (encoded, mime) = if small.color().has_alpha() {
        let encoder = image::codecs::png::PngEncoder::new(&mut out);
        (small.write_with_encoder(encoder), "image/png")
    } else {
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80);
        (small.to_rgb8().write_with_encoder(encoder), "image/jpeg")
    };
    // Only worth sending along if it saves anything.
    if encoded.is_ok() && out.len() < bytes.len() {
        picture.thumbnail = Some(Thumbnail {
            width: small.width(),
            height: small.height(),
            bytes: out,
            mime,
        });
    }
    Some(picture)
}

/// A picture's header, read: nothing of its pixels is decoded.
struct Header<D> {
    /// Within the bounds for pictures that are shown.
    decoder: D,
    /// Its size as stored.
    stored: (u32, u32),
    /// How a camera says it is to be turned.
    orientation: image::metadata::Orientation,
    /// Its size as it is meant to be seen (turned upright).
    shown: (u32, u32),
}

/// [`Header`] of `bytes` in `format`; `None` for anything this app cannot read as a
/// picture, or beyond the bounds for pictures that are shown: such a picture is sent as
/// the file it is, without a size in pixels or a small version.
fn header(bytes: &[u8], format: image::ImageFormat) -> Option<Header<impl ImageDecoder + '_>> {
    use image::metadata::Orientation::{Rotate90, Rotate90FlipH, Rotate270, Rotate270FlipH};
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_SIDE);
    limits.max_image_height = Some(MAX_DECODE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let sideways = matches!(
        orientation,
        Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH
    );
    let shown = if sideways {
        (height, width)
    } else {
        (width, height)
    };
    Some(Header {
        decoder,
        stored: (width, height),
        orientation,
        shown,
    })
}

/// A picture's size and kind, from its header alone.
struct Size {
    /// As it is meant to be seen (turned upright).
    shown: (u32, u32),
    /// Whether it has an alpha channel.
    alpha: bool,
}

/// [`Size`] of `bytes` in `format`, within the bounds [`header`] keeps; `None` where it
/// gives none. A JPEG's is read in place, without its decoder: that one takes the whole
/// file in first, and in the browser a copy of a large photo stays as wasm memory for
/// good, though only the header was wanted.
fn size(bytes: &[u8], format: image::ImageFormat) -> Option<Size> {
    if format != image::ImageFormat::Jpeg {
        let header = header(bytes, format)?;
        return Some(Size {
            shown: header.shown,
            alpha: header.decoder.color_type().has_alpha(),
        });
    }
    let jpeg = crate::images::jpeg_header(bytes).ok()?;
    let (width, height) = jpeg.stored?;
    if width == 0 || height == 0 || width > MAX_DECODE_SIDE || height > MAX_DECODE_SIDE {
        return None;
    }
    Some(Size {
        shown: if jpeg.swaps {
            (height, width)
        } else {
            (width, height)
        },
        alpha: false,
    })
}

/// Whether a picture of this size (as it is meant to be seen) fits the box of a small
/// version ([`THUMBNAIL`]): it is then its own small version.
fn fits_the_box(width: u32, height: u32) -> bool {
    width <= THUMBNAIL.0 && height <= THUMBNAIL.1
}

/// The small version the browser makes of a picture given as its bytes, before it is
/// sent: its size, and whether it keeps an alpha channel (a PNG; else a JPEG).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SmallVersionBox {
    /// The picture as it is meant to be seen, fitted into [`THUMBNAIL`].
    pub width: u32,
    pub height: u32,
    /// Original oriented pixel dimensions from the header (used by browser fallback caps).
    pub original: (u32, u32),
    pub alpha: bool,
}

/// Result of probing leading image bytes (or a full file) for a browser-made small
/// version (`H3-7`, `uploads N5`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmallVersionProbe {
    /// Image already fits within [`THUMBNAIL`] (it is its own small version); do not retry.
    FitsBox,
    /// Image exceeds [`THUMBNAIL`] and passes browser header limits; resize to this box.
    NeedsResize(SmallVersionBox),
    /// Supported image format whose header or orientation metadata was incomplete within
    /// this prefix (for example a JPEG with large APPn metadata past 256 KiB, or a VP8X
    /// extended WebP whose EXIF/XMP chunk sits past 256 KiB); retry once on the full file.
    HeaderIncomplete,
    /// Not a supported image format, corrupt header, or exceeds browser decode limits; do
    /// not retry with the full file resident in wasm memory.
    Unsupported,
}

/// Probes `bytes` (which may be a leading prefix of a file of `full_file_len` bytes) to
/// decide whether the browser should make a small version, skip it as already fitting or
/// unsupported, or retry once on the full file because the header was cut off (`uploads N5`).
pub fn probe_small_version_box(bytes: &[u8], full_file_len: u64) -> SmallVersionProbe {
    let truncated = (bytes.len() as u64) < full_file_len;
    let Ok(format) = image::guess_format(bytes) else {
        return SmallVersionProbe::Unsupported;
    };
    if !matches!(
        format,
        image::ImageFormat::Png
            | image::ImageFormat::Jpeg
            | image::ImageFormat::Gif
            | image::ImageFormat::WebP
            | image::ImageFormat::Bmp
    ) {
        return SmallVersionProbe::Unsupported;
    }
    let Some(Size { shown, alpha }) = size(bytes, format) else {
        if !truncated {
            return SmallVersionProbe::Unsupported;
        }
        // If `imagesize` already knows the dimensions exceed browser limits, refuse without
        // retrying on full bytes.
        match crate::images::check_browser_bitmap_header(bytes) {
            Err(ref err) if err == crate::images::DecodeLimits::BROWSER_BITMAP.too_large_reason => {
                return SmallVersionProbe::Unsupported;
            }
            Ok(hdr)
                if hdr.oriented_dimensions.0.max(hdr.oriented_dimensions.1)
                    <= THUMBNAIL.0.min(THUMBNAIL.1) =>
            {
                // Fits in the thumbnail box under any EXIF rotation.
                return SmallVersionProbe::FitsBox;
            }
            Ok(_) | Err(_) => {}
        }
        // Formats whose header/orientation chunks can legitimately lie past a 256 KiB
        // prefix (PNG with >256 KiB of iTXt/ICC/C2PA before IDAT, JPEG APPn metadata,
        // VP8X extended WebP trailing EXIF/XMP, GIF extensions), or genuinely short
        // prefixes (< 64 bytes) (`uploads N5`, `R3-12`).
        if matches!(
            format,
            image::ImageFormat::Png
                | image::ImageFormat::Jpeg
                | image::ImageFormat::WebP
                | image::ImageFormat::Gif
        ) || bytes.len() < 64
        {
            return SmallVersionProbe::HeaderIncomplete;
        }
        return SmallVersionProbe::Unsupported;
    };
    if fits_the_box(shown.0, shown.1) {
        return SmallVersionProbe::FitsBox;
    }
    match crate::images::check_browser_bitmap_header(bytes) {
        Ok(_) => {
            let (width, height) = crate::images::fit_within(shown, THUMBNAIL);
            SmallVersionProbe::NeedsResize(SmallVersionBox {
                width,
                height,
                original: shown,
                alpha,
            })
        }
        Err(ref err) if err == crate::images::DecodeLimits::BROWSER_BITMAP.too_large_reason => {
            SmallVersionProbe::Unsupported
        }
        Err(_) if truncated => SmallVersionProbe::HeaderIncomplete,
        Err(_) => SmallVersionProbe::Unsupported,
    }
}

/// What the browser makes a small version at for `bytes` ([`DECODE_HERE`]): only for a
/// file sent as a picture (its [`size`] read as [`prepare_bytes`] reads it), larger than
/// the box, and one the browser may decode outside wasm memory as it may a picture
/// received ([`check_browser_bitmap_header`](crate::images::check_browser_bitmap_header):
/// its kind, and its size within
/// [`DecodeLimits::BROWSER_BITMAP`](crate::images::DecodeLimits::BROWSER_BITMAP), a GIF's
/// as far as its first frame reaches). `None` otherwise: the file goes without one.
/// Reads the header only, and copies nothing.
pub fn small_version_box(bytes: &[u8]) -> Option<SmallVersionBox> {
    match probe_small_version_box(bytes, bytes.len() as u64) {
        SmallVersionProbe::NeedsResize(wanted) => Some(wanted),
        SmallVersionProbe::FitsBox
        | SmallVersionProbe::HeaderIncomplete
        | SmallVersionProbe::Unsupported => None,
    }
}

/// Types by the end of the file name, in alphabetical order (it is searched by halving).
const BY_EXTENSION: &[(&str, &str)] = &[
    ("7z", "application/x-7z-compressed"),
    ("aac", "audio/aac"),
    ("avi", "video/x-msvideo"),
    ("avif", "image/avif"),
    ("bmp", "image/bmp"),
    ("bz2", "application/x-bzip2"),
    ("css", "text/css"),
    ("csv", "text/csv"),
    ("doc", "application/msword"),
    (
        "docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    ("epub", "application/epub+zip"),
    ("flac", "audio/flac"),
    ("gif", "image/gif"),
    ("gz", "application/gzip"),
    ("heic", "image/heic"),
    ("heif", "image/heif"),
    ("htm", "text/html"),
    ("html", "text/html"),
    ("ics", "text/calendar"),
    ("jpeg", "image/jpeg"),
    ("jpg", "image/jpeg"),
    ("json", "application/json"),
    ("m4a", "audio/mp4"),
    // An MP4 by Apple's name (`video/x-m4v`): sent as what it is, which every
    // client plays.
    ("m4v", "video/mp4"),
    ("md", "text/markdown"),
    ("mkv", "video/x-matroska"),
    ("mov", "video/quicktime"),
    ("mp3", "audio/mpeg"),
    ("mp4", "video/mp4"),
    ("odp", "application/vnd.oasis.opendocument.presentation"),
    ("ods", "application/vnd.oasis.opendocument.spreadsheet"),
    ("odt", "application/vnd.oasis.opendocument.text"),
    ("oga", "audio/ogg"),
    ("ogg", "audio/ogg"),
    ("ogv", "video/ogg"),
    ("opus", "audio/ogg"),
    ("pdf", "application/pdf"),
    ("png", "image/png"),
    ("ppt", "application/vnd.ms-powerpoint"),
    (
        "pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    ),
    ("qt", "video/quicktime"),
    ("rtf", "application/rtf"),
    ("svg", "image/svg+xml"),
    ("tar", "application/x-tar"),
    ("tif", "image/tiff"),
    ("tiff", "image/tiff"),
    ("txt", "text/plain"),
    ("wav", "audio/wav"),
    ("webm", "video/webm"),
    ("webp", "image/webp"),
    ("xls", "application/vnd.ms-excel"),
    (
        "xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    ("xml", "application/xml"),
    ("xz", "application/x-xz"),
    ("zip", "application/zip"),
    ("zst", "application/zstd"),
];

/// The content type of a browser download called `name` with `bytes`: a decoded picture
/// header first ([`picture_type`], avoiding magic-byte false positives like `BM`/`P1` in
/// text files), else by extension, else by `audio_hint` only when it is a concrete
/// `audio/*` type, else by whether it looks like text. Active document types that could
/// run script in our origin if ever opened (`text/html`, SVG, XML, `+xml`, script) are
/// mapped to `application/octet-stream`.
pub(crate) fn download_mime(name: &str, bytes: &[u8], audio_hint: Option<&str>) -> String {
    let raw = if let Some(mime) = picture_type(bytes) {
        mime.to_owned()
    } else {
        let hint = audio_hint.filter(|hint| {
            hint.trim()
                .parse::<mime::Mime>()
                .is_ok_and(|parsed| parsed.type_() == mime::AUDIO && parsed.subtype() != mime::STAR)
        });
        mime_type(name, bytes, hint)
    };
    safe_download_mime(raw)
}

/// Content types a browser could render as an active document in our origin if a blob
/// download were ever opened instead of saved: never put these on a download `Blob`.
fn safe_download_mime(mime: String) -> String {
    /// A word of the subtype that makes a type a document or a script (`text/html`,
    /// `application/xhtml+xml`, `image/svg+xml`, any `+xml`, `text/javascript`), of any
    /// kind: a sender's `audio/html` too.
    const ACTIVE: [&str; 8] = [
        "html",
        "xhtml",
        "xml",
        "svg",
        "xsl",
        "xslt",
        "javascript",
        "ecmascript",
    ];
    let lower = mime.to_ascii_lowercase();
    let subtype = lower
        .split_once('/')
        .map_or(lower.as_str(), |(_, subtype)| subtype);
    // By its words: "openxmlformats" (a Word file) is no XML that a browser shows.
    let active = subtype
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| ACTIVE.contains(&word));
    if active {
        "application/octet-stream".to_owned()
    } else {
        mime
    }
}

/// The type of a file that is not a picture this app can read: by its name, else by
/// `hint` (the type the browser gave it, when it names one), else by whether it looks
/// like text.
fn mime_type(name: &str, bytes: &[u8], hint: Option<&str>) -> String {
    let extension = Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    if let Some(extension) = extension
        && let Ok(at) = BY_EXTENSION.binary_search_by(|(known, _)| (*known).cmp(extension.as_str()))
    {
        return BY_EXTENSION[at].1.to_owned();
    }
    // Only a type that says something: the browser gives "" for what it does not know,
    // and some give the catch-all (maybe with parameters); a wildcard names no type.
    if let Some(given) = hint
        .and_then(|hint| hint.trim().parse::<mime::Mime>().ok())
        .filter(|given| {
            given.essence_str() != mime::APPLICATION_OCTET_STREAM.essence_str()
                && given.type_() != mime::STAR
                && given.subtype() != mime::STAR
        })
    {
        return given.essence_str().to_owned();
    }
    // Text if the beginning reads as text. A cut through a character at the end of
    // the sample does not count against it.
    let sample = &bytes[..bytes.len().min(8192)];
    let text = match std::str::from_utf8(sample) {
        Ok(text) => Some(text),
        Err(err) if err.error_len().is_none() => {
            std::str::from_utf8(&sample[..err.valid_up_to()]).ok()
        }
        Err(_) => None,
    };
    match text {
        Some(text) if !text.contains(|c: char| c.is_control() && !c.is_whitespace()) => {
            "text/plain"
        }
        _ => "application/octet-stream",
    }
    .to_owned()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;

    use super::*;

    /// A folder of its own for one test, removed when dropped.
    pub(crate) struct Scratch(pub PathBuf);

    /// Every ending the app knows, and the type a file of that name is sent with.
    pub(crate) fn types_by_ending() -> impl Iterator<Item = (&'static str, &'static str)> {
        BY_EXTENSION.iter().copied()
    }

    impl Scratch {
        pub(crate) fn new(test: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("matrix-rat-upload-{test}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir.canonicalize().unwrap())
        }

        pub(crate) fn file(&self, name: &str, content: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&path, content).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn size_limits() {
        assert_eq!(too_large("a", 10, Some(10)), None);
        assert_eq!(
            too_large("a.zip", 25_000_000, Some(20_000_000)).unwrap(),
            "a.zip is too large: 25 MB, the server takes up to 20 MB"
        );
        assert_eq!(too_large("a", FALLBACK_LIMIT, None), None);
        assert!(too_large("a", FALLBACK_LIMIT + 1, None).is_some());
    }

    #[test]
    fn the_upload_command() {
        assert_eq!(command_argument("/upload ~/a b.txt"), Some("~/a b.txt"));
        assert_eq!(command_argument("/file  /tmp/x"), Some("/tmp/x"));
        assert_eq!(command_argument("/upload"), Some(""));
        assert_eq!(command_argument("/upload "), Some(""));
        assert_eq!(command_argument("/uploads x"), None);
        assert_eq!(command_argument("/files"), None);
        assert_eq!(command_argument("//upload x"), None);
        assert_eq!(command_argument("upload x"), None);
        // With a message below it, it is a text to be kept.
        assert_eq!(command_argument("/upload x\n\nhello"), None);
        assert_eq!(command_argument("/upload x\n\n"), Some("x\n\n"));
        assert_eq!(command_argument("/me uploads"), None);
    }

    pub(crate) fn png(width: u32, height: u32) -> Vec<u8> {
        let mut png = Vec::new();
        crate::images::demo_picture(width, height)
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        png
    }

    pub(crate) fn bytes(name: &str, mime: &str, data: &[u8]) -> Source {
        Source::Bytes {
            name: name.to_owned(),
            mime: mime.to_owned(),
            data: data.into(),
            video: None,
            small: None,
        }
    }

    /// The browser sends up to 100 MiB, on a phone as on a computer; a refusal says the
    /// size, the limit and where to send it from instead.
    #[test]
    fn the_browser_sends_up_to_its_limit() {
        use crate::files::BROWSER_SEND_LIMIT;
        assert_eq!(BROWSER_SEND_LIMIT, 104_857_600);
        assert_eq!(too_large_to_send("a", BROWSER_SEND_LIMIT), None);
        assert_eq!(too_large_to_send("holiday.mp4", 80_000_000), None);
        assert!(too_large_to_send("a", BROWSER_SEND_LIMIT + 1).is_some());
        assert_eq!(
            too_large_to_send("film.mkv", 150_000_000).unwrap(),
            "film.mkv is 150 MB, too large to send from the browser (limit 104 MB). \
             Send it with the terminal app instead."
        );
        // At and just over the limit: the size never reads as the limit, nor less.
        assert_eq!(
            too_large_to_send("a.mkv", BROWSER_SEND_LIMIT + 1).unwrap(),
            "a.mkv is 105 MB, too large to send from the browser (limit 104 MB). \
             Send it with the terminal app instead."
        );
        assert_eq!(
            too_large_to_send("b.mkv", 105_000_000).unwrap(),
            "b.mkv is 105 MB, too large to send from the browser (limit 104 MB). \
             Send it with the terminal app instead."
        );
        // So does the browser's other limit, and the server's.
        assert_eq!(
            too_large_for_limit("c.mkv", 250_000_001, 250_000_000).unwrap(),
            "c.mkv is too large: 251 MB, the browser takes up to 250 MB"
        );
        assert_eq!(
            too_large("d.zip", 20_971_521, Some(20_971_520)).unwrap(),
            "d.zip is too large: 21 MB, the server takes up to 20 MB"
        );
        assert_eq!(
            too_large("e.zip", FALLBACK_LIMIT + 1, None).unwrap(),
            "e.zip is too large: 101 MB, and the server's limit is not known \
             (up to 100 MB is tried)"
        );
    }

    /// A big file is taken as the browser holds it: its name made safe, its size as
    /// given; never read whole (it goes in slices, `matrix::big_upload`).
    #[test]
    fn a_big_file_is_taken_without_being_read() {
        let file = crate::files::PickedFile::from_bytes("../holiday.mov", "", vec![7; 100]);
        let chosen = chosen(Source::Picked(file.clone())).unwrap();
        assert_eq!(chosen.name, "holiday.mov");
        assert_eq!(chosen.size, 100);
        assert_eq!(chosen.source, Source::Picked(file));
        assert_eq!(format!("{chosen:?}"), "Chosen(100 bytes)");
        assert_eq!(format!("{:?}", chosen.source), "Picked(100 bytes)");
        let refused = prepare_source(&chosen.source, Metadata::Keep, None)
            .err()
            .unwrap()
            .told();
        assert_eq!(refused, "holiday.mov is too large to be read at once");
    }

    /// What a big file's message says comes from its name, the type it was given and
    /// its first bytes; a big picture is sent as a file of its type, never decoded.
    #[test]
    fn a_big_file_is_named_and_typed_from_its_head() {
        assert_eq!(
            big_file_type("film.mkv", "", b"\x1aE\xdf\xa3"),
            "video/x-matroska"
        );
        assert_eq!(big_file_type("notes", "", b"plain words\n"), "text/plain");
        assert_eq!(
            big_file_type("data", "application/x-thing", &[0, 1, 2]),
            "application/x-thing"
        );
        assert_eq!(
            big_file_type("data", "", &[0, 1, 2]),
            "application/octet-stream"
        );
        let mut head = vec![0x89, b'P', b'N', b'G'];
        let picture = big_file(
            "huge.png".into(),
            "image/png".into(),
            crate::files::BIG_FILE + 1,
            &mut head,
            None,
            None,
            None,
        );
        assert_eq!(picture.mime, "image/png");
        assert!(picture.picture.is_none() && picture.video.is_none() && !picture.rewritten);

        // A <= BIG_FILE picture that spilled out of a multi-file browser batch keeps its
        // header dimensions and validated browser thumbnail; a > BIG_FILE picture stays a file.
        let mut full_png = png(1600, 1200);
        let thumb_bytes = png(320, 240);
        let small = BrowserThumbnail {
            bytes: thumb_bytes.into(),
            mime: "image/png",
            width: 320,
            height: 240,
            blurhash: None,
        };
        let spilled = big_file(
            "photo.dat".into(),
            "application/octet-stream".into(),
            crate::files::BIG_FILE,
            &mut full_png,
            None,
            None,
            Some(&small),
        );
        assert_eq!(spilled.mime, "image/png");
        let pic = spilled
            .picture
            .expect("spilled <= BIG_FILE photo stays a picture");
        assert_eq!((pic.width, pic.height), (1600, 1200));
        assert_eq!(
            pic.thumbnail.as_ref().map(|t| (t.width, t.height, t.mime)),
            Some((320, 240, "image/png"))
        );

        let oversized = big_file(
            "huge.png".into(),
            "image/png".into(),
            crate::files::BIG_FILE + 1,
            &mut full_png,
            None,
            None,
            Some(&small),
        );
        assert!(oversized.picture.is_none());
    }

    /// An iPhone's QuickTime video goes as an MP4 on the big files' way too: the brand
    /// in its first bytes rewritten, its name `.mp4`; its size from its boxes, and the
    /// browser's poster and length taking precedence where they are given.
    #[test]
    fn a_big_quicktime_video_becomes_an_mp4_from_its_head() {
        let file = crate::movie::tests::iphone_mov(b"hvc1", true);
        let movie = Movie::read(&file);
        let mut head = file[..64].to_vec();
        let mime = big_file_type("IMG_0042.MOV", "video/quicktime", &head);
        assert_eq!(mime, "video/quicktime");
        let big = big_file(
            "IMG_0042.MOV".into(),
            mime,
            file.len() as u64,
            &mut head,
            movie,
            None,
            None,
        );
        assert_eq!(big.name, "IMG_0042.mp4");
        assert_eq!(big.mime, "video/mp4");
        assert!(big.rewritten);
        assert_eq!(&head[8..12], b"mp42");
        assert_eq!(head[20..], file[20..64]);
        let video = big.video.unwrap();
        assert!(video.width > 0 && video.height > 0);
        // Given by the browser, its figures stand.
        let given = VideoMeta {
            width: 640,
            height: 360,
            duration: None,
            thumbnail: None,
        };
        let mut head = file[..64].to_vec();
        let big = big_file(
            "clip.mov".into(),
            "video/quicktime".into(),
            file.len() as u64,
            &mut head,
            movie,
            Some(&given),
            None,
        );
        let video = big.video.unwrap();
        assert_eq!((video.width, video.height), (640, 360));
        assert_eq!(video.duration, movie.unwrap().duration);
        // Without its boxes it is no movie anyone can vouch for: it stays as it is.
        let mut head = file[..64].to_vec();
        let big = big_file(
            "a.mov".into(),
            "video/quicktime".into(),
            file.len() as u64,
            &mut head,
            None,
            None,
            None,
        );
        assert_eq!(
            (big.name.as_str(), big.mime.as_str()),
            ("a.mov", "video/quicktime")
        );
        assert!(!big.rewritten && big.video.is_none());
        assert_eq!(head, file[..64]);
    }

    #[test]
    fn names_of_files_given_as_bytes_are_made_safe() {
        assert_eq!(bytes_name("holiday.jpg"), "holiday.jpg");
        assert_eq!(bytes_name("../../etc/passwd"), "passwd");
        assert_eq!(bytes_name("C:\\Users\\me\\plan.pdf"), "plan.pdf");
        assert_eq!(bytes_name("a\u{1b}[31m\nb.txt"), "a[31m b.txt");
        assert_eq!(bytes_name("  spaced.txt  "), "spaced.txt");
        for nothing in ["", "   ", "dir/", "..", "."] {
            assert_eq!(bytes_name(nothing), "file", "{nothing:?}");
        }
    }

    #[test]
    fn bytes_become_a_chip_of_their_name_and_size() {
        let file = chosen(bytes("../secret/notes.txt", "text/plain", b"hello")).unwrap();
        assert_eq!((file.name.as_str(), file.size), ("notes.txt", 5));
        assert_eq!(file.path(), None);
        // The source keeps what it was given; only what is shown is cleaned.
        assert!(
            matches!(&file.source, Source::Bytes { name, .. } if name == "../secret/notes.txt")
        );
        // Never the name, nor the content, in a log.
        assert_eq!(format!("{file:?}"), "Chosen(5 bytes)");
        assert_eq!(format!("{:?}", file.source), "Bytes(5 bytes)");
        assert_eq!(
            format!("{:?}", Source::Path("/home/me/secret.pdf".into())),
            "Path"
        );
        assert_eq!(
            format!(
                "{:?}",
                crate::files::Picked::TooLarge {
                    name: "secret.mkv".into(),
                    size: 7
                }
            ),
            "TooLarge(7 bytes)"
        );
        assert_eq!(
            format!("{:?}", crate::files::Picked::Read(file.source)),
            "Read(Bytes(5 bytes))"
        );
    }

    #[test]
    fn bytes_are_prepared_as_a_file_read_from_disk_is() {
        let scratch = Scratch::new("bytes");
        // A picture: its type and size by its content, and a small version.
        let picture = png(1600, 900);
        let prepared = prepare_bytes(
            "large.dat".into(),
            "",
            &picture,
            None,
            None,
            Metadata::Keep,
            None,
        )
        .unwrap();
        assert_eq!(prepared.mime, "image/png");
        assert_eq!(prepared.bytes, picture);
        let size = prepared.picture.as_ref().unwrap();
        assert_eq!((size.width, size.height), (1600, 900));
        let small = size.thumbnail.as_ref().unwrap();
        assert_eq!((small.width, small.height), (800, 450));
        // Read from disk, the same file comes out the same.
        let from_disk =
            prepare(&scratch.file("large.dat", &picture), Metadata::Keep, None).unwrap();
        assert_eq!(from_disk.mime, prepared.mime);
        assert_eq!(
            from_disk.picture.unwrap().thumbnail.unwrap().bytes,
            small.bytes
        );

        let mime = |name: &str, hint: &str, content: &[u8]| {
            let prepared =
                prepare_bytes(name.into(), hint, content, None, None, Metadata::Keep, None)
                    .unwrap();
            assert!(prepared.picture.is_none());
            prepared.mime
        };
        // The name first, as for a file on disk; the type the browser gave only for
        // names this app does not know; then the content.
        assert_eq!(
            mime("a.pdf", "application/x-whatever", b"%PDF"),
            "application/pdf"
        );
        assert_eq!(
            mime("app.js", "text/javascript", b"let a;"),
            "text/javascript"
        );
        assert_eq!(
            mime(
                "data.bin",
                "application/vnd.example+json; charset=utf-8",
                b"{}"
            ),
            "application/vnd.example+json"
        );
        assert_eq!(mime("notes", "", b"plain words"), "text/plain");
        assert_eq!(
            mime("notes", "application/octet-stream", b"words"),
            "text/plain"
        );
        assert_eq!(
            mime(
                "notes",
                "application/octet-stream; charset=binary",
                b"words"
            ),
            "text/plain"
        );
        // A wildcard names no type: never sent as one.
        assert_eq!(mime("notes", "*/*", b"words"), "text/plain");
        assert_eq!(
            mime("blob", "image/*", &[0, 159, 146]),
            "application/octet-stream"
        );
        assert_eq!(
            mime("blob", "*/plain", &[0, 159, 146]),
            "application/octet-stream"
        );
        assert_eq!(
            mime("blob", "not a type", &[0, 159, 146]),
            "application/octet-stream"
        );
        assert_eq!(mime("fake.png", "image/png", b"not a png"), "image/png");

        // The server's limit, as for a file on disk.
        assert_eq!(
            prepare_bytes(
                "big.bin".into(),
                "",
                &[0; 2000],
                None,
                None,
                Metadata::Keep,
                Some(1999)
            )
            .err()
            .unwrap()
            .told(),
            "big.bin is too large: 2.0 kB, the server takes up to 1.9 kB"
        );
        assert!(
            prepare_bytes(
                "big.bin".into(),
                "",
                &[0; 2000],
                None,
                None,
                Metadata::Keep,
                Some(2000)
            )
            .is_ok()
        );

        // Either source, under the name it is shown with; or another.
        let source = bytes("dir/song.ogg", "audio/ogg", b"OggS....");
        assert_eq!(
            prepare_source(&source, Metadata::Keep, None).unwrap().name,
            "song.ogg"
        );
        assert_eq!(
            prepare_source_as(&source, "The voice message".into(), Metadata::Keep, Some(3))
                .err()
                .unwrap()
                .told(),
            "The voice message is too large: 8 B, the server takes up to 3 B"
        );
        let path = scratch.file("x.txt", b"x");
        assert_eq!(
            prepare_source(&Source::Path(path), Metadata::Keep, None)
                .unwrap()
                .name,
            "x.txt"
        );
    }

    /// An avatar from bytes is checked as one from a path is: a picture this app can
    /// read, by its content, within the server's limit.
    #[test]
    fn avatars_from_bytes_must_be_readable_pictures_within_the_limit() {
        let picture = png(64, 40);
        assert_eq!(avatar_type("me.png", &picture, None), Ok("image/png"));
        // Called a picture, typed as one, and none.
        assert_eq!(
            avatar_type("me.png", b"just some text", None).unwrap_err(),
            "me.png is not a supported image"
        );
        // Begins as a picture, but its header does not decode.
        let mut broken = picture[..8].to_vec();
        broken.extend_from_slice(b"this is no header at all");
        assert_eq!(picture_type(&broken), None);
        assert_eq!(
            avatar_type("cut.png", &broken, None).unwrap_err(),
            "cut.png is not a supported image"
        );
        // Larger than the server takes.
        assert_eq!(
            avatar_type("me.png", &picture, Some(100)).unwrap_err(),
            format!(
                "me.png is too large: {}, the server takes up to 100 B",
                human_size_up(picture.len() as u64)
            )
        );
        // Wider than any picture this app decodes, as for a file to send.
        let wide = png(MAX_DECODE_SIDE + 1, 2);
        assert!(avatar_type("wide.png", &wide, None).is_err());
    }

    /// Whether a download of this type is inert: no page that can run script. A check of
    /// its own, apart from [`safe_download_mime`]'s list of what is not, so that a type
    /// added to the app is looked at before it can be downloaded.
    fn inert(mime: &str) -> bool {
        let Some((kind, subtype)) = mime.split_once('/') else {
            return false;
        };
        const MARKUP: [&str; 8] = [
            "html",
            "xhtml",
            "xml",
            "svg",
            "xsl",
            "xslt",
            "javascript",
            "ecmascript",
        ];
        // By its words: "openxmlformats" is no XML that a browser shows.
        let subtype = subtype.to_ascii_lowercase();
        let markup = subtype
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| MARKUP.contains(&word));
        match kind {
            "application" | "audio" | "video" | "image" => !markup,
            "text" => matches!(
                subtype.as_str(),
                "plain" | "csv" | "css" | "markdown" | "calendar"
            ),
            _ => false,
        }
    }

    #[test]
    fn every_type_a_download_can_get_is_inert() {
        assert!(!inert("text/html") && !inert("image/svg+xml") && !inert("text/xsl"));
        assert!(!inert("application/x-javascript") && !inert("multipart/mixed"));
        // Every type by name, for content that is no picture.
        for (extension, _) in BY_EXTENSION {
            let mime = download_mime(&format!("file.{extension}"), b"some text", None);
            assert!(inert(&mime), "{extension}: {mime}");
        }
        // Every type a picture can be read as, whether or not it is read here.
        for format in image::ImageFormat::all() {
            let mime = format.to_mime_type();
            if mime.starts_with("image/") {
                let safe = safe_download_mime(mime.to_owned());
                assert!(inert(&safe), "{format:?}: {safe}");
            }
        }
        // And the pictures that are read here, by what they are.
        assert_eq!(download_mime("x", &png(4, 4), None), "image/png");
        // A sender's audio type of any word, and what is left: text or plain bytes.
        for hint in ["audio/html", "audio/xml", "audio/X-SVG", "audio/ogg"] {
            let mime = download_mime("voice", &[0, 1, 2, 3], Some(hint));
            assert!(inert(&mime), "{hint}: {mime}");
        }
        assert!(inert(&download_mime("notes", b"plain words", None)));
        assert!(inert(&download_mime("blob", &[0, 159, 146, 150], None)));
        assert!(!inert("application/X-JAVASCRIPT"));
    }

    #[test]
    fn video_meta_validation_enforces_bounds_and_fails_open() {
        use std::sync::Arc;

        use crate::files::{BrowserThumbnail, VideoMeta};

        let jpeg: Arc<[u8]> = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10].into();
        let valid = VideoMeta {
            width: 1920,
            height: 1080,
            duration: Some(Duration::from_millis(5_400)),
            thumbnail: Some(BrowserThumbnail {
                width: 800,
                height: 450,
                mime: "image/jpeg",
                bytes: jpeg.clone(),
                blurhash: BlurHash::parse("LEHV6nWB2yk8pyo0adR*.7kCMdnj"),
            }),
        };
        let src = Source::Bytes {
            name: "holiday.mp4".to_owned(),
            mime: "video/mp4".to_owned(),
            data: b"\x00\x00\x00\x18ftypmp42".as_slice().into(),
            video: Some(valid.clone()),
            small: None,
        };
        // Privacy: Debug prints no raw bytes or filenames.
        assert_eq!(format!("{src:?}"), "Bytes(12 bytes)");
        let meta_dbg = format!("{valid:?}");
        assert!(meta_dbg.contains("bytes_len: 6"), "{meta_dbg}");
        assert!(!meta_dbg.contains("255"), "{meta_dbg}");
        assert!(!meta_dbg.contains("LEHV"), "{meta_dbg}");

        let prep = prepare_source(&src, Metadata::Keep, None).unwrap();
        assert_eq!(prep.mime, "video/mp4");
        let vid = prep.video.expect("validated video metadata");
        assert_eq!((vid.width, vid.height), (1920, 1080));
        assert_eq!(vid.duration, Some(Duration::from_millis(5_400)));
        assert!(vid.blurhash.is_some());
        let thumb = vid.thumbnail.expect("poster thumbnail");
        assert_eq!((thumb.width, thumb.height), (800, 450));
        assert_eq!(thumb.mime, "image/jpeg");
        assert_eq!(thumb.bytes, &*jpeg);

        // Zero or oversized video dimensions drop metadata cleanly (fail-open).
        for (w, h) in [(0, 480), (640, 0), (MAX_DECODE_SIDE + 1, 720)] {
            let bad = Source::Bytes {
                name: "bad.mp4".to_owned(),
                mime: "video/mp4".to_owned(),
                data: b"fake".as_slice().into(),
                video: Some(VideoMeta {
                    width: w,
                    height: h,
                    duration: Some(Duration::from_secs(2)),
                    thumbnail: valid.thumbnail.clone(),
                }),
                small: None,
            };
            assert!(
                prepare_source(&bad, Metadata::Keep, None)
                    .unwrap()
                    .video
                    .is_none()
            );
        }

        // Oversized thumbnail dims/bytes or non-JPEG magic drops only the thumbnail;
        // out-of-range duration drops only duration.
        let bad_thumb = Source::Bytes {
            name: "clip.webm".to_owned(),
            mime: "video/webm".to_owned(),
            data: b"webm".as_slice().into(),
            video: Some(VideoMeta {
                width: 1280,
                height: 720,
                duration: Some(Duration::from_secs(400_000)),
                thumbnail: Some(BrowserThumbnail {
                    width: THUMBNAIL.0 + 1,
                    height: 450,
                    mime: "image/jpeg",
                    bytes: jpeg.clone(),
                    blurhash: None,
                }),
            }),
            small: None,
        };
        let prep = prepare_source(&bad_thumb, Metadata::Keep, None).unwrap();
        let vid = prep.video.expect("video dims still kept");
        assert_eq!(vid.duration, None);
        assert!(vid.thumbnail.is_none());

        let bad_magic = Source::Bytes {
            name: "clip.webm".to_owned(),
            mime: "video/webm".to_owned(),
            data: b"webm".as_slice().into(),
            video: Some(VideoMeta {
                width: 640,
                height: 360,
                duration: Some(Duration::ZERO),
                thumbnail: Some(BrowserThumbnail {
                    width: 640,
                    height: 360,
                    mime: "image/jpeg",
                    bytes: b"<html>not jpeg</html>".as_slice().into(),
                    blurhash: None,
                }),
            }),
            small: None,
        };
        let prep = prepare_source(&bad_magic, Metadata::Keep, None).unwrap();
        let vid = prep.video.expect("video dims still kept");
        assert_eq!(vid.duration, None);
        assert!(vid.thumbnail.is_none());

        // A real still image mislabelled as video/mp4 ignores video metadata.
        let spoofed = Source::Bytes {
            name: "photo.mp4".to_owned(),
            mime: "video/mp4".to_owned(),
            data: png(16, 16).into(),
            video: Some(valid),
            small: None,
        };
        let prep = prepare_source(&spoofed, Metadata::Keep, None).unwrap();
        assert_eq!(prep.mime, "image/png");
        assert!(prep.picture.is_some());
        assert!(prep.video.is_none());
    }

    #[test]
    fn an_iphone_mov_goes_as_mp4_without_re_encoding() {
        use crate::files::VideoMeta;
        use crate::movie::tests::{iphone_mov, quicktime_mov};

        // From the browser's picker (as from the Files app on an iPhone): the brand is
        // rewritten, the rest of the file is the same, and it is called .mp4.
        let original = iphone_mov(b"hvc1", true);
        let picked = Source::Bytes {
            name: "IMG_0042.MOV".to_owned(),
            mime: "video/quicktime".to_owned(),
            data: original.clone().into(),
            video: None,
            small: None,
        };
        let prep = prepare_source(&picked, Metadata::Keep, None).unwrap();
        assert_eq!(prep.mime, "video/mp4");
        assert_eq!(prep.name, "IMG_0042.mp4");
        assert_eq!(prep.bytes.len(), original.len());
        assert_eq!(&prep.bytes[8..12], b"mp42");
        assert_eq!(prep.bytes[20..], original[20..]);
        // Its size (turned upright) and length, read from the file.
        let video = prep.video.expect("read from the file");
        assert_eq!((video.width, video.height), (1080, 1920));
        assert_eq!(video.duration, Some(Duration::from_millis(7500)));
        assert!(video.thumbnail.is_none());

        // The browser's own reading of the video wins.
        let with_meta = Source::Bytes {
            name: "clip.mov".to_owned(),
            mime: "video/quicktime".to_owned(),
            data: original.clone().into(),
            video: Some(VideoMeta {
                width: 720,
                height: 1280,
                duration: Some(Duration::from_secs(9)),
                thumbnail: None,
            }),
            small: None,
        };
        let prep = prepare_source(&with_meta, Metadata::Keep, None).unwrap();
        assert_eq!(prep.name, "clip.mp4");
        let video = prep.video.unwrap();
        assert_eq!(
            (video.width, video.height, video.duration),
            (720, 1280, Some(Duration::from_secs(9)))
        );

        // ProRes stays QuickTime, under its own name.
        let prores = Source::Bytes {
            name: "master.mov".to_owned(),
            mime: "video/quicktime".to_owned(),
            data: iphone_mov(b"apcn", false).into(),
            video: None,
            small: None,
        };
        let prep = prepare_source(&prores, Metadata::Keep, None).unwrap();
        assert_eq!(
            (prep.mime.as_str(), prep.name.as_str()),
            ("video/quicktime", "master.mov")
        );
        assert_eq!(&prep.bytes[8..12], b"qt  ");

        // So does H.264 with sound an MP4 does not hold (a camera's PCM): untouched.
        let pcm = quicktime_mov(b"avc1", &[b"sowt"], false);
        let camera = Source::Bytes {
            name: "camera.mov".to_owned(),
            mime: "video/quicktime".to_owned(),
            data: pcm.clone().into(),
            video: None,
            small: None,
        };
        let prep = prepare_source(&camera, Metadata::Keep, None).unwrap();
        assert_eq!(
            (prep.mime.as_str(), prep.name.as_str()),
            ("video/quicktime", "camera.mov")
        );
        assert_eq!(prep.bytes, pcm);
        assert!(prep.video.is_some());

        // Something called .mov that is no movie goes as it is.
        let fake = Source::Bytes {
            name: "notes.mov".to_owned(),
            mime: String::new(),
            data: b"not a movie at all".as_slice().into(),
            video: None,
            small: None,
        };
        let prep = prepare_source(&fake, Metadata::Keep, None).unwrap();
        assert_eq!(
            (prep.mime.as_str(), prep.name.as_str()),
            ("video/quicktime", "notes.mov")
        );
        assert!(prep.video.is_none());
    }

    #[test]
    fn a_mov_name_becomes_mp4() {
        for (name, renamed) in [
            ("IMG_1.MOV", "IMG_1.mp4"),
            ("a.b.mov", "a.b.mp4"),
            ("clip.qt", "clip.mp4"),
            ("clip.QT", "clip.mp4"),
            ("clip.mp4", "clip.mp4"),
            ("movie", "movie"),
            // Only the ending: a hidden file's name, kept.
            (".mov", ".mov"),
            (".QT", ".QT"),
        ] {
            assert_eq!(mp4_name(name.to_owned()), renamed);
        }
    }

    #[test]
    fn a_qt_file_goes_as_a_mov_does() {
        use crate::movie::tests::iphone_mov;

        // Searched by halving: the table must stay in order.
        assert!(BY_EXTENSION.is_sorted_by_key(|(extension, _)| *extension));
        assert_eq!(mime_type("old.qt", b"", None), "video/quicktime");
        assert_eq!(mime_type("OLD.QT", b"", None), "video/quicktime");
        // From the terminal, by its path: an MP4 made of it, or QuickTime as it is.
        let scratch = Scratch::new("upload-qt");
        let h264 = scratch.file("clip.qt", &iphone_mov(b"avc1", false));
        let prep = prepare_source(&Source::Path(h264), Metadata::Keep, None).unwrap();
        assert_eq!(
            (prep.mime.as_str(), prep.name.as_str()),
            ("video/mp4", "clip.mp4")
        );
        assert_eq!(&prep.bytes[8..12], b"mp42");
        let prores = scratch.file("master.qt", &iphone_mov(b"apcn", false));
        let prep = prepare_source(&Source::Path(prores), Metadata::Keep, None).unwrap();
        assert_eq!(
            (prep.mime.as_str(), prep.name.as_str()),
            ("video/quicktime", "master.qt")
        );
    }

    /// An `.m4v` is an MP4 by another name: it goes as a video, with its size and
    /// length, as an `.mp4` does (and keeps its name).
    #[test]
    fn an_m4v_file_goes_as_a_video() {
        use crate::movie::tests::iphone_mov;

        assert_eq!(mime_type("clip.m4v", b"", None), "video/mp4");
        assert_eq!(mime_type("CLIP.M4V", b"", None), "video/mp4");
        let scratch = Scratch::new("upload-m4v");
        let h264 = scratch.file("clip.m4v", &iphone_mov(b"avc1", false));
        let prep = prepare_source(&Source::Path(h264), Metadata::Keep, None).unwrap();
        assert_eq!(
            (prep.mime.as_str(), prep.name.as_str()),
            ("video/mp4", "clip.m4v")
        );
        assert!(prep.video.is_some());
        // Picked in a browser that says nothing of its type.
        let picked = Source::Bytes {
            name: "clip.m4v".to_owned(),
            mime: String::new(),
            data: iphone_mov(b"avc1", false).into(),
            video: None,
            small: None,
        };
        let prep = prepare_source(&picked, Metadata::Keep, None).unwrap();
        assert_eq!(prep.mime, "video/mp4");
        assert!(prep.video.is_some());
    }

    #[test]
    fn a_length_the_browser_could_not_tell_is_the_files() {
        use std::sync::Arc;

        use crate::files::{BrowserThumbnail, VideoMeta};
        use crate::movie::tests::iphone_mov;

        let jpeg: Arc<[u8]> = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10].into();
        let meta = |duration| VideoMeta {
            width: 720,
            height: 1280,
            duration,
            thumbnail: Some(BrowserThumbnail {
                width: 338,
                height: 600,
                mime: "image/jpeg",
                bytes: jpeg.clone(),
                blurhash: None,
            }),
        };
        let picked = |data: Vec<u8>, duration| Source::Bytes {
            name: "IMG_0042.MOV".to_owned(),
            mime: "video/quicktime".to_owned(),
            data: data.into(),
            video: Some(meta(duration)),
            small: None,
        };
        // The browser's size and small picture, the file's length (7.5 s).
        let prep = prepare_source(
            &picked(iphone_mov(b"hvc1", true), None),
            Metadata::Keep,
            None,
        )
        .unwrap();
        let video = prep.video.unwrap();
        assert_eq!(
            (video.width, video.height, video.duration),
            (720, 1280, Some(Duration::from_millis(7500)))
        );
        assert_eq!(
            video.thumbnail.map(|small| small.bytes),
            Some(jpeg.to_vec())
        );
        // A length the browser told wins.
        let told = Some(Duration::from_secs(9));
        let prep = prepare_source(
            &picked(iphone_mov(b"hvc1", true), told),
            Metadata::Keep,
            None,
        )
        .unwrap();
        assert_eq!(prep.video.unwrap().duration, told);
        // A file whose length is not to be read: none.
        let prep =
            prepare_source(&picked(b"not a movie".to_vec(), None), Metadata::Keep, None).unwrap();
        let video = prep.video.unwrap();
        assert_eq!((video.width, video.duration), (720, None));
    }

    /// A PNG whose header says `width`×`height` (RGB), with no pixels after it: what a
    /// header read takes for a picture of that size, without a picture's memory.
    fn png_header_only(width: u32, height: u32) -> Vec<u8> {
        fn crc(bytes: &[u8]) -> u32 {
            let mut crc = !0_u32;
            for &byte in bytes {
                crc ^= u32::from(byte);
                for _ in 0..8 {
                    crc = if crc & 1 == 1 {
                        (crc >> 1) ^ 0xedb8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            !crc
        }
        fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let start = out.len();
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            let sum = crc(&out[start..]);
            out.extend_from_slice(&sum.to_be_bytes());
        }
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        // 8 bits, RGB, deflate, no filter method beyond the standard, not interlaced.
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &ihdr);
        chunk(
            &mut out,
            b"IDAT",
            &[0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01],
        );
        chunk(&mut out, b"IEND", &[]);
        out
    }

    /// A small version as the browser hands one over: JPEG by its first bytes.
    fn browser_jpeg(width: u32, height: u32, len: usize) -> BrowserThumbnail {
        let mut bytes = vec![0xff, 0xd8, 0xff, 0xe0];
        bytes.resize(len.max(4), 0);
        BrowserThumbnail {
            width,
            height,
            mime: "image/jpeg",
            bytes: bytes.into(),
            blurhash: BlurHash::parse("LlMF%n00%#MwS|WCWEM{R*bbWBbH"),
        }
    }

    /// A JPEG that would take more memory to decode than a picture may (768 MiB here, for a
    /// file of 300 bytes) is sent as it is, without a small version.
    #[test]
    fn a_jpeg_that_takes_too_much_memory_is_sent_without_a_small_version() {
        let jpeg = |side, data| {
            let one_each: &[&[u8]] = &[&[1], &[2], &[3]];
            let factors = &[0x11; 3];
            crate::images::testing::made_up_jpeg(0xC0, (side, side), factors, one_each, data)
        };
        let format = image::ImageFormat::Jpeg;
        let large = picture(&jpeg(8192, 8), format, true).unwrap();
        assert_eq!((large.width, large.height), (8192, 8192));
        assert!(large.thumbnail.is_none() && large.blurhash.is_none());
        let usual = picture(&jpeg(1600, 200 * 200 / 4), format, true).unwrap();
        assert_eq!((usual.width, usual.height), (1600, 1600));
        assert!(usual.thumbnail.is_some() && usual.blurhash.is_some());
    }

    /// The blurred preview is made of the pixels decoded for the small version, turned
    /// upright as they are, and whether or not that version is worth sending; a picture
    /// that is its own small version is not decoded for it.
    #[test]
    fn a_picture_made_smaller_to_send_gets_a_blurred_preview() {
        let made = |bytes: Vec<u8>| {
            prepared(
                "a.png".to_owned(),
                bytes,
                None,
                None,
                Small::Decode,
                Metadata::Keep,
            )
            .unwrap()
            .picture
            .unwrap()
        };
        let shape = |picture: &Picture| {
            let hash = picture.blurhash.as_ref()?;
            hash.as_str().chars().next()
        };
        // 4 by 3 waves, and 3 by 4 for one higher than wide.
        assert_eq!(shape(&made(png(1200, 700))), Some('L'));
        assert_eq!(shape(&made(png(700, 1200))), Some('T'));
        let wanted = BlurHash::of(&crate::images::demo_picture(1200, 700).thumbnail(800, 600));
        assert_eq!(made(png(1200, 700)).blurhash, wanted);
        // One colour compresses so well that a small version saves nothing.
        let mut flat = Vec::new();
        image::DynamicImage::ImageLuma8(image::GrayImage::new(1200, 700))
            .write_to(&mut Cursor::new(&mut flat), image::ImageFormat::Png)
            .unwrap();
        let flat = made(flat);
        assert!(flat.thumbnail.is_none());
        assert_eq!(shape(&flat), Some('L'));
        assert_eq!(shape(&made(png(400, 300))), None);
    }

    /// In the browser a picture is never decoded for its small version: a phone's
    /// photo would take its whole pixel size in wasm memory, which never shrinks. It
    /// goes with its size, and with the browser's small version where there is one.
    #[test]
    fn the_browser_never_decodes_a_picture_to_send() {
        assert!(matches!(Small::for_bytes(None, false), Small::Given(None)));
        assert!(matches!(Small::for_bytes(None, true), Small::Decode));
        let given = browser_jpeg(800, 466, 2_000);
        assert!(matches!(
            Small::for_bytes(Some(&given), true),
            Small::Given(Some(_))
        ));

        let large = png(1200, 700);
        // Natively: decoded here, a small version made.
        let made = prepared(
            "a.png".to_owned(),
            large.clone(),
            None,
            None,
            Small::Decode,
            Metadata::Keep,
        )
        .unwrap();
        let picture = made.picture.unwrap();
        assert_eq!((picture.width, picture.height), (1200, 700));
        assert!(picture.thumbnail.is_some());
        assert!(picture.blurhash.is_some());
        // Not decoded: the size from the header, no small version.
        let header_only = prepared(
            "a.png".to_owned(),
            large.clone(),
            None,
            None,
            Small::Given(None),
            Metadata::Keep,
        )
        .unwrap();
        assert_eq!(header_only.mime, "image/png");
        let picture = header_only.picture.unwrap();
        assert_eq!((picture.width, picture.height), (1200, 700));
        assert!(picture.thumbnail.is_none());
        assert!(picture.blurhash.is_none());
        // The browser's small version goes along as it was made.
        let with_small = prepared(
            "a.png".to_owned(),
            large,
            None,
            None,
            Small::Given(Some(&given)),
            Metadata::Keep,
        )
        .unwrap();
        let picture = with_small.picture.unwrap();
        assert_eq!(picture.blurhash, given.blurhash);
        let small = picture.thumbnail.unwrap();
        assert_eq!(
            (small.width, small.height, small.mime, small.bytes.len()),
            (800, 466, "image/jpeg", 2_000)
        );
    }

    /// The browser's small version of a picture is checked as a video's poster is, and
    /// goes only if it saves anything; a picture small enough is its own.
    #[test]
    fn a_small_version_from_the_browser_is_checked() {
        let large = png(1200, 700);
        let kept = |small: &BrowserThumbnail| {
            prepared(
                "a.png".to_owned(),
                large.clone(),
                None,
                None,
                Small::Given(Some(small)),
                Metadata::Keep,
            )
            .unwrap()
            .picture
            .map(|picture| {
                // Its blurred preview counts where it is one of the kind, worth sending
                // itself or not.
                assert_eq!(picture.blurhash.is_some(), small.within_bounds());
                picture.thumbnail.is_some()
            })
            .unwrap()
        };
        assert!(kept(&browser_jpeg(800, 466, 2_000)));
        // Outside the box, empty, too large, or not the type it says.
        assert!(!kept(&browser_jpeg(THUMBNAIL.0 + 1, 466, 2_000)));
        assert!(!kept(&browser_jpeg(0, 466, 2_000)));
        assert!(!kept(&BrowserThumbnail {
            bytes: Vec::new().into(),
            ..browser_jpeg(800, 466, 2_000)
        }));
        assert!(!kept(&browser_jpeg(
            800,
            466,
            MAX_VIDEO_THUMBNAIL_BYTES + 1
        )));
        assert!(!kept(&BrowserThumbnail {
            mime: "image/png",
            ..browser_jpeg(800, 466, 2_000)
        }));
        assert!(!kept(&BrowserThumbnail {
            mime: "image/webp",
            ..browser_jpeg(800, 466, 2_000)
        }));
        // No smaller than the picture itself: not worth sending along.
        assert!(!kept(&browser_jpeg(800, 466, large.len())));
        // A picture that fits the box is its own small version.
        let fits = prepared(
            "b.png".to_owned(),
            png(400, 300),
            None,
            None,
            Small::Given(Some(&browser_jpeg(400, 300, 100))),
            Metadata::Keep,
        )
        .unwrap();
        let fits = fits.picture.unwrap();
        assert!(fits.thumbnail.is_none() && fits.blurhash.is_none());
        // Through the source the browser hands over.
        let source = Source::Bytes {
            name: "c.png".to_owned(),
            mime: "image/png".to_owned(),
            data: png(1200, 700).into(),
            video: None,
            small: Some(browser_jpeg(800, 466, 2_000)),
        };
        let small = prepare_source(&source, Metadata::Keep, None)
            .unwrap()
            .picture
            .unwrap()
            .thumbnail
            .unwrap();
        assert_eq!((small.width, small.height), (800, 466));
    }

    /// What the browser makes a small version at: read from the header alone, only for
    /// a picture sent as one, larger than the box and within what the browser decodes.
    #[test]
    fn the_small_version_box_comes_from_the_header() {
        assert_eq!(
            small_version_box(&png(1200, 700)),
            Some(SmallVersionBox {
                width: 800,
                height: 466,
                original: (1200, 700),
                alpha: true,
            })
        );
        let mut jpeg = Vec::new();
        crate::images::demo_picture(600, 1200)
            .to_rgb8()
            .write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(
                &mut jpeg, 80,
            ))
            .unwrap();
        assert_eq!(
            small_version_box(&jpeg),
            Some(SmallVersionBox {
                width: 300,
                height: 600,
                original: (600, 1200),
                alpha: false,
            })
        );
        // Its own small version, or no picture at all.
        assert_eq!(small_version_box(&png(800, 600)), None);
        assert_eq!(small_version_box(b"just some text"), None);
        // A 48 MP photo (8064×6048): its header alone, the box as for any.
        assert_eq!(
            small_version_box(&png_header_only(8064, 6048)),
            Some(SmallVersionBox {
                width: 800,
                height: 600,
                original: (8064, 6048),
                alpha: false,
            })
        );
        // Beyond what the browser decodes outside wasm memory (50 MP): none.
        assert_eq!(small_version_box(&png_header_only(8192, 6400)), None);

        // A photo taken with the camera on its side: the box as it is meant to be seen.
        assert_eq!(
            small_version_box(&turned(&jpeg_of(1200, 700))),
            Some(SmallVersionBox {
                width: 350,
                height: 600,
                original: (700, 1200),
                alpha: false,
            })
        );

        // A GIF is decoded as far as its first frame reaches, past its screen if so: a
        // small screen with a frame beyond 50 MP has none.
        use crate::images::testing::gif_with_frame;
        assert_eq!(
            small_version_box(&gif_with_frame((1000, 1000), (0, 0), (1000, 1000))),
            Some(SmallVersionBox {
                width: 600,
                height: 600,
                original: (1000, 1000),
                alpha: true,
            })
        );
        assert_eq!(
            small_version_box(&gif_with_frame((1000, 1000), (0, 0), (16_000, 16_000))),
            None
        );
    }

    /// A JPEG of `width`×`height`, as a camera might store it.
    fn jpeg_of(width: u32, height: u32) -> Vec<u8> {
        let mut jpeg = Vec::new();
        crate::images::demo_picture(width, height)
            .to_rgb8()
            .write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(
                &mut jpeg, 80,
            ))
            .unwrap();
        jpeg
    }

    /// `jpeg` with an EXIF note that it is to be turned by 90 degrees to be seen.
    fn turned(jpeg: &[u8]) -> Vec<u8> {
        let mut turned = jpeg[..2].to_vec();
        turned.extend(b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0");
        turned.extend(b"\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0");
        turned.extend(&jpeg[2..]);
        turned
    }

    /// For the files of programs: the bytes say what a file is, and its name nothing.
    #[test]
    fn a_file_whose_type_is_known_is_that_whatever_its_name_says() {
        let known = |name: &str, bytes: &[u8]| {
            let mime = crate::agent::filetype::of(bytes).mime;
            prepare_known(name.to_owned(), mime, bytes.to_vec(), Metadata::Keep, None).unwrap()
        };
        let large = png(1200, 700);
        let made = known("notes.txt", &large);
        assert_eq!((made.mime.as_str(), &made.bytes), ("image/png", &large));
        let picture = made.picture.unwrap();
        assert_eq!((picture.width, picture.height), (1200, 700));
        assert!(picture.thumbnail.is_some() && picture.blurhash.is_some());
        // The app asks the name of what it cannot read as a picture; here it is not
        // asked.
        for name in ["a.png", "a.html", "a.svg", "a.mp4"] {
            let made = known(name, b"<svg onload='x'/> just text");
            assert_eq!(made.mime, "text/plain", "{name}");
            assert!(made.picture.is_none() && made.video.is_none());
        }
        // One that is larger than the server takes is refused by the same words.
        let refused = prepare_known(
            "a.txt".into(),
            "text/plain",
            vec![b'x'; 20],
            Metadata::Keep,
            Some(10),
        );
        assert!(refused.is_err_and(|why| why.told().contains("a.txt is too large")));
    }

    /// What a camera wrote into a photo goes out with it, from the app and from an
    /// agent; the small version made here has none of it. (Said in docs/SETTINGS.md,
    /// "Picture metadata", and in docs/AUTOMATION.md: to be changed there too, should this
    /// change.)
    #[test]
    fn a_photo_is_sent_with_what_its_camera_wrote_into_it() {
        let photo = turned(&jpeg_of(1200, 700));
        let holds = |bytes: &[u8]| bytes.windows(6).any(|part| part == b"Exif\0\0");
        assert!(holds(&photo));
        let from_app = prepared(
            "a.jpg".to_owned(),
            photo.clone(),
            None,
            None,
            Small::Decode,
            Metadata::Keep,
        )
        .unwrap();
        let from_agent = prepare_known(
            "a.jpg".to_owned(),
            "image/jpeg",
            photo.clone(),
            Metadata::Keep,
            None,
        )
        .unwrap();
        for made in [from_app, from_agent] {
            assert_eq!(made.bytes, photo);
            let picture = made.picture.unwrap();
            assert_eq!((picture.width, picture.height), (700, 1200));
            assert!(!holds(&picture.thumbnail.expect("a small version").bytes));
        }
    }

    /// A JPEG's size is read in place, without the decoder (which copies the whole file
    /// first), and comes out as the decoder's: turned as it is meant to be seen, and
    /// none beyond the bounds or without a frame.
    #[test]
    fn a_jpegs_size_is_read_in_place_as_its_decoder_reads_it() {
        use image::ImageFormat::Jpeg;
        let shown = |bytes: &[u8]| size(bytes, Jpeg).map(|size| (size.shown, size.alpha));
        let decoder = |bytes: &[u8]| header(bytes, Jpeg).map(|header| (header.shown, false));
        for jpeg in [
            jpeg_of(40, 20),
            turned(&jpeg_of(40, 20)),
            jpeg_of(1200, 700),
        ] {
            assert!(shown(&jpeg).is_some());
            assert_eq!(shown(&jpeg), decoder(&jpeg));
        }
        assert_eq!(shown(&turned(&jpeg_of(40, 20))), Some(((20, 40), false)));
        // A frame wider than any picture shown, by its header.
        let mut wide = jpeg_of(40, 20);
        let frame = wide
            .windows(2)
            .position(|marker| marker == [0xff, 0xc0])
            .unwrap();
        wide[frame + 7..frame + 9].copy_from_slice(&(MAX_DECODE_SIDE as u16 + 1).to_be_bytes());
        assert_eq!(shown(&wide), None);
        assert_eq!(decoder(&wide), None);
        // Cut before its frame, or not a JPEG: nothing.
        assert_eq!(shown(&jpeg_of(40, 20)[..frame]), None);
        assert_eq!(shown(b"\xff\xd8 not much"), None);
    }

    #[test]
    fn big_file_keeps_unparseable_spilled_heic_as_image_up_to_big_file_and_file_above() {
        // Minimal ISO-BMFF `ftypheic` box: image 0.25's guess_format does not parse HEIC,
        // yet <= BIG_FILE spilled photos must still go as `m.image` (matching in-memory).
        let mut heic_head = b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00mif1heic".to_vec();
        let mime = big_file_type("IMG_0001.heic", "image/heic", &heic_head);
        assert_eq!(mime, "image/heic");

        let spilled = big_file(
            "IMG_0001.heic".to_owned(),
            mime.clone(),
            6 * 1000 * 1000,
            &mut heic_head,
            None,
            None,
            None,
        );
        assert!(spilled.is_image, "spilled <= BIG_FILE HEIC must be m.image");
        assert!(spilled.picture.is_none());

        let huge = big_file(
            "IMG_0001.heic".to_owned(),
            mime,
            crate::files::BIG_FILE + 1,
            &mut heic_head,
            None,
            None,
            None,
        );
        assert!(!huge.is_image, "> BIG_FILE HEIC must remain m.file");
        assert!(huge.picture.is_none());
    }

    /// Discriminates `uploads N5`: a truncated VP8X extended WebP whose trailing EXIF chunk
    /// sits past the 256 KiB prefix returns `HeaderIncomplete` (even though `imagesize`
    /// reads the VP8X canvas dimensions), while already-small images return `FitsBox` and
    /// unsupported/corrupt/oversized files return `Unsupported`.
    #[test]
    fn probe_small_version_box_classifies_vp8x_incomplete_fits_and_unsupported() {
        // Build a valid 1000×800 lossless WebP, then wrap its VP8L chunk in a VP8X
        // container advertising an EXIF chunk at the end.
        let mut raw_webp = Vec::new();
        let img = image::RgbaImage::from_pixel(1000, 800, image::Rgba([20, 40, 60, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut raw_webp), image::ImageFormat::WebP)
            .unwrap();
        assert_eq!(&raw_webp[..4], b"RIFF");
        assert_eq!(&raw_webp[8..12], b"WEBP");
        let vp8_chunk = &raw_webp[12..];

        // Minimal valid little-endian TIFF EXIF chunk (Orientation = 1).
        let exif_payload: &[u8] = &[
            b'I', b'I', 42, 0, 8, 0, 0, 0, // TIFF header, IFD0 at 8
            1, 0, // 1 entry
            0x12, 0x01, // tag 0x0112 (Orientation)
            3, 0, // SHORT
            1, 0, 0, 0, // count 1
            1, 0, 0, 0, // value 1
            0, 0, 0, 0, // next IFD = 0
        ];
        let mut body = Vec::new();
        // VP8X chunk: flags = 0x08 (EXIF) | 0x10 (alpha), canvas 1000×800 (stored minus 1).
        body.extend_from_slice(b"VP8X");
        body.extend_from_slice(&10u32.to_le_bytes());
        body.push(0x08 | 0x10);
        body.extend_from_slice(&[0, 0, 0]);
        body.extend_from_slice(&999u32.to_le_bytes()[..3]);
        body.extend_from_slice(&799u32.to_le_bytes()[..3]);
        body.extend_from_slice(vp8_chunk);
        if body.len() % 2 == 1 {
            body.push(0);
        }
        let exif_offset = 12 + body.len();
        body.extend_from_slice(b"EXIF");
        body.extend_from_slice(&(exif_payload.len() as u32).to_le_bytes());
        body.extend_from_slice(exif_payload);

        let mut vp8x = Vec::with_capacity(12 + body.len());
        vp8x.extend_from_slice(b"RIFF");
        vp8x.extend_from_slice(&((4 + body.len()) as u32).to_le_bytes());
        vp8x.extend_from_slice(b"WEBP");
        vp8x.extend_from_slice(&body);

        // Truncated right before the trailing EXIF chunk: `imagesize` parses VP8X (1000×800),
        // but `image-webp` cannot find EXIF -> MUST return `HeaderIncomplete` (triggers retry).
        let prefix = &vp8x[..exif_offset];
        assert!(crate::images::check_browser_bitmap_header(prefix).is_ok());
        assert_eq!(
            probe_small_version_box(prefix, vp8x.len() as u64),
            SmallVersionProbe::HeaderIncomplete
        );
        // Full VP8X bytes resolve to NeedsResize(750×600).
        assert_eq!(
            probe_small_version_box(&vp8x, vp8x.len() as u64),
            SmallVersionProbe::NeedsResize(SmallVersionBox {
                width: 750,
                height: 600,
                original: (1000, 800),
                alpha: true,
            })
        );

        // JPEG cut before SOF returns HeaderIncomplete on prefix, NeedsResize on full bytes.
        let large_jpg = jpeg_of(1200, 900);
        let sof = large_jpg
            .windows(2)
            .position(|m| m == [0xff, 0xc0])
            .unwrap();
        assert_eq!(
            probe_small_version_box(&large_jpg[..sof], large_jpg.len() as u64),
            SmallVersionProbe::HeaderIncomplete
        );
        assert!(matches!(
            probe_small_version_box(&large_jpg, large_jpg.len() as u64),
            SmallVersionProbe::NeedsResize(_)
        ));

        // R3-12: PNG with > 256 KiB of ancillary chunks (iTXt/ICC/C2PA) before IDAT returns
        // HeaderIncomplete on the 256 KiB prefix and NeedsResize on the full file.
        let mut big_png = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            1000,
            800,
            image::Rgba([10, 20, 30, 255]),
        ))
        .write_to(&mut Cursor::new(&mut big_png), image::ImageFormat::Png)
        .unwrap();
        let idat_pos = big_png.windows(4).position(|w| w == b"IDAT").unwrap() - 4;
        let pad_payload = vec![b'a'; 270_000];
        let mut padded_png = Vec::with_capacity(big_png.len() + pad_payload.len() + 12);
        padded_png.extend_from_slice(&big_png[..idat_pos]);
        padded_png.extend_from_slice(&(pad_payload.len() as u32).to_be_bytes());
        padded_png.extend_from_slice(b"tEXt");
        padded_png.extend_from_slice(&pad_payload);
        // Compute valid CRC-32 over chunk type + payload so `png` accepts the full file.
        let mut crc: u32 = 0xffff_ffff;
        for &b in b"tEXt".iter().chain(pad_payload.iter()) {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        padded_png.extend_from_slice(&(!crc).to_be_bytes());
        padded_png.extend_from_slice(&big_png[idat_pos..]);
        assert_eq!(
            probe_small_version_box(&padded_png[..256 * 1024], padded_png.len() as u64),
            SmallVersionProbe::HeaderIncomplete
        );
        assert!(matches!(
            probe_small_version_box(&padded_png, padded_png.len() as u64),
            SmallVersionProbe::NeedsResize(SmallVersionBox {
                width: 750,
                height: 600,
                ..
            })
        ));

        // Already-small image returns FitsBox (no retry).
        let small_jpg = jpeg_of(400, 300);
        assert_eq!(
            probe_small_version_box(&small_jpg, small_jpg.len() as u64),
            SmallVersionProbe::FitsBox
        );

        // Non-image, corrupt, and decompression-bomb headers return Unsupported (no retry).
        assert_eq!(
            probe_small_version_box(b"%PDF-1.7 fake document", 1_000_000),
            SmallVersionProbe::Unsupported
        );
        let mut bomb = Vec::new();
        bomb.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        bomb.extend_from_slice(&13u32.to_be_bytes());
        bomb.extend_from_slice(b"IHDR");
        bomb.extend_from_slice(&20_000u32.to_be_bytes());
        bomb.extend_from_slice(&20_000u32.to_be_bytes());
        bomb.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            probe_small_version_box(&bomb, 1_000_000),
            SmallVersionProbe::Unsupported
        );
    }

    // ----- the metadata of pictures (`remove_picture_metadata`) -----------------------

    use image::ImageFormat;

    use crate::picture_metadata::tests::{full, heic, tells};

    const CLEANABLE: [ImageFormat; 5] = [
        ImageFormat::Jpeg,
        ImageFormat::Png,
        ImageFormat::WebP,
        ImageFormat::Gif,
        ImageFormat::Bmp,
    ];

    fn in_memory(name: &str, mime: &str, data: &[u8]) -> Source {
        Source::Bytes {
            name: name.to_owned(),
            mime: mime.to_owned(),
            data: data.into(),
            video: None,
            small: None,
        }
    }

    /// Pictures whose metadata cannot be removed, by their bytes, their name or their type
    /// alone: each of them would go out as a plain file if nobody looked.
    pub(crate) fn uncleanable() -> Vec<(&'static str, &'static str, Vec<u8>)> {
        let damaged = full(ImageFormat::Jpeg, 6);
        let damaged = damaged[..damaged.len() / 2].to_vec();
        vec![
            ("IMG_1.heic", "image/heic", heic()),
            ("nothing says so", "", heic()),
            ("IMG_2.avif", "", b"\0\0\0\x14ftypavif\0\0\0\0avif".to_vec()),
            ("scan.tif", "image/tiff", b"II*\0\x08\0\0\0 SECRET".to_vec()),
            ("IMG_3.DNG", "", b"MM\0*\0\0\0\x08 SECRET".to_vec()),
            ("raw", "", b"II*\0\x08\0\0\0 SECRET".to_vec()),
            ("new.jxl", "", b"\xff\x0a SECRET".to_vec()),
            (
                "drawing.svg",
                "image/svg+xml",
                b"<svg><!-- SECRET --></svg>".to_vec(),
            ),
            ("drawing", "", b"<?xml version=\"1.0\"?><svg/>".to_vec()),
            (
                "by its name.nef",
                "application/octet-stream",
                b"SECRET".to_vec(),
            ),
            ("by its type", "image/x-new", b"SECRET".to_vec()),
            ("damaged.jpg", "image/jpeg", damaged),
        ]
    }

    /// With the setting off not one byte of any file changes, whatever way it comes, and
    /// what cannot be cleaned goes as it always did.
    #[test]
    fn with_picture_metadata_kept_every_file_goes_as_it_is() {
        let scratch = Scratch::new("metadata-kept");
        let mut files: Vec<(String, String, Vec<u8>)> = CLEANABLE
            .iter()
            .map(|format| {
                let ending = format.extensions_str()[0];
                let mime = format.to_mime_type().to_owned();
                (format!("photo.{ending}"), mime, full(*format, 6))
            })
            .collect();
        for (name, mime, bytes) in uncleanable() {
            files.push((name.to_owned(), mime.to_owned(), bytes));
        }
        files.push((
            "notes.txt".into(),
            "text/plain".into(),
            b"GPS notes".to_vec(),
        ));
        for (name, mime, bytes) in files {
            let source = in_memory(&name, &mime, &bytes);
            let sent = prepare_source(&source, Metadata::Keep, None).unwrap();
            assert_eq!(sent.bytes, bytes, "{name}");
            let sent = prepare(&scratch.file(&name, &bytes), Metadata::Keep, None).unwrap();
            assert_eq!(sent.bytes, bytes, "{name}");
            let sent =
                prepare_known(name.clone(), "a/b", bytes.clone(), Metadata::Keep, None).unwrap();
            assert_eq!(sent.bytes, bytes, "{name}");
        }
    }

    /// With the setting on a picture goes without them, by every way it can come, and all
    /// that is said of it is of the clean file: its type, its size as it is shown.
    #[test]
    fn with_picture_metadata_removed_a_picture_goes_clean_by_every_way() {
        let scratch = Scratch::new("metadata-removed");
        for format in CLEANABLE {
            let bytes = full(format, 6);
            assert!(tells(&bytes));
            let name = format!("photo.{}", format.extensions_str()[0]);
            let clean = picture_metadata::clean(&name, None, bytes.clone()).unwrap();
            let kept = prepare_source(&in_memory(&name, "", &bytes), Metadata::Keep, None).unwrap();
            let path = scratch.file(&name, &bytes);
            let ways = [
                prepare_source(&in_memory(&name, "", &bytes), Metadata::Remove, None),
                // A name or a type that says otherwise changes nothing.
                prepare_source(
                    &in_memory("notes.txt", "text/plain", &bytes),
                    Metadata::Remove,
                    None,
                ),
                prepare_source(&path.clone().into(), Metadata::Remove, None),
                prepare(&path, Metadata::Remove, None),
                prepare_with_progress(&path, Metadata::Remove, None, || true, |_| true, || true),
                prepare_known(
                    name.clone(),
                    format.to_mime_type(),
                    bytes.clone(),
                    Metadata::Remove,
                    None,
                ),
            ];
            for sent in ways {
                let sent = sent.unwrap();
                assert!(!tells(&sent.bytes), "{format:?}");
                assert_eq!(sent.bytes, clean, "{format:?}");
                assert_eq!(sent.mime, format.to_mime_type());
                let size = |sent: &Prepared| sent.picture.as_ref().map(|p| (p.width, p.height));
                assert!(size(&sent).is_some());
                assert_eq!(size(&sent), size(&kept), "{format:?}");
            }
        }
    }

    /// What cannot be cleaned is refused before it can become a plain file, by every way,
    /// and the words say what to do; other files are not looked into.
    #[test]
    fn with_picture_metadata_removed_no_picture_goes_uncleaned() {
        let scratch = Scratch::new("metadata-refused");
        for (name, mime, bytes) in uncleanable() {
            let source = in_memory(name, mime, &bytes);
            let mut ways = vec![
                prepare_source(&source, Metadata::Remove, None),
                prepare_source_with_progress(
                    &source,
                    Metadata::Remove,
                    None,
                    || true,
                    |_| true,
                    || true,
                ),
                prepare_known(name.to_owned(), mime, bytes.clone(), Metadata::Remove, None),
            ];
            // A file on the disk has no type but what its name says.
            if name != "by its type" {
                let path = scratch.file(name, &bytes);
                ways.push(prepare(&path, Metadata::Remove, None));
                let looked = can_be_cleaned(&path, None, || true, |_| true);
                assert_eq!(looked, Err(NotReady::Metadata(name.to_owned())));
            }
            for refused in ways {
                let refused = refused.err().expect(name);
                assert_eq!(refused, NotReady::Metadata(name.to_owned()));
                assert_eq!(
                    refused.told(),
                    format!(
                        "Not sent, its metadata could not be removed: {name}. Turn off \
                         Remove picture metadata to send it as it is"
                    )
                );
            }
            assert_eq!(
                bytes_can_be_cleaned(&source),
                Err(NotReady::Metadata(name.to_owned()))
            );
        }
        // A video holds the place it was taken at too: it is no picture, and goes as it is.
        for (name, mime, bytes) in [
            (
                "notes.txt",
                "text/plain",
                &b"BM is no picture, nor is GPS"[..],
            ),
            (
                "clip.mp4",
                "video/mp4",
                b"\0\0\0\x14ftypisom\0\0\0\0isom GPS",
            ),
        ] {
            let source = in_memory(name, mime, bytes);
            let sent = prepare_source(&source, Metadata::Remove, None).unwrap();
            assert_eq!(sent.bytes, bytes);
            assert_eq!(bytes_can_be_cleaned(&source), Ok(()));
        }
    }

    /// The blurred preview and the small version are of the picture that goes: turned as
    /// it is shown, and not larger than it.
    #[test]
    fn the_small_version_of_a_cleaned_picture_is_turned_as_the_picture_is() {
        let mut photo = Vec::new();
        crate::images::demo_picture(1200, 900)
            .write_to(&mut Cursor::new(&mut photo), ImageFormat::Jpeg)
            .unwrap();
        // The camera's block, from a picture that has one: it is turned by a quarter.
        let turned = full(ImageFormat::Jpeg, 6);
        let at = turned
            .windows(6)
            .position(|part| part == b"Exif\0\0")
            .unwrap()
            - 4;
        let length = usize::from(u16::from_be_bytes([turned[at + 2], turned[at + 3]]));
        photo.splice(2..2, turned[at..at + 2 + length].iter().copied());
        let sent = prepare_bytes(
            "photo.jpg".into(),
            "image/jpeg",
            &photo,
            None,
            None,
            Metadata::Remove,
            None,
        )
        .unwrap();
        assert!(tells(&photo) && !tells(&sent.bytes));
        assert!(sent.bytes.len() < photo.len());
        let picture = sent.picture.unwrap();
        assert_eq!((picture.width, picture.height), (900, 1200));
        let small = picture.thumbnail.unwrap();
        assert!(small.width < small.height);
        assert!(!tells(&small.bytes));
        assert!(picture.blurhash.is_some());
    }

    /// A long name does not push what to do about it out of the words, and neither they
    /// nor the name get into a log.
    #[test]
    fn a_refused_picture_is_named_in_short_and_never_in_a_log() {
        let name = format!("{}.heic", "secret-place ".repeat(30));
        let refused = NotReady::Metadata(name.clone());
        assert_eq!(format!("{refused:?}"), "NotReady::Metadata");
        assert_eq!(
            format!("{:?}", NotReady::from(format!("{name} is too large"))),
            "NotReady::Reason"
        );
        let told = refused.told();
        assert!(crate::text::width(&told) < 160, "{told}");
        assert!(told.ends_with("Turn off Remove picture metadata to send it as it is"));
        assert_eq!(
            picture_not_sent("huge.png", &too_large_to_clean()),
            "Not sent, too large for the browser to remove its metadata (over 20 MB): huge.png. \
             Turn off Remove picture metadata to send it as it is"
        );
        // What a phone's one line of it says, however long the name is.
        for why in [METADATA_STAYS, &too_large_to_clean()] {
            let told = picture_not_sent(&"long".repeat(30), why);
            let line = truncate(&told, 38);
            assert!(line.starts_with("Not sent, "), "{line}");
            assert!(
                line.contains("metadata") || line.contains("too large"),
                "{line}"
            );
        }
    }
}
