//! A new login never deletes the stores of the one before, which may hold the only copy of some
//! keys: it moves them to `store.previous.<n>`, with the session file that opens them. Their
//! passphrases stay in the keyring, or move to an entry of their own if the new login needs the
//! old one.
//!
//! What still waited in them to be sent is read in `left_queue.rs`.

use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

use super::saved::{Saved, read_saved, saved_key, saved_user, write_field, write_saved};
use super::stores::random_hex;
use super::{OnDisk, on_disk};
use crate::matrix::keyring::{
    KeyringBackend, KeyringKey, SecretStoreMode, write_and_verify_keyring,
};
use crate::matrix::saving::Saving;
use crate::paths::Paths;

/// Where a store set aside at a new login goes: `<data>/store.previous.<n>`, `n` from
/// 1, the first name that is free. Each holds the store (`store/`) with the session file
/// that opens it (`session.json`): its passphrase, or the name of the keyring entry
/// that holds it, which is kept. Such a folder opens as a data folder of its own
/// ([`set_aside_paths`]). An older build's `store.previous` (whose passphrase is gone)
/// is left as it is.
const ASIDE: &str = "store.previous";

/// The folder `<data>/store.previous.<n>`.
pub(super) fn aside_dir(paths: &Paths, n: usize) -> std::path::PathBuf {
    paths.data_dir.join(format!("{ASIDE}.{n}"))
}

/// The first `store.previous.<n>` that is free; none once [`crate::storage::ASIDE_MOST`]
/// are taken: then nothing is set aside (and nothing deleted to make room).
fn free_aside(_: &OnDisk, paths: &Paths) -> Option<std::path::PathBuf> {
    (1..=crate::storage::ASIDE_MOST)
        .map(|n| aside_dir(paths, n))
        .find(|dir| {
            matches!(
                std::fs::symlink_metadata(dir),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound
            )
        })
}

/// The stores set aside at earlier logins, as data folders of their own: a store there
/// opens with [`offline_client_tracked`](super::stores::offline_client_tracked) and the passphrase
/// its session file holds (or names).
pub(super) fn set_aside_paths(_: &OnDisk, paths: &Paths) -> Vec<Paths> {
    (1..=crate::storage::ASIDE_MOST)
        .map(|n| aside_dir(paths, n))
        .filter(|dir| dir.join("store").is_dir())
        .map(|dir| Paths {
            data_dir: dir,
            ..paths.clone()
        })
        .collect()
}

/// Writes a folder's list of names to the disk: a rename in it holds after a power cut.
pub(super) fn sync_dir(_: &OnDisk, dir: &Path) {
    if let Ok(folder) = std::fs::File::open(dir) {
        let _ = folder.sync_all();
    }
}

/// Where the store goes at a new login, if there is one: the first free
/// `store.previous.<n>`. An error, with nothing changed, once every name is taken:
/// nothing is deleted to make room.
pub(super) fn aside_for(disk: &OnDisk, paths: &Paths) -> Result<Option<PathBuf>> {
    if !paths.store_dir().exists() {
        return Ok(None);
    }
    free_aside(disk, paths).map(Some).ok_or_else(|| {
        anyhow!(
            "{} stores of earlier logins are kept in matrix-rat's data folder already \
             (store.previous.1 and on). Move some of them elsewhere, then log in again.",
            crate::storage::ASIDE_MOST
        )
    })
}

/// The profile part of the name of the keyring entry that keeps the passphrase of the
/// store set aside in `aside`, where a new login of the same account and device takes
/// over the entry it had: `<profile>/store.previous.<n>-<random>`. No profile is named
/// so (their names have no '/'). The random part keeps it from any entry made for a
/// store that was in that folder before and was moved by hand.
pub(super) fn aside_keyring_profile(disk: &OnDisk, profile: &str, aside: &Path) -> Result<String> {
    let name = aside
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(format!("{profile}/{name}-{}", random_hex::<8>(disk)?))
}

/// Whether a login in `mode` writes its passphrase into the keyring (the entry it takes
/// over then is written over).
pub(super) fn login_takes_entry<K: KeyringBackend>(mode: SecretStoreMode, keyring: &K) -> bool {
    match mode {
        SecretStoreMode::File => false,
        SecretStoreMode::Keyring => true,
        SecretStoreMode::Auto => keyring.is_auto_allowed(),
    }
}

