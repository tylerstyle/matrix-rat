//! Where the worker in the terminal and the one in the browser's page part ways around a session:
//! each function is here twice, once for each, and the worker calls it without asking where it runs.
//! The page can lose its session to another tab, keeps its databases open until it goes, and loads
//! anew after a logout; the terminal closes its stores before anything else touches them.
//!
//! The sessions themselves are in `session.rs` and, for the browser, in `auth/browser.rs`.

use std::time::Duration;

use super::between_sessions::wait_weak_client_dropped;
use super::session;
#[cfg(target_family = "wasm")]
use crate::matrix::MatrixEvent;
use crate::matrix::{MatrixCmd, ReauthTarget};
use crate::paths::Paths;

#[cfg(target_family = "wasm")]
pub(super) fn is_browser_write_fenced_any() -> bool {
    session::is_browser_write_fenced()
}

#[cfg(not(target_family = "wasm"))]
pub(super) fn is_browser_write_fenced_any() -> bool {
    false
}

#[cfg(target_family = "wasm")]
pub(super) fn is_browser_panic_abandoned_any() -> bool {
    session::is_browser_panic_abandoned()
}

#[cfg(not(target_family = "wasm"))]
pub(super) fn is_browser_panic_abandoned_any() -> bool {
    false
}

#[cfg(target_family = "wasm")]
pub(super) async fn wait_panic_abandon() {
    session::wait_browser_panic_abandon().await;
}

#[cfg(not(target_family = "wasm"))]
pub(super) async fn wait_panic_abandon() {
    std::future::pending::<()>().await;
}

/// The browser's, right after the login screen was asked for: what a login by the
/// browser that came back without a session left for it (`MatrixEvent::BrowserLoginBack`),
/// and the login that starts again by itself after the token endpoint's
/// `invalid_client` (once), for the login screen (`reauth` false) or the login again.
#[cfg(target_family = "wasm")]
pub(super) fn browser_login_back(
    events: &crate::matrix::MatrixEventTx,
    reauth: bool,
) -> Option<MatrixCmd> {
    let (homeserver, restart) = session::take_back(reauth);
    if homeserver.is_some() || restart.is_some() {
        let _ = events.send(MatrixEvent::BrowserLoginBack {
            homeserver,
            again: restart.is_some(),
        });
    }
    restart
}

#[cfg(not(target_family = "wasm"))]
pub(super) fn browser_login_back(
    _events: &crate::matrix::MatrixEventTx,
    _reauth: bool,
) -> Option<MatrixCmd> {
    None
}

/// The browser's: a note of a logout for the login screen after the reload that follows
/// (`OsRequest::Reload`). Natively the login screen comes without one.
#[cfg(target_family = "wasm")]
pub(super) fn keep_note_over_reload(note: &str) {
    session::keep_note(note);
}

#[cfg(not(target_family = "wasm"))]
pub(super) fn keep_note_over_reload(_note: &str) {}

/// The browser's: before the server is told of a logout, the record and the stores'
/// passphrase go (the client holds its token in memory), so that a page closed meanwhile
/// does not keep the session. Natively the session's files go after: the client uses
/// them until it is done.
#[cfg(target_family = "wasm")]
pub(super) async fn before_logout(paths: &Paths, target: &ReauthTarget) {
    session::drop_before_logout(paths, target).await;
}

#[cfg(not(target_family = "wasm"))]
pub(super) async fn before_logout(_paths: &Paths, _target: &ReauthTarget) {}

/// A session that ends here (but at quitting): natively its stores are closed, and their
/// files, before what comes next touches them (`session::close`): a logout deletes
/// them, a login sets them aside, a restore opens them again.
#[cfg(not(target_family = "wasm"))]
pub(super) async fn end_session(paths: &Paths, active: session::ActiveSession) {
    session::close(paths, active).await;
}

/// The browser's: the SDK keeps its databases open until the page goes, and nothing
/// here moves or deletes them while it does (`session::clear`).
#[cfg(target_family = "wasm")]
pub(super) async fn end_session(_paths: &Paths, active: session::ActiveSession) {
    drop(active);
}

/// A session that ends for good, whose stores and search index are deleted next (a
/// logout, an expired session): natively as [`end_session`], and its search index is
/// closed too and its rooms' folders deleted (`session::close_for_good`).
#[cfg(not(target_family = "wasm"))]
pub(super) async fn end_session_for_good(paths: &Paths, active: session::ActiveSession) {
    session::close_for_good(paths, active).await;
}

/// The browser's, as [`end_session`].
#[cfg(target_family = "wasm")]
pub(super) async fn end_session_for_good(_paths: &Paths, active: session::ActiveSession) {
    drop(active);
}

/// Before a logout deletes the folders of a session that [`end_session`] closed, but
/// not for good, while the SDK's own tasks may still hold its client (a logout during
/// the drop fence of a restart). With the client goes the index of each room it opened,
/// which writes into the room's folder whenever it is given events; the folder would
/// then be made again, or stay half deleted. So, as at any other logout
/// (`session::close_for_good`), the index is closed through that hold and its rooms'
/// folders deleted; then the hold is waited for (at most `wait`), and the index's
/// files.
#[cfg(not(target_family = "wasm"))]
pub(super) async fn close_held_index_for_good(
    paths: &Paths,
    weak_client: &matrix_sdk::WeakClient,
    wait: Duration,
) {
    if let Some(client) = weak_client.get() {
        session::clear_index(&client).await;
    }
    if !wait_weak_client_dropped(|| weak_client.get().is_some(), wait).await {
        tracing::warn!("the client of a session that ended was still held at logout");
    }
    if !session::until_closed(&paths.search_dir()).await {
        tracing::warn!("the search index of a session that ended was still open");
    }
}

/// The browser's: it keeps no search index (the SDK's search is built natively only);
/// the hold is waited for, as natively.
#[cfg(target_family = "wasm")]
pub(super) async fn close_held_index_for_good(
    _paths: &Paths,
    weak_client: &matrix_sdk::WeakClient,
    wait: Duration,
) {
    if !wait_weak_client_dropped(|| weak_client.get().is_some(), wait).await {
        tracing::warn!("the client of a session that ended was still held at logout");
    }
}
