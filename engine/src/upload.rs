//! Sending files, the part that needs no Matrix: recognising dropped paths, checking a
//! chosen file, completing a path being typed, and getting a file ready for upload
//! (its type, and for a picture its size and a small version), from a path or from
//! bytes in memory ([`Source`]).
//!
//! A chosen file and its name as the user reads it are here.
//!
//! | File | What is in it |
//! |---|---|
//! | `typed.rs` | the words of a command or a paste, and what a path being typed is completed to |
//! | `disk.rs` | everything that looks at the disk or the home folder |
//! | `prepare.rs` | a file is made ready to be sent |
//! | `file_type.rs` | what a file's bytes are |
//! | `picture.rs`, `video.rs` | what is sent beside a picture and beside a video |
//! | `refused.rs` | why a file is not sent |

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

mod file_type;
mod picture;
mod prepare;
mod refused;
mod typed;
mod video;

use std::path::Path;

#[cfg(test)]
use file_type::BY_EXTENSION;
#[cfg(not(target_family = "wasm"))]
use prepare::{Small, prepared};
#[cfg(not(target_family = "wasm"))]
use refused::unreadable;
#[cfg(not(target_family = "wasm"))]
use typed::shell_words;

use crate::files::LARGE_FILE;
#[cfg(target_family = "wasm")]
use crate::picture_metadata::Metadata;
use crate::text::{sanitize_line, truncate};

pub use crate::files::Source;
pub use disk::{
    avatar_header_check, check, command_files_with_hook, complete, dropped_files_with_hook,
    looks_like_dropped_paths, prepare,
};
#[cfg(not(target_family = "wasm"))]
pub use disk::{
    can_be_cleaned, candidate_command_paths, candidate_complete_dir, candidate_dropped_paths,
    prepare_with_progress,
};
pub use file_type::avatar_type;
pub(crate) use file_type::download_mime;
#[cfg(not(target_family = "wasm"))]
pub use file_type::picture_type;
#[cfg(test)]
pub use picture::Picture;
pub use picture::{
    MAX_VIDEO_THUMBNAIL_BYTES, SmallVersionBox, SmallVersionProbe, THUMBNAIL, Thumbnail,
    probe_small_version_box, small_version_box,
};
pub use prepare::{
    BigFile, Prepared, big_file, big_file_type, bytes_can_be_cleaned, prepare_source,
    prepare_source_as, too_large_for_a_picture,
};
#[cfg(not(target_family = "wasm"))]
pub use prepare::{prepare_known, prepare_source_as_with_progress, prepare_source_with_progress};
pub use refused::{
    METADATA_STAYS, NotReady, picture_not_sent, picture_stays, too_large, too_large_for_limit,
    too_large_to_clean, too_large_to_send,
};
pub use typed::{Completion, command_argument, has_text_below, is_command_with_text_below};
#[cfg(test)]
pub use video::Video;

/// What is accepted when the server's own limit could not be asked for: the whole file
/// passes through memory.
pub const FALLBACK_LIMIT: u64 = LARGE_FILE;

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

#[cfg(test)]
pub(crate) mod tests;
