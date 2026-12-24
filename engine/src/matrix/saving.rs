//! A login with a password or by the browser, beside the worker's commands: how far it
//! may still be stopped.
//!
//! Up to the first change on disk, in the keyring or in the browser's storage a stop
//! drops it, and nothing has happened here. From then on ([`Saving::begins`]) it is
//! finished, whoever wants to stop it: cut short in between, it would leave the session
//! before set aside and none in its place, and the next start would ask for a login. (The
//! login by a QR code has a rule of its own to the same end: `session::by_code`.)
//!
//! The server knows nothing of what happens here: a login that has been sent makes its
//! session there. One that is not saved here in the end, as it was stopped in time or
//! could not be saved, is logged out again ([`Saving::see`]).

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use matrix_sdk::{Client, SendOutsideWasm};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::oneshot;

use super::auth::renews;
use super::{
    Left, MatrixCmd, MatrixEvent, MatrixEventTx, NOT_CONNECTED, WorkerOptions, refuse_send,
    wait_panic_abandon,
};
use crate::locks::lock_or_recover;
use crate::rt;
use crate::time::Instant;

/// How long a login that is being saved may still take once the app is closing. With the
/// closing of its stores after it, within what the app waits for its worker then
/// (`shell::terminal`), and what another tab waits for the one it takes over from
/// (`web/src/tab_lock.rs`). Each answer of a keyring has a limit of its own, well below.
pub(super) const CLOSING_MOST: Duration = Duration::from_secs(5);

/// How long the server may take to log out a session that was not saved.
pub(super) const LOGOUT_MOST: Duration = Duration::from_secs(30);

/// The same while the app closes and nothing is changed here yet.
pub(super) const LOGOUT_CLOSING: Duration = Duration::from_millis(1500);

/// Said after why a login was not kept, where its session was logged out again.
const NOT_KEPT: &str = "The login was not kept: its new session was logged out again.";

/// The session of a login that was not kept. It names somebody, so it has no `Debug`.
pub(super) struct NotKept {
    /// What is left of it on the server.
    pub left: Left,
    /// The account it is of, if the server said so.
    pub account: Option<String>,
}

impl NotKept {
    /// What the user is told of it. The account is named: a login again as another one can
    /// have given that a device with the very name of the one whose keys are here.
    fn words(&self) -> String {
        if self.left == Left::Nothing {
            return NOT_KEPT.to_owned();
        }
        let account = self.account.as_deref().map_or_else(
            || "the account you logged in as".to_owned(),
            super::auth::shown_account,
        );
        format!(
            "The login was not kept, but its new session may be left in the list of devices of \
             {account}: sign it out there."
        )
    }
}

/// Whether a login has begun to change what is kept here, and what becomes of the session
/// the server made for it.
#[derive(Default)]
pub(super) struct Saving {
    begun: Arc<AtomicBool>,
    /// To the task of [`Self::see`], which can log that session out again.
    made: Mutex<Option<oneshot::Sender<Undo>>>,
    /// `None`: there was none, or it is kept.
    not_kept: Mutex<Option<NotKept>>,
}

/// To log a session out again, and to tell how that went.
struct Undo(oneshot::Sender<Option<NotKept>>);

impl Saving {
    /// Said right before the first change, and again before any that may be it.
    pub(super) fn begins(&self) {
        self.begun.store(true, Ordering::SeqCst);
    }

    fn begun(&self) -> bool {
        self.begun.load(Ordering::SeqCst)
    }

    /// Sends the login by password `request` of `client` ([`Self::see`]). `renewed` is the
    /// user and the device of a login again: that device's session is left alone, for
    /// logging it out would delete the device with its keys.
    pub(super) async fn ask<T>(
        &self,
        client: &Client,
        renewed: Option<(&str, &str)>,
        request: impl Future<Output = matrix_sdk::Result<T>> + SendOutsideWasm + 'static,
    ) -> matrix_sdk::Result<()> {
        let client = client.clone();
        let renewed = renewed.map(|(user, device)| (user.to_owned(), device.to_owned()));
        self.see(request, async move {
            let (user, device) = session_of(&client)?;
            if renewed.is_some_and(|(of, old)| renews((&of, &old), (&user, &device))) {
                return None;
            }
            let stays = |why: crate::logsafe::Why| {
                tracing::warn!(%why, "could not log out a session that was not saved");
                Left::Device
            };
            let left = match rt::timeout(LOGOUT_MOST, client.matrix_auth().logout()).await {
                Ok(Ok(_)) => Left::Nothing,
                Ok(Err(err)) => stays(crate::logsafe::kind(&err)),
                Err(_) => stays(crate::logsafe::TIMED_OUT),
            };
            Some(NotKept {
                left,
                account: Some(user),
            })
        })
        .await
    }

