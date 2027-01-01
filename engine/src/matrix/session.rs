//! Logging in, and keeping the session on disk between runs.
//!
//! In here is only what all of it shares: how work on the disk is kept off the worker's async
//! threads ([`on_disk`]). The rest, in the order of a session's life:
//!
//! | File | Holds |
//! |---|---|
//! | `homeserver.rs` | finding the server behind the address that the user typed |
//! | `by_password.rs`, `by_browser.rs`, `by_code.rs` | the three ways to log in |
//! | `new_login.rs` | a login that worked takes its place in the profile |
//! | `login_again.rs` | the same device logs in again and keeps its stores |
//! | `saved.rs` | the session file: the tokens, and where the passphrase is |
//! | `stores.rs`, `caches.rs` | opening the SDK's stores; what to do with a damaged cache |
//! | `restore.rs` | the app starts with the session that is there |
//! | `closing.rs` | the stores are closed, and nobody has them open any more |
//! | `ending.rs` | a logout, or the server ends the session: what is deleted, what stays |
//! | `set_aside.rs`, `left_queue.rs` | the stores of earlier logins; what still waited in them |
//!
//! Which kinds of login and session there are, and how an ended one is told, is in
//! `matrix/auth.rs`; the passphrases' keyring in `matrix/keyring.rs`; stopping a login that is
//! just being saved in `matrix/saving.rs`. The loop that runs a session is in
//! `matrix/session_loop.rs`.

mod by_browser;
pub(super) mod by_code;
mod by_password;
mod caches;
mod closing;
mod ending;
mod homeserver;
mod left_queue;
mod login_again;
mod new_login;
mod restore;
mod saved;
mod set_aside;
mod stores;

#[cfg(test)]
mod account_service_tests;
#[cfg(test)]
mod https_tests;
#[cfg(test)]
mod not_kept_tests;
#[cfg(test)]
mod stop_tests;
#[cfg(test)]
mod tls_front;
#[cfg(test)]
mod waiting_tests;

pub use super::auth::{ActiveSession, ReauthKind, ReauthTarget, RestoreOutcome};
pub(super) use by_browser::{login_browser_tracked, reauth_browser_tracked};
#[cfg(test)]
pub use by_password::{login_password, reauth_password};
pub(super) use by_password::{login_password_tracked, reauth_password_tracked};
#[cfg(test)]
pub(super) use closing::store_open_below;
pub(super) use closing::{CLOSE_MOST, clear_index, until_closed};
pub use closing::{close, close_for_good};
pub use ending::{clear, forget, mark_soft_logout};
pub(crate) use homeserver::PlainHttp;
pub(super) use homeserver::http_client;
pub(super) use left_queue::{
    LeftQueue, left_queues, mark_queue_taken, open_queue, open_state_store,
};
pub(super) use restore::restore_tracked;
#[cfg(test)]
pub use restore::{restore, restore_with};
pub use saved::save_tokens;
pub use set_aside::own_earlier_stores;
#[cfg(test)]
pub(crate) use stores::sqlite_store_config;
#[cfg(test)]
pub(super) use stores::{
    offline_client, offline_client_tracked, test_profile, test_profile_closes,
};

const DEVICE_NAME: &str = "matrix-rat";
/// Shown to the user by the homeserver during a browser login.
const CLIENT_URI: &str = "https://github.com/tylerstyle/matrix-rat";

/// Held only by code that runs on the blocking threads: [`on_disk`] makes one for each
/// step it runs (and the tests make their own). Every step of the session's disk work
/// (reading or writing the session file, which is flushed to the disk, renames, listing
/// a folder) takes it, so that none of them can be called from the worker's async code,
/// where it would hold up every task of that thread until the disk is done.
struct OnDisk(());

/// Runs `step`, one whole step of the session's disk work, on the blocking threads, and
/// waits for it without holding up the async ones. A step that panicked panics here, as
/// it would have in place.
async fn on_disk<T, F>(step: F) -> T
where
    F: FnOnce(&OnDisk) -> T + Send + 'static,
    T: Send + 'static,
{
    match tokio::task::spawn_blocking(move || step(&OnDisk(()))).await {
        Ok(done) => done,
        Err(stopped) => match stopped.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            // Not run: the runtime is shutting down, and the task that waits with it.
            Err(_) => std::future::pending().await,
        },
    }
}

/// For tests: a disk that takes the tokens of one session file only when it is told to.
#[cfg(test)]
pub(super) mod slow_disk {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use tokio::sync::oneshot;

    struct Held {
        path: PathBuf,
        begun: oneshot::Sender<()>,
        release: oneshot::Receiver<()>,
        done: oneshot::Sender<()>,
    }

    static HELD: Mutex<Vec<Held>> = Mutex::new(Vec::new());

    /// The next write of a file, as the test sees it.
    pub(in super::super) struct Slow {
        pub begun: oneshot::Receiver<()>,
        pub release: oneshot::Sender<()>,
        /// Ends when the file is written.
        pub done: oneshot::Receiver<()>,
    }

    /// Holds the next write of tokens into `path`.
    pub(in super::super) fn hold(path: &Path) -> Slow {
        let (begun_tx, begun) = oneshot::channel();
        let (release, release_rx) = oneshot::channel();
        let (done_tx, done) = oneshot::channel();
        HELD.lock().unwrap().push(Held {
            path: path.to_owned(),
            begun: begun_tx,
            release: release_rx,
            done: done_tx,
        });
        Slow {
            begun,
            release,
            done,
        }
    }

    /// Waits if this write is held. What it gives is to be kept until the file is written.
    pub(super) fn wait(path: &Path) -> Option<oneshot::Sender<()>> {
        let held = {
            let mut all = HELD.lock().unwrap();
            let at = all.iter().position(|held| held.path == path)?;
            all.swap_remove(at)
        };
        let _ = held.begun.send(());
        let _ = held.release.blocking_recv();
        Some(held.done)
    }
}

#[cfg(test)]
mod tests;