/// The stores set aside whose session file names the keyring entry `key` for their
/// passphrase.
pub(super) fn set_asides_naming(disk: &OnDisk, paths: &Paths, key: &KeyringKey) -> Vec<PathBuf> {
    set_aside_paths(disk, paths)
        .into_iter()
        .filter(|aside| {
            read_saved(disk, aside).is_some_and(|saved| {
                saved.passphrase.is_none() && saved_key(&saved, &paths.profile) == *key
            })
        })
        .map(|aside| aside.data_dir)
        .collect()
}

/// Before the keyring entry `key` is written over or deleted (a new login takes it, a
/// passphrase moves into or out of the keyring): each store set aside whose session
/// file names that entry (one put into a `store.previous.<n>` by hand, as the way back
/// to an earlier store leaves the newer one) gets what the entry holds in an entry of
/// its own, as the store a login sets aside does; with `to_files` (the user keeps
/// passphrases in files) in its session file instead. A copy that cannot go into the
/// keyring is an error, never a file. Each store is done whole before the next, so an
/// error leaves every store openable, and the entry is then left as it is.
pub(super) async fn keep_entry_of_set_asides<K: KeyringBackend>(
    paths: &Paths,
    key: &KeyringKey,
    to_files: bool,
    keyring: &K,
    saving: &Saving,
) -> Result<()> {
    // The stores that name the entry, each with the name of an entry of its own where
    // the passphrases stay in the keyring.
    let named = {
        let (files, key) = (paths.clone(), key.clone());
        on_disk(move |disk| {
            set_asides_naming(disk, &files, &key)
                .into_iter()
                .map(|dir| {
                    let own = (!to_files)
                        .then(|| aside_keyring_profile(disk, &files.profile, &dir))
                        .transpose()?;
                    Ok((dir, own))
                })
                .collect::<Result<Vec<_>>>()
        })
        .await?
    };
    if named.is_empty() {
        return Ok(());
    }
    let passphrase = keyring.read(key).await.map_err(|err| {
        anyhow!(
            "could not read the passphrase of stores kept from an earlier login from the \
             keyring: {err}. Nothing was changed; try again once the keyring is open."
        )
    })?;
    // An empty entry: there is nothing in it to lose.
    let Some(passphrase) = passphrase.map(zeroize::Zeroizing::new) else {
        return Ok(());
    };
    saving.begins();
    for (dir, own) in named {
        let place = match own {
            None => Carried::File(passphrase.clone()),
            Some(own) => {
                let own = KeyringKey::new(own, &key.user_id, &key.device_id);
                if let Err(err) = write_and_verify_keyring(keyring, &own, &passphrase).await {
                    let _ = keyring.delete(&own).await;
                    bail!("could not store passphrase in keyring: {err}");
                }
                Carried::Keyring(own.profile)
            }
        };
        let file = dir.join("session.json");
        on_disk(move |disk| keep_carried(disk, &file, &place))
            .await
            .context("could not keep the passphrase of the old stores")?;
    }
    Ok(())
}

/// Whether resolving the saved passphrase in `mode` moves it into the keyring (from the
/// session file) or out of it (into the file): then the entry `key` is written over or
/// deleted.
pub(super) fn moves_passphrase<K: KeyringBackend>(
    mode: SecretStoreMode,
    keyring: &K,
    saved: &Saved,
) -> bool {
    match saved.passphrase {
        Some(_) => login_takes_entry(mode, keyring),
        None => mode == SecretStoreMode::File,
    }
}

/// The mode that leaves the saved passphrase where it is: no move this time.
pub(super) fn mode_in_place(saved: &Saved) -> SecretStoreMode {
    if saved.passphrase.is_some() {
        SecretStoreMode::File
    } else {
        SecretStoreMode::Keyring
    }
}

/// Where the passphrase of a store set aside is kept when the new login takes over the
/// keyring entry that held it (the same account and device).
pub(super) enum Carried {
    /// In a keyring entry of its own: this is the profile part of its name.
    Keyring(String),
    /// In the set-aside session file: where the passphrases go to files (the user's
    /// `secret_store = "file"`), as a session file holds its passphrase then.
    File(zeroize::Zeroizing<String>),
}

