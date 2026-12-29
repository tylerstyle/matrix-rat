//! Messages may have waited to be sent, and drafts to be written on, as a session ended. They are
//! in a store that a later login has set aside: here it is found and opened to read them, once,
//! and nothing is ever sent from it. What becomes of them is in `matrix/waited.rs`.

use std::path::Path;

use anyhow::{Result, anyhow};

use super::on_disk;
use super::saved::{read_saved, saved_key, write_fields};
use super::set_aside::own_set_asides;
use super::stores::store_config_in;
use crate::matrix::keyring::{KeyringBackend, SecretServiceKeyring};
use crate::paths::Paths;

/// A store set aside whose send queue was not looked into yet (`matrix::waited`).
pub(in crate::matrix) struct LeftQueue {
    /// What the store that took its texts calls it.
    pub name: String,
    /// Its session ended in this build, not in an older one.
    pub ended_here: bool,
    /// See [`super::saved::Saved::gives_drafts`].
    pub gives_drafts: bool,
    /// What waited in it was taken by a build that knew nothing of its drafts (1.9.4, say, which
    /// was started in between): these are still to come.
    pub only_drafts: bool,
    pub(super) files: Paths,
}

/// Those of the account `user_id`, the oldest first: the ones without a date, which an older
/// build has set aside, by their numbers, then the others by theirs.
pub(in crate::matrix) async fn left_queues(paths: &Paths, user_id: &str) -> Vec<LeftQueue> {
    let paths = paths.clone();
    let user = user_id.to_owned();
    on_disk(move |disk| {
        let asides = own_set_asides(disk, &paths, &user).into_iter();
        let asides = asides.filter_map(|files| Some((read_saved(disk, &files)?, files)));
        let mut asides: Vec<_> = asides.collect();
        asides.sort_by_key(|(saved, _)| saved.set_aside_at);
        asides
            .into_iter()
            .filter_map(|(saved, files)| {
                let only_drafts = saved.queue_taken == Some(true);
                // (This build takes both, and then both are marked.)
                if only_drafts && !saved.gives_drafts {
                    return None;
                }
                let folder = files.data_dir.file_name()?.to_string_lossy();
                // With the device: a folder moved away by hand leaves its name to the next.
                let device = saved.auth.target(&saved.homeserver).device_id;
                let name = format!("{device}/{folder}");
                Some(LeftQueue {
                    name: match only_drafts {
                        true => crate::matrix::waited::only_drafts_of(&name),
                        false => name,
                    },
                    ended_here: saved.queue_taken == Some(false),
                    gives_drafts: saved.gives_drafts,
                    only_drafts,
                    files,
                })
            })
            .collect()
    })
    .await
}

/// The state store with the queue, and only that: a client on it would send. `None` if it is
/// not there.
pub(in crate::matrix) async fn open_queue(
    left: &LeftQueue,
) -> Result<Option<std::sync::Arc<matrix_sdk_base::store::DynStateStore>>> {
    open_queue_with(left, &SecretServiceKeyring::new()).await
}

pub(super) async fn open_queue_with<K: KeyringBackend>(
    left: &LeftQueue,
    keyring: &K,
) -> Result<Option<std::sync::Arc<matrix_sdk_base::store::DynStateStore>>> {
    let files = left.files.clone();
    let (there, saved) = on_disk(move |disk| {
        let there = has_state_store(&files.store_dir());
        (there, read_saved(disk, &files))
    })
    .await;
    // (Nobody is asked for the passphrase of what is not there.)
    if !there? {
        return Ok(None);
    }
    let saved = saved.ok_or_else(|| anyhow!("its session file cannot be read"))?;
    let passphrase = match &saved.passphrase {
        Some(passphrase) => passphrase.clone(),
        None => keyring
            .read(&saved_key(&saved, &left.files.profile))
            .await?
            .ok_or_else(|| anyhow!("its passphrase is not in the keyring"))?,
    };
    open_state_store(&left.files, &zeroize::Zeroizing::new(passphrase)).await
}

/// Whether there is a state store in the folder. Where nobody can tell it is an error: something
/// may wait in it.
fn has_state_store(dir: &Path) -> std::io::Result<bool> {
    match std::fs::metadata(dir.join(matrix_sdk::STATE_STORE_DATABASE_NAME)) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// The state store in these folders, and only that. `None` if it is not there.
pub(in crate::matrix) async fn open_state_store(
    files: &Paths,
    passphrase: &str,
) -> Result<Option<std::sync::Arc<matrix_sdk_base::store::DynStateStore>>> {
    let dir = files.store_dir();
    // (Opened all the same, it would be made.)
    let looked_in = dir.clone();
    if !on_disk(move |_| has_state_store(&looked_in)).await? {
        return Ok(None);
    }
    let config = store_config_in(&dir, passphrase);
    let store = matrix_sdk::SqliteStateStore::open_with_config(&config).await?;
    let store = matrix_sdk_base::store::IntoStateStore::into_state_store(store);
    Ok(Some(store))
}

/// Notes at a store set aside that what waited in it is in a newer one, and its drafts: no start
/// looks into it again. The rest of its session file stays as it is, with what this build does
/// not know. Whether it was written.
pub(in crate::matrix) async fn mark_queue_taken(left: &LeftQueue) -> bool {
    let file = left.files.session_file();
    let marks = [("queue_taken", Some(true.into())), ("gives_drafts", None)];
    on_disk(move |disk| write_fields(disk, &file, marks).is_ok()).await
}

#[cfg(test)]
mod tests;
