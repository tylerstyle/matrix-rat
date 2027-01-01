//! `pending-drafts.json`: the drafts that no worker had taken as the terminal app was closed, for the
//! next start. What is in the file, writing it, and reading it back, whatever has become of it
//! meanwhile. (The browser app has no such file, but leaves the same in the browser's
//! storage: `reload.rs`.)
//!
//! How much goes into it is in `limits.rs`, the files of other accounts in `accounts.rs`, and what
//! the app does with it in `from_file.rs` and `closing.rs`.

use std::collections::HashMap;
#[cfg(not(target_family = "wasm"))]
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::offline::OfflineDraft;
#[cfg(not(target_family = "wasm"))]
use super::{accounts, limits};
use crate::app::attach::Scope;

/// Current on-disk schema version for `pending-drafts.json`.
pub(super) const PENDING_DRAFTS_VERSION: u32 = 1;

/// Label appended when setting aside an unreadable or malformed `pending-drafts.json`.
#[cfg(not(target_family = "wasm"))]
const PENDING_DRAFTS_DAMAGED_LABEL: &str = "damaged";

/// The most drafts that it holds: as many as come back from the store of an ended session.
pub(super) const MAX_DRAFTS: usize = 500;

/// One unsaved conversation draft persisted locally if the user quits while the worker
/// is down.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDraft {
    pub room_id: String,
    pub thread: Option<String>,
    pub text: String,
    /// It was written while the user had not been told yet what the store holds there: that
    /// stays, above it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub below_stored: bool,
}

/// Hand-written: never print room IDs, thread IDs, or draft text in logs/`Debug`.
impl std::fmt::Debug for PendingDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingDraft")
            .field("in_thread", &self.thread.is_some())
            .field("bytes", &self.text.len())
            .field("below_stored", &self.below_stored)
            .finish()
    }
}

/// Account-scoped payload written to `pending-drafts.json` when quitting with offline
/// drafts that could not yet be handed to a live Matrix worker.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDraftsFile {
    pub version: u32,
    pub owner: String,
    pub drafts: Vec<PendingDraft>,
}

impl PendingDraftsFile {
    /// `drafts` of `owner`, in the order of their conversations.
    pub(super) fn new(owner: String, drafts: HashMap<Scope, OfflineDraft>) -> Self {
        let mut drafts: Vec<PendingDraft> = drafts
            .into_iter()
            .map(|((room_id, thread), draft)| PendingDraft {
                room_id,
                thread,
                text: draft.text,
                below_stored: draft.below_stored,
            })
            .collect();
        drafts.sort_by(|a, b| {
            a.room_id
                .cmp(&b.room_id)
                .then_with(|| a.thread.cmp(&b.thread))
        });
        Self {
            version: PENDING_DRAFTS_VERSION,
            owner,
            drafts,
        }
    }

    /// The drafts that fit into `most` bytes, the `first` one before all others, then the
    /// shortest, and those that do not. Both in the order they had.
    pub(super) fn split(
        &self,
        most: usize,
        first: impl Fn(&PendingDraft) -> bool,
    ) -> serde_json::Result<(Self, Self)> {
        let part = |drafts: Vec<PendingDraft>| Self {
            version: self.version,
            owner: self.owner.clone(),
            drafts,
        };
        let mut by_length = Vec::new();
        for (at, draft) in self.drafts.iter().enumerate() {
            by_length.push((!first(draft), serde_json::to_vec(draft)?.len(), at));
        }
        by_length.sort_unstable();
        let without = serde_json::to_vec(&part(Vec::new()))?.len();
        let mut free = most.saturating_sub(without);
        let mut fits = vec![false; self.drafts.len()];
        let mut count = 0;
        for (_, length, at) in by_length {
            // (Each with the comma after it.)
            if count < MAX_DRAFTS
                && let Some(left) = free.checked_sub(length + 1)
            {
                free = left;
                count += 1;
                fits[at] = true;
            }
        }
        let of = |which: bool| {
            let drafts = self.drafts.iter().zip(&fits);
            let drafts = drafts.filter(|(_, fits)| **fits == which);
            part(drafts.map(|(draft, _)| draft.clone()).collect())
        };
        Ok((of(true), of(false)))
    }
}

/// Hand-written: never print user IDs, room IDs, thread IDs, or draft text in `Debug`.
impl std::fmt::Debug for PendingDraftsFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingDraftsFile")
            .field("version", &self.version)
            .field("has_owner", &!self.owner.is_empty())
            .field("drafts", &self.drafts.len())
            .finish()
    }
}

#[derive(Deserialize)]
struct PendingDraftsVersion {
    version: u32,
}

/// What the bytes of such a file are. Whoever asks whose it is ([`accounts`]) and whoever reads it
/// go by this one answer.
pub(super) enum Content {
    /// The drafts of an account, which it names.
    Whole(PendingDraftsFile),
    OfALaterVersion,
    Damaged,
}

pub(super) fn content_of(bytes: &[u8]) -> Content {
    match serde_json::from_slice::<PendingDraftsVersion>(bytes) {
        Ok(found) if found.version > PENDING_DRAFTS_VERSION => return Content::OfALaterVersion,
        Ok(found) if found.version == PENDING_DRAFTS_VERSION => {}
        Ok(_) | Err(_) => return Content::Damaged,
    }
    match serde_json::from_slice::<PendingDraftsFile>(bytes) {
        Ok(file) if !file.owner.is_empty() => Content::Whole(file),
        Ok(_) | Err(_) => Content::Damaged,
    }
}

