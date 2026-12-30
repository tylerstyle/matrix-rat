//! The stores of a session that is over are closed, and it is waited for until the system has
//! closed their files, too. Only then may anybody move, delete or open them again.
//!
//! What a logout deletes after that is in `ending.rs`.

use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
use std::time::Duration;

use matrix_sdk::Client;

use super::{OnDisk, on_disk};
use crate::matrix::auth::ActiveSession;
use crate::paths::Paths;

/// The longest the work on a store's folder waits for the store to be closed
/// ([`until_closed`]): a session's end for its own stores, a login for those of the
/// session before, a restore for what its first try opened.
pub(in crate::matrix) const CLOSE_MOST: Duration = Duration::from_secs(5);

/// How often [`until_closed`] looks again.
const CLOSE_LOOK: Duration = Duration::from_millis(10);

/// Whether a file in `dir` (below it, not `dir` itself) is open in this process; `None`
/// where that cannot be told (without `/proc`, as off Linux, or without `dir`). A file
/// deleted while open counts: what holds it may still use its name.
///
/// A store's folder waits for this before it is moved or deleted. The SDK closes a
/// store's SQLite connections on the blocking threads after the client that held them
/// is gone (`deadpool-sync` drops each one there, unawaited), and the last one to close
/// writes the journal (`-wal`) into the database, then deletes the journal's files by
/// their names. Moved or deleted before that, a store would get the journal written
/// into a damaged copy that was set aside (which makes it whole again), a database made
/// again in a folder that is being deleted (which then stays), or the journal of the new
/// store made in its place deleted from under it.
pub(super) fn open_in(disk: &OnDisk, dir: &Path) -> Option<bool> {
    let dir = std::fs::canonicalize(dir).ok()?;
    open_below(disk, &dir)
}

/// Whether a file below `dir`, a path as the system names it (no link in it), is open in
/// this process, also one deleted since (by the name it had); `None` without `/proc`.
fn open_below(_: &OnDisk, dir: &Path) -> Option<bool> {
    let fds = std::fs::read_dir("/proc/self/fd").ok()?;
    Some(fds.flatten().any(|fd| {
        std::fs::read_link(fd.path()).is_ok_and(|file| file != dir && file.starts_with(dir))
    }))
}

/// [`open_below`], for the worker's tests: whether a store a logout deleted is still
/// open.
#[cfg(test)]
pub(in crate::matrix) async fn store_open_below(dir: PathBuf) -> Option<bool> {
    on_disk(move |disk| open_below(disk, &dir)).await
}

/// Waits until no file in `dir` is open in this process ([`open_in`]), at most
/// [`CLOSE_MOST`]: whether none is (or that cannot be told).
///
/// A connection that one of the SDK's own tasks is just opening is not seen: it has no
/// file yet, and opens a moment later all the same. (Nor does `Client::pause` wait for it:
/// the SDK's pool counts a connection once it is open, matrix-sdk 0.21.) It reads and
/// closes again, so a store that stays where it is takes no harm.
pub(in crate::matrix) async fn until_closed(dir: &Path) -> bool {
    let deadline = crate::time::Instant::now() + CLOSE_MOST;
    loop {
        let folder = dir.to_owned();
        if on_disk(move |disk| open_in(disk, &folder)).await != Some(true) {
            return true;
        }
        if crate::time::Instant::now() >= deadline {
            return false;
        }
        crate::rt::sleep(CLOSE_LOOK).await;
    }
}

/// Closes the stores of `client`, at most [`CLOSE_MOST`]. A closed store refuses
/// everyone, also the SDK's own tasks, which may hold the client a while after its
/// session ended (its encryption setup asks the server): none of them opens a database
/// again, or writes into one, once the session is over.
pub(super) async fn pause(client: &Client) {
    match crate::rt::timeout(CLOSE_MOST, client.pause()).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            tracing::warn!(why = %crate::logsafe::kind(&err), "could not close the stores");
        }
        Err(_) => {
            tracing::warn!(why = %crate::logsafe::TIMED_OUT, "could not close the stores");
        }
    }
}

