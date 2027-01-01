//! What the worker does while the app shows its login screen ([`Worker::wait_for_login`]): it waits
//! for a login by password, by the browser or by a code, or for "Try again" where the stored
//! session could not be opened. A session that the server ended softly waits here too, for the same
//! account to log in again or to log out.
//!
//! What a login is, and what it leaves on the disk, is in `session.rs`; how far one can still be
//! stopped in `saving.rs`.

use std::time::Duration;

#[cfg(not(target_family = "wasm"))]
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::mpsc::unbounded_channel;

use super::between_sessions::{NOT_CONNECTED, refuse_send};
use super::ended::Ended;
use super::home::Home;
use super::terminal_or_browser::{
    close_held_index_for_good, end_session, is_browser_panic_abandoned_any, keep_note_over_reload,
    wait_panic_abandon,
};
#[cfg(not(target_family = "wasm"))]
use super::{ActiveClientSlot, MatrixEventTx, WorkerOptions};
use super::{
    BigUploadCmd, Hold, Left, MatrixCmd, MatrixEvent, QrLoginEnd, QrLoginStep, Queued,
    ReauthTarget, Worker, auth, ended, saving, session, waited,
};
#[cfg(not(target_family = "wasm"))]
use crate::paths::Paths;

/// What came of waiting on the login screen.
pub(super) enum LoginNext {
    /// A login: its session, and a note for the user if there is one.
    Session(Box<session::ActiveSession>, Option<String>),
    /// "Try again" after a start that could not open the saved session.
    Retry,
}

/// Said when a login is asked for on a start blocked by a newer matrix-rat's session.
pub(super) const NEWER_NO_LOGIN: &str = "This profile was last used by a newer matrix-rat: use that \
     version (or a newer one). This one changes nothing here.";

