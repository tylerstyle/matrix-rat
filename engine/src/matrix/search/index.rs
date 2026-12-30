//! The folders of the search index on the disk: those of rooms that the account is no longer in are
//! taken away. What is in them is the SDK's; the browser has none.

use std::collections::HashSet;
use std::path::Path;

use matrix_sdk::Client;
#[cfg(not(target_family = "wasm"))]
use matrix_sdk::ruma::RoomId;

use crate::matrix::left::LeftRooms;

/// Removes persisted per-room search index directories whose room IDs are no longer
/// joined. Called when no `RoomIndex` handles are open (startup before sync/search, and
/// session shutdown after dropping the `Client`) because matrix-sdk 0.21.0 keeps an
/// in-memory `HashMap<OwnedRoomId, RoomIndex>` without a public way to remove one room
/// (its `SearchIndex::clear` removes them all).
#[cfg(not(target_family = "wasm"))]
fn prune_search_dir(search_dir: &Path, joined_room_ids: &HashSet<String>) {
    let Ok(entries) = std::fs::read_dir(search_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if RoomId::parse(&name).is_ok()
            && !joined_room_ids.contains(&name)
            && let Err(err) = std::fs::remove_dir_all(entry.path())
        {
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not prune stale search index");
        }
    }
}

/// Returns the IDs of every currently joined room. Not those left in this session,
/// which can look joined while they are not (see `matrix/left.rs`): their index goes too.
pub(in crate::matrix) fn joined_room_ids(client: &Client, left: &LeftRooms) -> HashSet<String> {
    client
        .joined_rooms()
        .into_iter()
        .filter(|room| !left.gone(room))
        .map(|room| room.room_id().to_string())
        .collect()
}

/// Prunes non-joined room search index directories using the client's restored room list.
#[cfg(not(target_family = "wasm"))]
pub(crate) async fn prune_stale_search_indexes(client: &Client, search_dir: &Path) {
    // Before the session: nothing was left in it yet.
    let joined = joined_room_ids(client, &LeftRooms::default());
    prune_search_dir_off_loop(search_dir, joined).await;
}

/// [`prune_search_dir`] on the blocking threads: an index is a folder of many files,
/// and the worker's loop must not stop for them.
#[cfg(not(target_family = "wasm"))]
pub(crate) async fn prune_search_dir_off_loop(search_dir: &Path, joined: HashSet<String>) {
    let search_dir = search_dir.to_owned();
    let _ = tokio::task::spawn_blocking(move || prune_search_dir(&search_dir, &joined)).await;
}

/// The browser keeps no index (no `experimental-search`): there is nothing to prune.
#[cfg(target_family = "wasm")]
pub(crate) async fn prune_search_dir_off_loop(_search_dir: &Path, _joined: HashSet<String>) {}

#[cfg(test)]
mod tests;
