//! How a session ends ([`SessionEnd`]), and what follows. [`Worker::run_active_session`] runs a
//! session (`session_loop.rs`), and then does what its end asks for:
//!
//! - The program closes: the search index of every room that we are not in any more is deleted, and
//!   the worker stops. A page that lost its session to another one, or whose code crashed, stops
//!   without writing anything.
//! - The user logs out: the server is told, and the session is deleted.
//! - The server ended the login: the stores stay, if it ended softly, for the same device to log in
//!   again, else for what the next login takes out of them.
//! - The session failed: it stays open for a pause, in which the user can still log out or close
//!   the program. Then it is closed, and once nothing holds its client any more [`Worker::run`]
//!   opens it again. If something holds on to it, the worker stops, and the app asks the user to
//!   start the program anew.
//!
//! What is deleted from the disk, and what stays there, is in `session/ending.rs`; what the app is
//! answered during that while in `between_sessions.rs`.

use std::time::Duration;

use super::between_sessions::{
    ErrorRetryAction, FenceOutcome, wait_client_drop_fence, wait_session_error_retry,
};
use super::ended::Ended;
use super::keep_tokens::TokenWrites;
use super::reason::explain_any;
use super::terminal_or_browser::{
    before_logout, close_held_index_for_good, end_session, end_session_for_good,
    is_browser_panic_abandoned_any, keep_note_over_reload, wait_panic_abandon,
};
use super::{MatrixCmd, MatrixEvent, PendingAuth, Worker, auth, left, search, session};
use crate::rt;

pub(super) enum SessionEnd {
    Shutdown,
    /// Session ownership was lost (takeover after freeze or fatal JS trap): exit without
    /// writing drafts, uploads, tokens, or search-dir pruning (`H1` / `M1`).
    Abandoned,
    /// The server no longer accepts our token.
    Expired,
    /// The server rejected the token with `soft_logout = true`; keep device & store.
    SoftLogout,
    /// The user asked to log out.
    LoggedOut,
}

impl Worker {
    /// Runs one authenticated session to completion. Returns `false` if the worker should stop.
    pub(super) async fn run_active_session(
        &mut self,
        active: session::ActiveSession,
        post_notice: Option<String>,
        pending: &mut Option<PendingAuth>,
    ) -> bool {
        self.run_active_session_with_delays(
            active,
            post_notice,
            pending,
            Duration::from_secs(5),
            Duration::from_secs(3),
        )
        .await
    }

    pub(super) async fn run_active_session_with_delays(
        &mut self,
        active: session::ActiveSession,
        post_notice: Option<String>,
        pending: &mut Option<PendingAuth>,
        retry_delay: Duration,
        fence_timeout: Duration,
    ) -> bool {
        #[cfg(not(target_family = "wasm"))]
        self.client_slot.set(&active.client);
        self.ended = Ended::default();
        // Rooms left in this session, which a late sync answer must not bring back.
        let left = left::LeftRooms::default();
        let token_writes = TokenWrites::default();
        let outcome = self
            .run_session(&active, post_notice, &left, &token_writes)
            .await;
        // Before the session file is marked, forgotten, deleted or read again below.
        token_writes.end().await;
        match outcome {
            Ok(SessionEnd::Shutdown) => {
                let joined = search::joined_room_ids(&active.client, &left);
                drop(active);
                search::prune_search_dir_off_loop(&self.paths.search_dir(), joined).await;
                return false;
            }
            Ok(SessionEnd::Abandoned) => {
                drop(active);
                return false;
            }
            Ok(SessionEnd::SoftLogout) => {
                self.ended.note(&active);
                let (auth, marked) = self.end_soft_logout(active, &left).await;
                self.ended.gives_drafts = marked;
                *pending = Some(auth);
            }
            Ok(SessionEnd::Expired) => {
                self.ended.note(&active);
                let target = active.target.clone();
                end_session_for_good(&self.paths, active).await;
                self.ended.gives_drafts = session::forget(&self.paths, Some(&target)).await;
                *pending = Some(PendingAuth::Fresh {
                    reason: Some("Your session has expired. Please log in again.".to_owned()),
                });
            }
            Ok(SessionEnd::LoggedOut) => return self.log_out(active, pending).await,
            Err(err) => {
                let target = active.target.clone();
                // Track a weak handle to the outgoing `Client` on BOTH native and wasm32
                // so the A4-4 retry path never opens a second `Client` over the same
                // SQLite/IndexedDB stores while a stuck `SyncService` task still holds a
                // strong clone.
                let weak_client = active.client.downgrade();
                tracing::error!(why = %crate::logsafe::kind_any(&err), "session failed");
                self.emit(MatrixEvent::SessionRestarting);
                self.emit(MatrixEvent::Error(explain_any(&err)));
                // Keep the session on disk: this may be a temporary problem.
                // Try again shortly, unless told to stop or log out first (`A4-4`). The
                // session is closed once that is known, and always before its stores are
                // touched again: for good before a logout deletes them, as at any logout.
                if is_browser_panic_abandoned_any() {
                    drop(active);
                    return false;
                }
                match wait_session_error_retry(
                    &mut self.commands,
                    &mut self.options.search_history,
                    &self.events,
                    retry_delay,
                )
                .await
                {
                    ErrorRetryAction::Retry => {
                        end_session(&self.paths, active).await;
                        // Never open a second `Client` on the same SingleProcess SQLite /
                        // IndexedDB stores if an old background task still holds a strong
                        // clone. Keep polling commands during the fence so `Shutdown`/`Logout`
                        // take effect immediately.
                        match wait_client_drop_fence(
                            || weak_client.get().is_some(),
                            &mut self.commands,
                            &mut self.options.search_history,
                            &self.events,
                            fence_timeout,
                        )
                        .await
                        {
                            FenceOutcome::Dropped => {}
                            FenceOutcome::Shutdown => return false,
                            FenceOutcome::Logout => {
                                // Closed already, but not for good.
                                close_held_index_for_good(
                                    &self.paths,
                                    &weak_client,
                                    Duration::from_secs(3),
                                )
                                .await;
                                session::clear(&self.paths, Some(&target)).await;
                                keep_note_over_reload(auth::LOGGED_OUT_UNTOLD);
                                self.emit(MatrixEvent::LoggedOut);
                                *pending = Some(PendingAuth::Fresh {
                                    reason: Some(auth::LOGGED_OUT_UNTOLD.to_owned()),
                                });
                            }
                            FenceOutcome::TimedOut => {
                                tracing::error!(
                                    "previous Client still alive after session error; refusing to open a second Client on the same stores"
                                );
                                self.emit(MatrixEvent::WorkerNeedsRestart);
                                return false;
                            }
                        }
                    }
                    ErrorRetryAction::Shutdown => {
                        end_session(&self.paths, active).await;
                        return false;
                    }
                    ErrorRetryAction::Abandon => {
                        drop(active);
                        return false;
                    }
                    ErrorRetryAction::Logout => {
                        end_session_for_good(&self.paths, active).await;
                        session::clear(&self.paths, Some(&target)).await;
                        keep_note_over_reload(auth::LOGGED_OUT_UNTOLD);
                        self.emit(MatrixEvent::LoggedOut);
                        *pending = Some(PendingAuth::Fresh {
                            reason: Some(auth::LOGGED_OUT_UNTOLD.to_owned()),
                        });
                    }
                }
            }
        }
        true
    }

