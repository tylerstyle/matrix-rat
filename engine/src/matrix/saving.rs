//! A login with a password or by the browser, beside the worker's commands: how far it
//! may still be stopped.
//!
//! Up to the first change on disk, in the keyring or in the browser's storage a stop
//! drops it, and nothing has happened here. From then on ([`Saving::begins`]) it is
//! finished, whoever wants to stop it: cut short in between, it would leave the session
//! before set aside and none in its place, and the next start would ask for a login. (The
//! login by a QR code has a rule of its own to the same end: `session::by_code`.)
//!
//! The server knows nothing of a stop: a login by password that has been sent makes its
//! session there. One that is not saved here in the end is logged out again
//! ([`Saving::ask`]).

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use anyhow::Result;
use matrix_sdk::{Client, SendOutsideWasm};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::oneshot;

use super::{
    MatrixCmd, MatrixEvent, MatrixEventTx, NOT_CONNECTED, WorkerOptions, refuse_send,
    wait_panic_abandon,
};
use crate::rt;
use crate::time::Instant;

/// How long a login that is being saved may still take once the app is closing. With the
/// closing of its stores after it, within what the app waits for its worker then
/// (`shell::terminal`), and what another tab waits for the one it takes over from
/// (`web/src/tab_lock.rs`). Each answer of a keyring has a limit of its own, well below.
pub(super) const CLOSING_MOST: Duration = Duration::from_secs(5);

/// How long the server may take to log out a session that was not saved.
const LOGOUT_MOST: Duration = Duration::from_secs(30);

/// Whether a login has begun to change what is kept here.
#[derive(Debug, Default)]
pub(super) struct Saving {
    begun: AtomicBool,
    /// Tells the task of [`Self::ask`] that its session is kept. Dropped without a word,
    /// with the login, it is not.
    kept: Mutex<Option<oneshot::Sender<()>>>,
}

impl Saving {
    /// Said right before the first change, and again before any that may be it.
    pub(super) fn begins(&self) {
        self.begun.store(true, Ordering::SeqCst);
        if let Some(kept) = self.kept().take() {
            let _ = kept.send(());
        }
    }

    fn begun(&self) -> bool {
        self.begun.load(Ordering::SeqCst)
    }

    fn kept(&self) -> std::sync::MutexGuard<'_, Option<oneshot::Sender<()>>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends the login by password `request` of `client`, in a task of its own: stopped
    /// while the answer is on its way, the server has made the session all the same, and it
    /// would stay among the account's sessions, unknown to the user. The task sees the
    /// answer, and logs the session out if the login ends before it [`begins`](Self::begins)
    /// to be saved. `renewed` is the user and the device of a login again: that device's
    /// session is left alone, for logging it out would delete the device with its keys.
    pub(super) async fn ask<T>(
        &self,
        client: &Client,
        renewed: Option<(&str, &str)>,
        request: impl Future<Output = matrix_sdk::Result<T>> + SendOutsideWasm + 'static,
    ) -> matrix_sdk::Result<()> {
        let (kept, keeps) = oneshot::channel();
        let (answer, answered) = oneshot::channel();
        *self.kept() = Some(kept);
        let client = client.clone();
        let renewed = renewed.map(|(user, device)| (user.to_owned(), device.to_owned()));
        rt::spawn(async move {
            let result = request.await.map(|_| ());
            let made = result.is_ok();
            let _ = answer.send(result);
            if !made || keeps.await.is_ok() {
                return;
            }
            let session = client
                .user_id()
                .zip(client.device_id())
                .map(|(user, device)| (user.to_string(), device.to_string()));
            if session.is_none() || session == renewed {
                return;
            }
            let why = match rt::timeout(LOGOUT_MOST, client.matrix_auth().logout()).await {
                Ok(Ok(_)) => return,
                Ok(Err(err)) => crate::logsafe::kind(&err),
                Err(_) => crate::logsafe::TIMED_OUT,
            };
            tracing::warn!(%why, "could not log out a session that was not saved");
        });
        match answered.await {
            Ok(result) => result,
            // The task is gone without an answer.
            Err(gone) => Err(matrix_sdk::Error::UnknownError(Box::new(gone))),
        }
    }
}

/// How a login ended for the worker.
pub(super) enum Through<T> {
    Ended(Result<T>),
    /// The user stopped it in time: nothing has changed.
    Stopped,
    /// The app is closing: with the login that was saved all the same, if one was.
    Closing(Option<T>),
}

/// Runs `login` beside the command channel, so that Esc and quitting work at every stage,
/// up to where it began to be saved ([`Saving`]); `urls` is what it has to say meanwhile
/// (the page the user is to open). An app that closes after that waits for it, for
/// `closing_most`. A page that lost the session to another one ends at once, also then:
/// the write fence keeps what it still does off the other's session.
pub(super) async fn see_through<T>(
    login: impl Future<Output = Result<T>>,
    saving: &Saving,
    closing_most: Duration,
    mut urls: UnboundedReceiver<MatrixEvent>,
    commands: &mut UnboundedReceiver<MatrixCmd>,
    events: &MatrixEventTx,
    options: &mut WorkerOptions,
) -> Through<T> {
    tokio::pin!(login);
    // Once the app closes: until when the login is waited for.
    let mut closes_at: Option<Instant> = None;
    let mut open = true;
    loop {
        tokio::select! {
            biased;
            () = wait_panic_abandon() => return Through::Closing(None),
            result = &mut login => {
                if result.is_ok() {
                    // Said on every way there; a session in use is never logged out.
                    saving.begins();
                }
                if closes_at.is_none() {
                    while let Ok(event) = urls.try_recv() {
                        let _ = events.send(event);
                    }
                    return Through::Ended(result);
                }
                return Through::Closing(match result {
                    Ok(saved) => Some(saved),
                    Err(err) => {
                        // Nobody is left to tell.
                        tracing::warn!(why = %crate::logsafe::kind_any(&err), "login failed");
                        None
                    }
                });
            }
            Some(event) = urls.recv() => {
                let _ = events.send(event);
            }
            () = until(closes_at) => {
                tracing::warn!(
                    why = %crate::logsafe::TIMED_OUT,
                    "the app closed before a login was saved"
                );
                return Through::Closing(None);
            }
            command = commands.recv(), if open => match command {
                Some(MatrixCmd::Abandon) => return Through::Closing(None),
                Some(MatrixCmd::Shutdown) | None => {
                    if !saving.begun() {
                        return Through::Closing(None);
                    }
                    // Nothing comes after the end of the channel.
                    open = command.is_some();
                    closes_at.get_or_insert_with(|| Instant::now() + closing_most);
                }
                Some(MatrixCmd::CancelLogin) => {
                    if !saving.begun() {
                        return Through::Stopped;
                    }
                    let _ = events.send(MatrixEvent::LoginTooLateToStop);
                }
                Some(MatrixCmd::SearchHistory { enabled }) => {
                    options.search_history = enabled;
                }
                // Nothing is sent while a login is under way: a message or files go back
                // to their conversation. Another login is not taken either: this one's
                // end is what the login screen hears of.
                Some(command) => {
                    refuse_send(events, &command, NOT_CONNECTED);
                }
            },
        }
    }
}

async fn until(deadline: Option<Instant>) {
    match deadline {
        Some(at) => rt::sleep_until(at).await,
        None => std::future::pending().await,
    }
}