/// Notes in the set-aside session file `file` where its passphrase is now.
pub(super) fn keep_carried(disk: &OnDisk, file: &Path, carried: &Carried) -> Result<()> {
    let json = std::fs::read(file)?;
    let mut saved: Saved = serde_json::from_slice(&json)?;
    match carried {
        Carried::Keyring(profile) => saved.keyring_profile = Some(profile.clone()),
        Carried::File(passphrase) => saved.passphrase = Some(passphrase.as_str().to_owned()),
    }
    write_saved(disk, file, &saved)
}

/// Notes when `aside` was set aside. A number that is free again is given to the next one, so
/// it does not tell which is older; the date does, also if the clock was set back.
fn date_aside(disk: &OnDisk, paths: &Paths, aside: &Path) -> Result<()> {
    let others = set_aside_paths(disk, paths).into_iter();
    let others = others.filter_map(|files| read_saved(disk, &files)?.set_aside_at);
    let now = u64::try_from(jiff::Timestamp::now().as_millisecond()).unwrap_or_default();
    let at = others
        .max()
        .map_or(now, |last| now.max(last.saturating_add(1)));
    write_field(
        disk,
        &aside.join("session.json"),
        "set_aside_at",
        Some(at.into()),
    )
}

/// A new login is a new device, so it starts from empty stores. The previous stores hold
/// encryption keys that may exist nowhere else, so they are set aside in `aside` (from
/// [`aside_for`]), not deleted, and with them the session file that opens them (its
/// passphrase, or the name of the keyring entry that holds it, which the caller keeps).
/// `carried`: where the passphrase of a keyring entry the new login is about to take
/// over went, noted in the set-aside session file so that the store still opens.
/// Whether a store was set aside; on an error everything is where it was.
pub(super) fn move_aside_store(
    disk: &OnDisk,
    paths: &Paths,
    aside: Option<&Path>,
    carried: Option<&Carried>,
) -> Result<bool> {
    let store = paths.store_dir();
    let session = paths.session_file();
    let set_aside = if let Some(aside) = aside {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(aside)
            .context("could not set the old stores aside")?;
        if let Err(err) = std::fs::rename(&store, aside.join("store")) {
            // The place goes again: it would hold nothing, and take one of the names.
            let _ = std::fs::remove_dir(aside);
            return Err(err).context("could not set the old stores aside");
        }
        if session.exists()
            && let Err(err) = std::fs::rename(&session, aside.join("session.json"))
        {
            // Without its session file the store could not be opened: it goes back.
            let _ = std::fs::rename(aside.join("store"), &store);
            let _ = std::fs::remove_dir(aside);
            return Err(err).context("could not set the old session aside");
        }
        if let Some(carried) = carried
            && let Err(err) = keep_carried(disk, &aside.join("session.json"), carried)
        {
            // Without knowing where its passphrase is the store could not be opened:
            // both go back.
            let _ = std::fs::rename(aside.join("session.json"), &session);
            let _ = std::fs::rename(aside.join("store"), &store);
            let _ = std::fs::remove_dir(aside);
            return Err(err).context("could not keep the passphrase of the old stores");
        }
        // (Without a date it counts as older than all that have one. One without a session file
        // cannot be opened: how old it is makes no difference.)
        if aside.join("session.json").exists() && date_aside(disk, paths, aside).is_err() {
            tracing::warn!("could not date a store set aside");
        }
        sync_dir(disk, aside);
        true
    } else {
        // No store: the session file has nothing left to open.
        let _ = std::fs::remove_file(&session);
        false
    };
    sync_dir(disk, &paths.data_dir);
    let _ = std::fs::remove_dir_all(paths.search_dir());
    Ok(set_aside)
}

/// The stores set aside of the account `user_id`: those whose session file names it.
/// One whose session file cannot be read is nobody's here: it is kept.
pub(super) fn own_set_asides(disk: &OnDisk, paths: &Paths, user_id: &str) -> Vec<Paths> {
    set_aside_paths(disk, paths)
        .into_iter()
        .filter(|aside| read_saved(disk, aside).is_some_and(|saved| saved_user(&saved) == user_id))
        .collect()
}

/// How many stores set aside at earlier logins are of the account `user_id`: a logout
/// deletes them with the session ([`super::clear`]), and its confirmation says so.
pub async fn own_earlier_stores(paths: &Paths, user_id: &str) -> usize {
    // Up to `ASIDE_MOST` small files are read.
    let files = paths.clone();
    let user = user_id.to_owned();
    on_disk(move |disk| own_set_asides(disk, &files, &user).len()).await
}

#[cfg(test)]
mod tests;
