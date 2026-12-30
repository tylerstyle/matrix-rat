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
pub(crate) mod tests;