impl Worker {
    /// Handles login (and soft-logout re-authentication) commands until one succeeds,
    /// starting with `first` if given (the browser's login started again by itself).
    /// Returns the active session and any non-fatal warning notice, or (after a start
    /// that was `blocked`) the user's "Try again"; `None` means shut down. A start
    /// blocked by a newer matrix-rat's session takes no login: it would set that aside.
    /// It waits on the login screen (or the re-authenticate form, with `reauth`, and the
    /// client of the session that ended softly, `held`) for a login, or what else ends
    /// the wait.
    pub(super) async fn wait_for_login(
        &mut self,
        mut reauth: Option<(ReauthTarget, String, bool, Option<String>)>,
        held: Option<matrix_sdk::WeakClient>,
        blocked: Option<Hold>,
        mut first: Option<MatrixCmd>,
    ) -> Option<LoginNext> {
        let Worker {
            paths,
            options,
            commands,
            events,
            fenced,
            ended,
            #[cfg(not(target_family = "wasm"))]
            client_slot,
            ..
        } = self;
        loop {
            if is_browser_panic_abandoned_any() {
                return None;
            }
            let next = match first.take() {
                Some(request) => request,
                None => tokio::select! {
                    biased;
                    () = wait_panic_abandon() => return None,
                    cmd = commands.recv() => cmd?,
                },
            };
            let request = match next {
                MatrixCmd::Shutdown | MatrixCmd::Abandon => return None,
                // The setting holds for the next session.
                MatrixCmd::SearchHistory { enabled } => {
                    options.search_history = enabled;
                    continue;
                }
                MatrixCmd::RetryRestore if blocked.is_some() => return Some(LoginNext::Retry),
                MatrixCmd::LoginPassword { .. }
                | MatrixCmd::LoginBrowser { .. }
                | MatrixCmd::LoginQr { .. }
                | MatrixCmd::ReauthPassword { .. }
                | MatrixCmd::ReauthBrowser
                    if blocked == Some(Hold::Newer) =>
                {
                    let _ = events.send(MatrixEvent::LoginFailed(NEWER_NO_LOGIN.to_owned()));
                    continue;
                }
                // It is not dropped when it is stopped, as the others are: it may have a
                // device to log out and a folder to delete.
                #[cfg(not(target_family = "wasm"))]
                MatrixCmd::LoginQr {
                    request,
                    homeserver,
                } if reauth.is_none() => {
                    match log_in_by_code(
                        paths,
                        options,
                        commands,
                        events,
                        client_slot,
                        request,
                        &homeserver,
                    )
                    .await
                    {
                        ByCode::LoggedIn(active) => {
                            client_slot.set(&active.client);
                            return Some(LoginNext::Session(active, None));
                        }
                        ByCode::Ended => continue,
                        ByCode::Closing => return None,
                    }
                }
                // Not in the browser app, and not to renew a session: it makes a new
                // device.
                MatrixCmd::LoginQr { request, .. } => {
                    let step = QrLoginStep::Ended {
                        end: QrLoginEnd::NotOffered,
                        left: Left::Nothing,
                    };
                    let _ = events.send(MatrixEvent::LoginQr { request, step });
                    continue;
                }
                request @ (MatrixCmd::LoginPassword { .. }
                | MatrixCmd::LoginBrowser { .. }
                | MatrixCmd::ReauthPassword { .. }
                | MatrixCmd::ReauthBrowser) => request,
                // "Log out" on the re-authenticate form: the session that waits for a
                // login again goes, here only (its token no longer works, so the server
                // cannot be told); then the login screen, as after any logout.
                MatrixCmd::Logout => {
                    if let Some((target, ..)) = reauth.take() {
                        // It was closed, but not for good: its search index is closed
                        // before the folders go, through what may still hold its client.
                        if let Some(held) = &held {
                            close_held_index_for_good(paths, held, Duration::from_secs(3)).await;
                        }
                        session::clear(paths, Some(&target)).await;
                        *ended = Ended::default();
                        keep_note_over_reload(auth::LOGGED_OUT_EXPIRED);
                        let _ = events.send(MatrixEvent::LoggedOut);
                        let _ = events.send(MatrixEvent::NeedLogin {
                            reason: Some(auth::LOGGED_OUT_EXPIRED.to_owned()),
                        });
                    }
                    continue;
                }
                // A message or files: there is no session to send them in, and they
                // go back to their conversation.
                command @ (MatrixCmd::Send { .. }
                | MatrixCmd::Edit { .. }
                | MatrixCmd::SendFiles { .. }
                | MatrixCmd::BigUpload(BigUploadCmd::Start { .. })
                | MatrixCmd::InThread { .. }) => {
                    refuse_send(events, &command, NOT_CONNECTED);
                    continue;
                }
                MatrixCmd::KeepDrafts {
                    user_id,
                    drafts,
                    unsent,
                } => {
                    let fence = || waited::fenced(fenced);
                    let kept = ended.keep(paths, &user_id, drafts, &unsent, fence).await;
                    let ended::Kept { places, noted } = kept;
                    if places.is_empty() && !noted {
                        continue;
                    }
                    let has_drafts = !places.is_empty();
                    let kept = MatrixEvent::DraftsKept {
                        user_id,
                        places,
                        noted,
                    };
                    let _ = events.send(kept);
                    // What the form's "Log out" loses was counted before the store had these.
                    if let Some((_, passphrase, ..)) = reauth
                        .as_ref()
                        .filter(|_| options.take_waited && has_drafts)
                    {
                        Queued::tell_of_ended(paths, passphrase, fenced, events).await;
                    }
                    continue;
                }
                // No login is under way that they could be for, and nothing to try again.
                MatrixCmd::CancelLogin
                | MatrixCmd::LoginQrDigits { .. }
                | MatrixCmd::RetryRestore => continue,
                // Anything else was meant for a session that has ended. (Of a draft the app has kept
                // the text: it comes with `KeepDrafts`, or is stored after the next login.)
                command => {
                    if command.home() == Home::Login {
                        command.has_no_arm();
                    }
                    continue;
                }
            };
            // A copy: the setting may change while the login goes on.
            let login_options = *options;
            // A login in the browser says on this channel which page is to be opened
            // (`BrowserLoginUrl`); `saving::see_through` hands that on to the app while the
            // login goes on.
            let (oauth_tx, oauth_rx) = unbounded_channel::<MatrixEvent>();
            let saving = saving::Saving::default();
            let login = async {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "filtered to login and reauth commands immediately above"
                )]
                match &request {
                    MatrixCmd::LoginPassword {
                        homeserver,
                        username,
                        password,
                    } => {
                        #[cfg(not(target_family = "wasm"))]
                        let s = session::login_password_tracked(
                            paths,
                            homeserver,
                            username,
                            password,
                            &login_options,
                            Some(client_slot),
                            &saving,
                        )
                        .await?;
                        #[cfg(target_family = "wasm")]
                        let s = session::login_password(
                            paths,
                            homeserver,
                            username,
                            password,
                            &login_options,
                            &saving,
                        )
                        .await?;
                        Ok((s, None))
                    }
                    MatrixCmd::LoginBrowser { homeserver } => {
                        #[cfg(not(target_family = "wasm"))]
                        let s = session::login_browser_tracked(
                            paths,
                            homeserver,
                            &oauth_tx,
                            &login_options,
                            Some(client_slot),
                            &saving,
                        )
                        .await?;
                        #[cfg(target_family = "wasm")]
                        let s =
                            session::login_browser(paths, homeserver, &oauth_tx, &login_options)
                                .await?;
                        Ok((s, None))
                    }
                    MatrixCmd::ReauthPassword { password } => {
                        let Some((target, passphrase, in_keyring, keyring_profile)) =
                            reauth.as_ref()
                        else {
                            anyhow::bail!(
                                "session is not awaiting re-authentication; please log in again"
                            );
                        };
                        #[cfg(not(target_family = "wasm"))]
                        let outcome = session::reauth_password_tracked(
                            paths,
                            target,
                            password,
                            passphrase,
                            *in_keyring,
                            keyring_profile.as_deref(),
                            &login_options,
                            Some(client_slot),
                            &saving,
                        )
                        .await?;
                        #[cfg(target_family = "wasm")]
                        let outcome = session::reauth_password(
                            paths,
                            target,
                            password,
                            passphrase,
                            *in_keyring,
                            keyring_profile.as_deref(),
                            &login_options,
                            &saving,
                        )
                        .await?;
                        let notice = (!outcome.kept_device).then(|| {
                            "Server issued a new device ID; started a fresh local store.".to_owned()
                        });
                        Ok((outcome.session, notice))
                    }
                    MatrixCmd::ReauthBrowser => {
                        let Some((target, passphrase, in_keyring, keyring_profile)) =
                            reauth.as_ref()
                        else {
                            anyhow::bail!(
                                "session is not awaiting re-authentication; please log in again"
                            );
                        };
                        #[cfg(not(target_family = "wasm"))]
                        let outcome = session::reauth_browser_tracked(
                            paths,
                            target,
                            &oauth_tx,
                            passphrase,
                            *in_keyring,
                            keyring_profile.as_deref(),
                            &login_options,
                            Some(client_slot),
                            &saving,
                        )
                        .await?;
                        #[cfg(target_family = "wasm")]
                        let outcome = session::reauth_browser(
                            paths,
                            target,
                            &oauth_tx,
                            passphrase,
                            *in_keyring,
                            keyring_profile.as_deref(),
                            &login_options,
                        )
                        .await?;
                        let notice = (!outcome.kept_device).then(|| {
                            "Server issued a new device ID; started a fresh local store.".to_owned()
                        });
                        Ok((outcome.session, notice))
                    }
                    _ => unreachable!("filtered above"),
                }
            };
            let through = saving::see_through(
                login,
                &saving,
                saving::CLOSING_MOST,
                oauth_rx,
                commands,
                events,
                options,
            );
            match through.await {
                saving::Through::Ended(Ok((active, notice))) => {
                    #[cfg(not(target_family = "wasm"))]
                    client_slot.set(&active.client);
                    return Some(LoginNext::Session(Box::new(active), notice));
                }
                saving::Through::Ended(Err(err)) => {
                    tracing::warn!(why = %crate::logsafe::kind_any(&err), "login failed");
                    let _ = events.send(MatrixEvent::LoginFailed(saving.words(&err)));
                }
                // By the user: nothing to report.
                saving::Through::Stopped => {}
                saving::Through::Closing(saved) => {
                    // It is there at the next start.
                    if let Some((active, _)) = saved {
                        end_session(paths, active).await;
                    }
                    return None;
                }
            }
        }
    }
}