    /// Whether the session is this page's, asked right before what cannot be taken back. While
    /// the write fence is up (the page is frozen) nobody knows, and this waits for what the
    /// page says once it runs again: that the fence is down, or that another tab has the
    /// session. A page that ends before that leaves the session alone.
    async fn session_is_ours(&mut self) -> bool {
        while self.is_fenced() {
            let next = tokio::select! {
                () = wait_panic_abandon() => return false,
                next = self.commands.recv() => next,
            };
            if matches!(next, Some(MatrixCmd::Abandon | MatrixCmd::Shutdown) | None) {
                return false;
            }
        }
        true
    }

    /// The user's logout, once the session's work has stopped: at the server, then here, and
    /// neither for a session that another tab has taken over. Returns `false` if the worker
    /// should stop, as [`Self::run_active_session`].
    pub(super) async fn log_out(
        &mut self,
        active: session::ActiveSession,
        pending: &mut Option<PendingAuth>,
    ) -> bool {
        if !self.session_is_ours().await {
            drop(active);
            return false;
        }
        let target = active.target.clone();
        let mut reason = None;
        before_logout(&self.paths, &target).await;
        // Tell the server, but log out here even if it cannot be reached.
        match rt::timeout(Duration::from_secs(10), active.client.logout()).await {
            Ok(Ok(())) => {}
            outcome => {
                let why = match &outcome {
                    Ok(Err(err)) => crate::logsafe::kind(err),
                    _ => crate::logsafe::TIMED_OUT,
                };
                tracing::warn!(%why, "could not log out on the server");
                reason = Some(auth::LOGGED_OUT_UNTOLD.to_owned());
            }
        }
        // Closed before they are deleted: what still used them would make a
        // database again in the folder being deleted, or a room's index.
        end_session_for_good(&self.paths, active).await;
        session::clear(&self.paths, Some(&target)).await;
        if let Some(note) = &reason {
            keep_note_over_reload(note);
        }
        self.emit(MatrixEvent::LoggedOut);
        *pending = Some(PendingAuth::Fresh { reason });
        true
    }

    /// A session the server ended softly (its device may log in again): recorded as
    /// such, closed (not for good: a login again opens its stores again), and the
    /// folders of the rooms it left pruned from the search index; then what the
    /// re-authenticate form waits with, and whether it could be recorded.
    pub(super) async fn end_soft_logout(
        &self,
        active: session::ActiveSession,
        left: &left::LeftRooms,
    ) -> (PendingAuth, bool) {
        let target = active.target.clone();
        let passphrase = active.passphrase.clone();
        let in_keyring = active.in_keyring;
        let keyring_profile = active.keyring_profile.clone().filter(|_| in_keyring);
        let marked = session::mark_soft_logout(&self.paths, &active).await;
        if let Err(err) = &marked {
            tracing::warn!(why = %crate::logsafe::kind_any(err), "could not record soft logout state");
        }
        // (A page that may not write any more records nothing, and that is no error.)
        let marked = marked.is_ok() && !self.is_fenced();
        let joined = search::joined_room_ids(&active.client, left);
        let held = active.client.downgrade();
        end_session(&self.paths, active).await;
        search::prune_search_dir_off_loop(&self.paths.search_dir(), joined).await;
        let auth = PendingAuth::Reauth {
            target,
            passphrase,
            in_keyring,
            keyring_profile,
            reason: "Your session expired (soft logout). Log in again to keep this device and its verification.".to_owned(),
            held: Some(held),
        };
        (auth, marked)
    }
}