    /// Sends the login `request` in a task of its own: stopped while the answer is on its
    /// way, the server has made the session all the same, and it would stay among the
    /// account's sessions, unknown to the user. The task sees the answer, and logs the
    /// session out by `undo` if the login fails after it, or ends before it
    /// [`begins`](Self::begins) to be saved. (One that is cut off later may have been
    /// saved.) `undo` says what is left of the session; `None` where there is none to log
    /// out.
    pub(super) async fn see<T>(
        &self,
        request: impl Future<Output = matrix_sdk::Result<T>> + SendOutsideWasm + 'static,
        undo: impl Future<Output = Option<NotKept>> + SendOutsideWasm + 'static,
    ) -> matrix_sdk::Result<()> {
        let (made, fate) = oneshot::channel();
        let (answer, answered) = oneshot::channel();
        *lock_or_recover(&self.made) = Some(made);
        let begun = self.begun.clone();
        rt::spawn(async move {
            let _ = answer.send(request.await.map(|_| ()));
            match fate.await {
                Ok(Undo(tell)) => {
                    let _ = tell.send(undo.await);
                }
                // The login is gone without a word.
                Err(_) if !begun.load(Ordering::SeqCst) => {
                    undo.await;
                }
                Err(_) => {}
            }
        });
        match answered.await {
            Ok(result) => result,
            // The task is gone without an answer.
            Err(gone) => Err(matrix_sdk::Error::UnknownError(Box::new(gone))),
        }
    }

    /// The login failed: the session the server may have made for it is logged out again
    /// ([`Self::words`] has how that went). Nothing stops it any more.
    async fn undo(&self) {
        let Some(made) = lock_or_recover(&self.made).take() else {
            return;
        };
        self.begins();
        let (tell, told) = oneshot::channel();
        if made.send(Undo(tell)).is_ok()
            && let Ok(not_kept) = told.await
        {
            *lock_or_recover(&self.not_kept) = not_kept;
        }
    }

    /// The login gave its session back itself (`auth/browser.rs`), and this became of it:
    /// that is not done once more.
    #[cfg(target_family = "wasm")]
    pub(super) fn given_back(&self, not_kept: NotKept) {
        self.begins();
        drop(lock_or_recover(&self.made).take());
        *lock_or_recover(&self.not_kept) = Some(not_kept);
    }

    /// What the login screen says of the login that failed with `err`.
    pub(super) fn words(&self, err: &anyhow::Error) -> String {
        let why = format!("{err:#}");
        match &*lock_or_recover(&self.not_kept) {
            None => why,
            Some(not_kept) => {
                format!("{}. {}", why.trim_end_matches(['.', ' ']), not_kept.words())
            }
        }
    }
}

/// The user and the device `client` is logged in as.
pub(super) fn session_of(client: &Client) -> Option<(String, String)> {
    let (user, device) = client.user_id().zip(client.device_id())?;
    Some((user.to_string(), device.to_string()))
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
/// (the page the user is to open). One that fails ends once its session is logged out
/// again. An app that closes after that waits for it, for `closing_most`; before that, the
/// login is over, and the app waits for the logout of a session the server may have made
/// already, for [`LOGOUT_CLOSING`]. A page that lost the session to another one ends at
/// once, also then: the write fence keeps what it still does off the other's session.
pub(super) async fn see_through<T>(
    login: impl Future<Output = Result<T>>,
    saving: &Saving,
    closing_most: Duration,
    mut urls: UnboundedReceiver<MatrixEvent>,
    commands: &mut UnboundedReceiver<MatrixCmd>,
    events: &MatrixEventTx,
    options: &mut WorkerOptions,
) -> Through<T> {
    let mut login = Box::pin(async {
        let result = login.await;
        if result.is_err() {
            saving.undo().await;
        }
        result
    });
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
                        drop(login);
                        // After Esc its task goes on by itself; here it ends with the app.
                        let _ = rt::timeout(LOGOUT_CLOSING, saving.undo()).await;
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
