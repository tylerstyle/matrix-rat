//! `pending-drafts.json` holds the drafts of one account. Those of the others lie beside it.
//!
//! If the session of an account has ended, another one may log in, and the app may have to write
//! that file for it. What is there of the first is then renamed to
//! `pending-drafts.json.other-account` (another one gets a number). As soon as the file is to be
//! read for its account again it takes its old place, and what is there by then goes beside it in
//! turn. So whoever reads or writes `pending-drafts.json` need not know of the others. (Version
//! 1.9.4 does not, and leaves them alone.) A logout, of whichever account, deletes them all.

use std::io;
use std::path::Path;

use serde::Deserialize;

use super::PENDING_DRAFTS_VERSION;
use super::limits::{MAX_BYTES, beside};
use crate::storage;

/// What the names of the files beside it end with.
const OTHERS: &str = "other-account";

/// Whose drafts are in the file at `path`, if it is one that a start would read: that sets one
/// aside that names nobody, and so it is nobody's here either. (No link is followed.)
pub(super) fn owner_of(path: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct Whose {
        version: u32,
        owner: String,
    }
    let found = std::fs::symlink_metadata(path).ok()?;
    if !found.is_file() || found.len() > MAX_BYTES as u64 {
        return None;
    }
    let whose: Whose = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let is_read = whose.version == PENDING_DRAFTS_VERSION && !whose.owner.is_empty();
    is_read.then_some(whose.owner)
}

/// Before `path` is written for `owner`: a file of another account there goes beside it.
pub(super) fn put_others_aside(path: &Path, owner: &str) {
    if owner_of(path).is_some_and(|there| there != owner) {
        warn_of(storage::set_aside_path(path, OTHERS));
    }
}

/// Before `path` is read or changed for `owner`: if their file lies beside it, it is put there.
/// Whether `path` is not another account's by then. (One that nobody can read stays, for the
/// reader to decide.)
pub fn bring_back(path: &Path, owner: &str) -> bool {
    let is_theirs = |file: &Path| owner_of(file).is_some_and(|there| there == owner);
    if !is_theirs(path)
        && let Ok(name) = beside(path, OTHERS)
        && let Some(theirs) = storage::aside_names(path, &name).find(|file| is_theirs(file))
    {
        put_others_aside(path, owner);
        let there = std::fs::symlink_metadata(path);
        if there.is_err_and(|err| err.kind() == io::ErrorKind::NotFound) {
            warn_of(std::fs::rename(theirs, path));
        }
    }
    owner_of(path).is_none_or(|there| there == owner)
}

fn warn_of(renamed: io::Result<()>) {
    if let Err(err) = renamed {
        let why = crate::logsafe::kind(&err);
        tracing::warn!(%why, "could not rename a file with the drafts of another account");
    }
}

#[cfg(test)]
mod tests;