/// Closes the stores of `client`, whose files are in `store` ([`pause`]), lets the
/// client go, and waits until those files are closed ([`until_closed`]): whether they
/// are.
pub(super) async fn close_stores(client: Client, store: &Path) -> bool {
    pause(&client).await;
    drop(client);
    until_closed(store).await
}

/// Ends a session here, whatever comes next (a logout deletes its stores, a login sets
/// them aside, a restore opens them again): when this returns, its stores are closed and
/// so are their files ([`close_stores`]), unless either took longer than [`CLOSE_MOST`].
pub async fn close(paths: &Paths, active: ActiveSession) {
    if !close_stores(active.client, &paths.store_dir()).await {
        tracing::warn!("the stores of a session that ended were still open");
    }
}

/// [`close`], for a session whose search index is deleted next with its stores (a
/// logout, an expired session): the index is closed too, and its rooms' folders
/// deleted, before the client goes ([`clear_index`]). The SDK's own tasks may hold the
/// client a while longer, and with it the index of each room it opened, which writes
/// into the room's folder whenever it is given events; the folder of the index would
/// then be made again, or stay half deleted. When this returns, no file of the index is
/// open either, unless that took longer than [`CLOSE_MOST`].
pub async fn close_for_good(paths: &Paths, active: ActiveSession) {
    let client = active.client;
    pause(&client).await;
    clear_index(&client).await;
    drop(client);
    if !until_closed(&paths.store_dir()).await {
        tracing::warn!("the stores of a session that ended were still open");
    }
    if !until_closed(&paths.search_dir()).await {
        tracing::warn!("the search index of a session that ended was still open");
    }
}

/// Closes the search index of `client` and deletes its rooms' folders
/// ([`delete_index`]), at most [`CLOSE_MOST`]. The SDK deletes the folders in its async
/// function without leaving the thread, so this is a step on the blocking threads, as
/// all the session's disk work is ([`on_disk`]): a folder that will not go holds one of
/// those, never a thread the worker's tasks run on, and the session's end goes on
/// without it after [`CLOSE_MOST`].
pub(in crate::matrix) async fn clear_index(client: &Client) {
    let index = client.search_index().clone();
    let runtime = tokio::runtime::Handle::current();
    let cleared = on_disk(move |disk| delete_index(disk, &runtime, &index));
    match crate::rt::timeout(CLOSE_MOST, cleared).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            tracing::warn!(why = %crate::logsafe::kind(&err), "could not delete the search index");
        }
        Err(_) => {
            tracing::warn!(why = %crate::logsafe::TIMED_OUT, "could not delete the search index");
        }
    }
}

/// The SDK's [`clear`](matrix_sdk::search_index::SearchIndex::clear) of the search
/// index: it waits until nothing writes into the index, closes the index of every room,
/// and deletes their folders and its mark that the stored events were indexed (any
/// other file in the folder stays).
#[expect(
    clippy::disallowed_methods,
    reason = "a step on the blocking threads, which waits for an async function of the SDK \
              that deletes folders without leaving its thread"
)]
fn delete_index(
    _: &OnDisk,
    runtime: &tokio::runtime::Handle,
    index: &matrix_sdk::search_index::SearchIndex,
) -> std::io::Result<()> {
    runtime.block_on(index.clear())
}

/// Lets a client go whose session does not go on after its stores opened (a step after
/// that failed): its stores are closed first, as at a session's end ([`close_stores`]).
/// The SDK's own tasks may still hold it (once the session was restored, its
/// encryption setup asks the server), and what comes next deletes or opens the stores
/// at once: a logout from the login screen, a try again.
pub(super) async fn let_go(client: Client, paths: &Paths) {
    if !close_stores(client, &paths.store_dir()).await {
        tracing::warn!("the stores of a session that did not start were still open");
    }
}

#[cfg(test)]
mod tests;