/// How the login by a code ended for the worker's loop.
#[cfg(not(target_family = "wasm"))]
enum ByCode {
    LoggedIn(Box<session::ActiveSession>),
    /// Told already; the login screen goes on.
    Ended,
    /// The app is closing.
    Closing,
}

/// Runs the login `request` by a code beside the command channel, to its end: what stops
/// it (the user, the app closing) is passed on to it, and then it is waited for.
#[cfg(not(target_family = "wasm"))]
async fn log_in_by_code(
    paths: &Paths,
    options: &mut WorkerOptions,
    commands: &mut UnboundedReceiver<MatrixCmd>,
    events: &MatrixEventTx,
    client_slot: &ActiveClientSlot,
    request: u64,
    homeserver: &str,
) -> ByCode {
    use session::by_code::{Attempt, NotLoggedIn, Stop, Times, login};
    let (typed, digits) = unbounded_channel();
    let (stopper, stop) = tokio::sync::watch::channel(Stop::No);
    let tell = |step| {
        let _ = events.send(MatrixEvent::LoginQr { request, step });
    };
    // A copy: the setting may change while the login goes on.
    let login_options = *options;
    let login = login(
        Attempt {
            paths,
            homeserver,
            options: &login_options,
            slot: Some(client_slot),
            digits,
            stop,
            times: Times::default(),
        },
        tell,
    );
    tokio::pin!(login);
    let mut closing = false;
    let result = loop {
        tokio::select! {
            biased;
            result = &mut login => break result,
            command = commands.recv(), if !closing => match command {
                Some(MatrixCmd::Shutdown | MatrixCmd::Abandon) | None => {
                    closing = true;
                    stopper.send_replace(Stop::Quit);
                }
                Some(MatrixCmd::CancelLogin) => {
                    stopper.send_replace(Stop::Cancel);
                }
                Some(MatrixCmd::LoginQrDigits { request: of, digits }) => {
                    if of == request {
                        let _ = typed.send(digits);
                    }
                }
                Some(MatrixCmd::SearchHistory { enabled }) => {
                    options.search_history = enabled;
                }
                // Nothing is sent while a login is under way: a message or files go back
                // to their conversation.
                Some(command) => {
                    refuse_send(events, &command, NOT_CONNECTED);
                }
            },
        }
    };
    match result {
        // Complete before it could be stopped: it is there at the next start.
        Ok(active) if closing => {
            session::close(paths, active).await;
            ByCode::Closing
        }
        Ok(active) => ByCode::LoggedIn(Box::new(active)),
        Err(NotLoggedIn { end, left }) => {
            tell(QrLoginStep::Ended { end, left });
            if closing {
                ByCode::Closing
            } else {
                ByCode::Ended
            }
        }
    }
}
