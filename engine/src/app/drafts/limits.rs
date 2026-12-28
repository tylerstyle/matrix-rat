//! How much `pending-drafts.json` holds, and what becomes of the drafts that are more than that.
//!
//! The terminal app writes that file as it ends, with the drafts that the store did not take, and
//! puts them back at the next start (see [`super`]). A file on the disk may be anything, so a
//! start reads only so much of it. Whatever is written has to keep to the same limits, else the
//! next start would not read it back.
//!
//! What is more goes, whole, into a file beside it: `pending-drafts.json.left-out`, the longest
//! drafts first, so that as many as possible are back. No start puts these back. The next one with
//! the account renames the file to `pending-drafts.json.kept` and tells the user, who finds the
//! texts in there. (So it is told once, and not lost on a run that is closed at the login screen,
//! which reads `pending-drafts.json` as well.) Neither file is ever written over: another one gets
//! a number.

use std::io;
use std::path::Path;

use super::accounts::owner_of;
use super::{App, PendingDraft, PendingDraftsFile};
use crate::storage::{self, Readers};

/// The most bytes that are read of `pending-drafts.json`, and written.
pub(super) const MAX_BYTES: usize = 16 * 1024 * 1024;
/// The most drafts that it holds: as many as come back from the store of an ended session.
pub(super) const MAX_DRAFTS: usize = 500;

/// What the names of the two files beside it end with.
const LEFT_OUT: &str = "left-out";
const KEPT: &str = "kept";

const LEFT_OUT_TOLD: &str = "Not all of your drafts are back: there were too many, or they were \
     too long. Those that are missing are in the profile's data folder, in";
const DAMAGED_TOLD: &str = "The file with your drafts could not be read, so they are not back. It \
     is kept in the profile's data folder. Its name begins with pending-drafts.json.damaged.";

/// The bytes that `path` is to hold: all of `file`, or, if a start would not read that back, what
/// it does read back. The rest is in the file beside it by then. If that cannot be written,
/// `path` gets everything: the next start sets it aside whole, and nothing is lost.
pub(super) fn to_write(path: &Path, file: &PendingDraftsFile) -> serde_json::Result<Vec<u8>> {
    let all = serde_json::to_vec(file)?;
    if all.len() <= MAX_BYTES && file.drafts.len() <= MAX_DRAFTS {
        return Ok(all);
    }
    match leave_out(path, file) {
        Ok(fits) => serde_json::to_vec(&fits),
        Err(err) => {
            tracing::warn!(
                why = %crate::logsafe::kind(&err),
                "could not write the drafts that are too much for their file beside it"
            );
            Ok(all)
        }
    }
}

/// Puts the drafts of `file` that are too much for `path` into the file beside it. Gives back the
/// others.
pub(super) fn leave_out(path: &Path, file: &PendingDraftsFile) -> io::Result<PendingDraftsFile> {
    let (fits, left_out) = split(file)?;
    let bytes = serde_json::to_vec(&left_out)?;
    let name = beside(path, LEFT_OUT)?;
    // (As the app closes the file may be written twice, with the same drafts left out.)
    if !storage::aside_names(path, &name).any(|there| is_there(&there, &bytes)) {
        let free = storage::free_name(path, &name);
        let free = free.ok_or_else(|| io::Error::other("no name left"))?;
        storage::write_whole(&free, &bytes, Readers::Owner)?;
    }
    Ok(fits)
}

/// The drafts that fit, the shortest first, and those that do not. Both in the order they had.
fn split(file: &PendingDraftsFile) -> serde_json::Result<(PendingDraftsFile, PendingDraftsFile)> {
    let part = |drafts: Vec<PendingDraft>| PendingDraftsFile {
        version: file.version,
        owner: file.owner.clone(),
        drafts,
    };
    let mut by_length = Vec::new();
    for (at, draft) in file.drafts.iter().enumerate() {
        by_length.push((serde_json::to_vec(draft)?.len(), at));
    }
    by_length.sort_unstable();
    let without = serde_json::to_vec(&part(Vec::new()))?.len();
    let mut free = MAX_BYTES.saturating_sub(without);
    let mut fits = vec![false; file.drafts.len()];
    for (length, at) in by_length.into_iter().take(MAX_DRAFTS) {
        // (Each with the comma after it.)
        let Some(left) = free.checked_sub(length + 1) else {
            break;
        };
        free = left;
        fits[at] = true;
    }
    let of = |which: bool| {
        let drafts = file.drafts.iter().zip(&fits);
        let drafts = drafts.filter(|(_, fits)| **fits == which);
        part(drafts.map(|(draft, _)| draft.clone()).collect())
    };
    Ok((of(true), of(false)))
}

/// The name of a file beside `path`.
pub(super) fn beside(path: &Path, label: &str) -> io::Result<String> {
    let name = path.file_name();
    let name = name.ok_or_else(|| io::Error::other("no file name"))?;
    Ok(format!("{}.{label}", name.to_string_lossy()))
}

/// Whether there is a file of these bytes at `path`. (No link is followed.)
fn is_there(path: &Path, bytes: &[u8]) -> bool {
    let found = std::fs::symlink_metadata(path);
    found.is_ok_and(|found| found.is_file() && found.len() == bytes.len() as u64)
        && std::fs::read(path).is_ok_and(|found| found == bytes)
}

/// Gives the files with the drafts that earlier runs left out of `path` the name under which the
/// user is told of them. How they are called now: none if there are none. For a start with the
/// account `user_id` only, which then tells ([`App::tell_of_drafts_not_back`]); those of another
/// one wait for theirs. (Of a file that is too long to look into nobody knows, and it is told.)
pub fn keep_left_out_drafts(path: &Path, user_id: &str) -> Vec<String> {
    let mut names = Vec::new();
    let (Ok(left_out), Ok(kept)) = (beside(path, LEFT_OUT), beside(path, KEPT)) else {
        return names;
    };
    storage::remove_written_halves(&path.with_file_name(&left_out));
    for there in storage::aside_names(path, &left_out) {
        let is_file = std::fs::symlink_metadata(&there).is_ok_and(|found| found.is_file());
        if !is_file || owner_of(&there).is_some_and(|owner| owner != user_id) {
            continue;
        }
        let free = storage::free_name(path, &kept).ok_or_else(|| io::Error::other("no name left"));
        let renamed = free.and_then(|free| std::fs::rename(&there, &free).map(|()| free));
        let now = renamed.unwrap_or_else(|err| {
            // (The next start tells of it again.)
            tracing::warn!(
                why = %crate::logsafe::kind(&err),
                "could not rename the drafts that were left out"
            );
            there
        });
        names.extend(
            now.file_name()
                .map(|name| name.to_string_lossy().into_owned()),
        );
    }
    names
}

impl App {
    /// Tells `user_id` of drafts that are not back: `pending-drafts.json` was damaged, or far too
    /// long, and was set aside; or it had no room for those in the files `left_out`
    /// ([`keep_left_out_drafts`]).
    pub fn tell_of_drafts_not_back(&mut self, user_id: &str, damaged: bool, left_out: &[String]) {
        if !self.is_account(user_id) {
            return;
        }
        if damaged {
            self.tell_until_read(DAMAGED_TOLD);
        }
        if !left_out.is_empty() {
            self.tell_until_read(&format!("{LEFT_OUT_TOLD} {}.", left_out.join(", ")));
        }
    }
}

#[cfg(test)]
mod tests;
