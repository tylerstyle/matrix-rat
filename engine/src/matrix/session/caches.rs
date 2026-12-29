//! A damaged cache does not end a session: what the SDK can fetch again from the server (events
//! and media) is set aside in a folder of the store, and the stores are opened without it. If
//! they do not open then either, everything goes back to where it was.

use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;

use super::OnDisk;
use crate::paths::Paths;

/// The store's caches, which the SDK fills again from the server: its event cache and
/// its media store.
pub(super) const CACHE_DBS: [&str; 2] = [
    matrix_sdk::EVENT_CACHE_STORE_DATABASE_NAME,
    matrix_sdk::MEDIA_STORE_DATABASE_NAME,
];

/// Said when a restore set the caches aside: the session runs on.
pub(super) const CACHES_SET_ASIDE: &str = "The local message and media cache would not open, so it was \
     set aside and starts empty: messages and pictures load again from the server.";

/// Where caches that would not open are kept: `store/damaged-cache.<n>`, `n` from 1, the
/// first name that is free. They go with the store (set aside at a login, deleted at a
/// logout).
fn damaged_cache_dir(paths: &Paths, n: usize) -> PathBuf {
    paths.store_dir().join(format!("damaged-cache.{n}"))
}

/// Whether `name` is one of a cache database's files (with its journal files).
fn is_cache_file(name: &str) -> bool {
    CACHE_DBS.iter().any(|db| {
        name.strip_prefix(db)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
    })
}

/// The caches that are set aside, to put back if the store does not open without them.
pub(super) struct CachesAside {
    dir: PathBuf,
    moved: Vec<String>,
}

/// Moves the store's cache databases (and their journals) into a free damaged-cache
/// folder. None, with nothing changed, if there are none, every name is taken, or one
/// could not be moved (a journal that is gone by its turn is left out).
pub(super) fn move_caches_aside(disk: &OnDisk, paths: &Paths) -> Option<CachesAside> {
    let store = paths.store_dir();
    let mut names: Vec<String> = std::fs::read_dir(&store)
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| is_cache_file(name))
        .collect();
    // Journals first, each database last: cut short, a database stays without its
    // journal (as of its last checkpoint), never a journal without its database (it
    // would be played into a new one).
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    move_named_aside(disk, paths, names)
}

/// Moves the cache files `names` (journals first) into a free damaged-cache folder; see
/// [`move_caches_aside`].
fn move_named_aside(disk: &OnDisk, paths: &Paths, names: Vec<String>) -> Option<CachesAside> {
    let store = paths.store_dir();
    if names.is_empty() {
        return None;
    }
    // Free: nothing at all by that name (a link that leads nowhere takes it too).
    let dir = (1..=crate::storage::ASIDE_MOST)
        .map(|n| damaged_cache_dir(paths, n))
        .find(|dir| {
            matches!(
                std::fs::symlink_metadata(dir),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound
            )
        })?;
    std::fs::DirBuilder::new().mode(0o700).create(&dir).ok()?;
    let mut aside = CachesAside {
        dir,
        moved: Vec::new(),
    };
    for name in names {
        match std::fs::rename(store.join(&name), aside.dir.join(&name)) {
            Ok(()) => aside.moved.push(name),
            // A journal that its connection deleted as it closed, after the list was
            // made: written into its database, nothing of it is left to move. Where
            // what is open cannot be told ([`super::closing::open_in`], off Linux), the move
            // does not wait for that.
            Err(err)
                if err.kind() == std::io::ErrorKind::NotFound
                    && !CACHE_DBS.contains(&name.as_str()) => {}
            Err(_) => {
                put_caches_back(disk, paths, aside, false);
                return None;
            }
        }
    }
    Some(aside)
}

/// The caches go back as they were: one could not be moved (`tried: false`; nothing
/// was made in their place), or the store did not open without them either (`tried`).
/// Then what the try made in their place goes first, every cache file in the store
/// (an empty cache, its journals: a journal of another database beside them would be
/// played into them); all of theirs were moved.
pub(super) fn put_caches_back(_: &OnDisk, paths: &Paths, aside: CachesAside, tried: bool) {
    let store = paths.store_dir();
    if tried && let Ok(entries) = std::fs::read_dir(&store) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_cache_file(&name) && entry.file_type().is_ok_and(|kind| kind.is_file()) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    // Each database first, then its journals (see `move_caches_aside`).
    let mut moved = aside.moved;
    moved.sort_by_key(String::len);
    for name in &moved {
        let _ = std::fs::rename(aside.dir.join(name), store.join(name));
    }
    // Only when it is empty: a cache that did not go back stays in it.
    let _ = std::fs::remove_dir(&aside.dir);
}

#[cfg(test)]
mod tests;
