//! Why a file is not sent, in the words the user reads: it is too large, it cannot be read, or its metadata
//! was to be removed and could not be.

use super::{FALLBACK_LIMIT, told_name};
use crate::images::{human_size_down, human_size_up};
use crate::text::truncate;

#[cfg(any(not(target_family = "wasm"), test))]
pub(super) fn unreadable(name: &str, err: &std::io::Error) -> String {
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

/// Why a file is not sent.
#[derive(Clone, PartialEq, Eq)]
pub enum NotReady {
    /// Why, as a sentence for the user (without its full stop, as all of them here).
    Reason(String),
    /// It is a picture, called this, whose metadata was to be removed
    /// ([`Metadata::Remove`](crate::picture_metadata::Metadata::Remove)), and it cannot be. Told apart from the rest: nothing of a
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

#[cfg(test)]
mod tests;
