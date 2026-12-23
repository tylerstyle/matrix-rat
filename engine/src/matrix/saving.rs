//! A login with a password or by the browser, beside the worker's commands: how far it
//! may still be stopped.
//!
//! Up to the first change on disk, in the keyring or in the browser's storage a stop
//! drops it, and nothing has happened here. From then on ([`Saving::begins`]) it is
//! finished, whoever wants to stop it: cut short in between, it would leave the session
//! before set aside and none in its place, and the next start would ask for a login. (The
//! login by a QR code has a rule of its own to the same end: `session::by_code`.)

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use tokio::sync::mpsc::UnboundedReceiver;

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

/// Whether a login has begun to change what is kept here.
#[derive(Debug, Default)]
pub(super) struct Saving(AtomicBool);

impl Saving {
    /// Said right before the first change, and again before any that may be it.
    pub(super) fn begins(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    fn begun(&self) -> bool {
        self.0.load(Ordering::SeqCst)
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