/// Result of inspecting `pending-drafts.json` once a session reaches `LoggedIn`.
/// Never deletes the file on load: callers remove it only after flushing the drafts to
/// the live worker of the matching account.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug, PartialEq, Eq)]
pub enum PendingDraftsLoad {
    /// No pending-drafts file existed on disk.
    Missing,
    /// The file belongs to a different account; left untouched on disk.
    OtherOwner,
    /// Written by a newer matrix-rat version, not a regular file (e.g. symlink/FIFO),
    /// or damaged and could not be moved aside; left untouched on disk and not overwritten.
    Locked,
    /// Unreadable, oversized, or malformed; moved aside to `pending-drafts.json.damaged`.
    DamagedSetAside,
    /// Parsed drafts belonging to the logged-in account, ready to merge and flush.
    Ready(Vec<PendingDraft>),
}

/// Atomically writes `file` to `path` with owner-only (`0600`) permissions via
/// [`crate::storage::write_whole`]. Never logs file paths, account IDs, or draft contents.
/// What is more than a start reads back goes into a file beside it ([`limits`]), and so does the
/// file of another account that is there ([`accounts`]).
#[cfg(not(target_family = "wasm"))]
pub fn write_pending_drafts(path: &Path, file: &PendingDraftsFile) {
    if file.drafts.is_empty() || file.owner.is_empty() {
        return;
    }
    if let Some(parent) = path.parent()
        && let Err(err) = std::fs::create_dir_all(parent)
    {
        tracing::warn!(
            why = %crate::logsafe::kind(&err),
            "could not create directory for pending offline drafts"
        );
        return;
    }
    accounts::put_others_aside(path, &file.owner);
    let Ok(bytes) = limits::to_write(path, file) else {
        tracing::warn!("could not serialize pending offline drafts");
        return;
    };
    if let Err(err) = crate::storage::write_whole(path, &bytes, crate::storage::Readers::Owner) {
        tracing::warn!(
            why = %crate::logsafe::kind(&err),
            "could not write pending offline drafts"
        );
    }
}

/// Empties `pending-drafts.json` where it is, for `owner`: the file stays, holding no
/// draft, so a next run applies nothing again. For a file that was applied but could be
/// neither removed nor set aside (a folder that takes no new names); never follows a
/// link, and writes nothing but a regular file.
#[cfg(not(target_family = "wasm"))]
pub fn empty_pending_drafts_in_place(path: &Path, owner: &str) -> std::io::Result<()> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;

    let bytes = serde_json::to_vec(&PendingDraftsFile {
        version: PENDING_DRAFTS_VERSION,
        owner: owner.to_owned(),
        drafts: Vec::new(),
    })
    .map_err(std::io::Error::other)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
    let mut file = opts.open(path)?;
    if !file.metadata()?.file_type().is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    file.set_len(0)?;
    file.write_all(&bytes)?;
    file.sync_all()
}

/// Inspects and parses `pending-drafts.json` for `user_id` without following symlinks,
/// reading at most [`limits::MAX_BYTES`] and one, and without deleting the file.
/// Damaged or oversized files are set aside as `pending-drafts.json.damaged` (never
/// deleted unread); newer versions and other accounts' files are left untouched. If the file of
/// `user_id` lies beside it, that takes its place first ([`accounts`]).
#[cfg(not(target_family = "wasm"))]
pub fn load_pending_drafts_for_user(path: &Path, user_id: &str) -> PendingDraftsLoad {
    use std::io::Read;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;

    let set_aside = || match crate::storage::set_aside_path(path, PENDING_DRAFTS_DAMAGED_LABEL) {
        Ok(()) => {
            tracing::warn!("pending offline drafts file could not be read: set aside");
            PendingDraftsLoad::DamagedSetAside
        }
        Err(err) => {
            tracing::warn!(
                why = %crate::logsafe::kind(&err),
                "could not set aside damaged pending offline drafts file"
            );
            PendingDraftsLoad::Locked
        }
    };

    accounts::bring_back(path, user_id);
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return PendingDraftsLoad::Missing;
        }
        Err(_) => return set_aside(),
    };
    if !meta.file_type().is_file() {
        // Never follow symlinks or open FIFOs/directories.
        return PendingDraftsLoad::Locked;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
    let opened = match opts.open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return PendingDraftsLoad::Missing;
        }
        #[cfg(unix)]
        Err(err) if err.raw_os_error() == Some(libc::ELOOP) => {
            return PendingDraftsLoad::Locked;
        }
        Err(_) => return set_aside(),
    };
    if !opened.metadata().is_ok_and(|m| m.file_type().is_file()) {
        return PendingDraftsLoad::Locked;
    }
    let mut bytes = Vec::new();
    let read_res = opened
        .take(limits::MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes);
    if read_res.is_err() || bytes.len() > limits::MAX_BYTES {
        return set_aside();
    }
    let mut file = match content_of(&bytes) {
        Content::Whole(file) => file,
        Content::OfALaterVersion => return PendingDraftsLoad::Locked,
        Content::Damaged => return set_aside(),
    };
    if file.owner != user_id {
        return PendingDraftsLoad::OtherOwner;
    }
    file.drafts.retain(|d| !d.room_id.is_empty());
    // (1.9.4 and older ones wrote as many as there were.)
    if file.drafts.len() > MAX_DRAFTS {
        let Ok(fits) = limits::leave_out(path, &file) else {
            return set_aside();
        };
        write_pending_drafts(path, &fits);
        file = fits;
    }
    PendingDraftsLoad::Ready(file.drafts)
}
