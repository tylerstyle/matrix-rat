//! Keeping the session's tokens saved. The server replaces them from time to time; a task of the
//! session writes the new ones down each time, tries again when that failed (the app says so until it
//! works), and writes nothing while the write fence is up (`fence.rs`).
//!
//! How they are written is `session::save_tokens`.

use std::time::Duration;

use anyhow::Result;
use matrix_sdk::SessionChange;

use super::session;
use crate::matrix::fence::Unfenced;
use crate::paths::Paths;
use crate::rt;

/// How often a failed save of refreshed tokens is tried again.
pub(super) const TOKENS_RETRY: Duration = Duration::from_secs(30);

/// What a save of the session's tokens needs.
#[derive(Clone)]
pub(super) struct TokenSave {
    pub(super) paths: Paths,
    pub(super) client: matrix_sdk::Client,
    pub(super) passphrase: zeroize::Zeroizing<String>,
    pub(super) in_keyring: bool,
    pub(super) keyring_profile: Option<String>,
    pub(super) writes: TokenWrites,
}

impl TokenSave {
    /// For the tokens of the session `active`.
    pub(super) fn of(active: &session::ActiveSession, paths: &Paths, writes: &TokenWrites) -> Self {
        Self {
            paths: paths.clone(),
            client: active.client.clone(),
            passphrase: zeroize::Zeroizing::new(active.passphrase.clone()),
            in_keyring: active.in_keyring,
            keyring_profile: active.keyring_profile.clone(),
            writes: writes.clone(),
        }
    }

    /// Natively the session file is written whole and flushed to the disk, on the
    /// blocking threads (`session::save_tokens`).
    pub(super) async fn save(self) -> Result<()> {
        let Some(turn) = self.writes.turn().await else {
            return Ok(());
        };
        session::save_tokens(
            &self.paths,
            &self.client,
            &self.passphrase,
            self.in_keyring,
            self.keyring_profile.as_deref(),
            turn,
        )
        .await
    }
}

/// The writes of one session's tokens, one at a time.
///
/// A write is a step on the blocking threads, which goes on when the task that waits for
/// it is stopped. Were it not waited for at the end of a session, it could put the
/// session as it was into the file after that was marked as ended softly (the next start
/// would take it for a running one), forgotten or deleted.
#[derive(Clone)]
pub(super) struct TokenWrites(std::sync::Arc<tokio::sync::Semaphore>);

impl Default for TokenWrites {
    fn default() -> Self {
        Self(std::sync::Arc::new(tokio::sync::Semaphore::new(1)))
    }
}

impl TokenWrites {
    /// For one write, to be held until the file is written; `None` once the session has
    /// [ended](Self::end).
    async fn turn(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.0.clone().acquire_owned().await.ok()
    }

    /// Waits for the write that is under way. None begins after this.
    pub(super) async fn end(&self) {
        let _turn = self.turn().await;
        self.0.close();
    }
}

/// What came of a save of the session's tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TokensSave {
    Saved,
    Failed,
    /// Nothing was written: the write fence is up, so the saved session is not this
    /// page's to change. Still to be saved once the fence is down; nothing failed.
    Fenced,
}

/// Runs `save` unless the write fence is up (`fenced`).
pub(super) async fn save_unless_fenced(
    fenced: impl Fn() -> bool,
    save: impl Future<Output = Result<()>>,
) -> TokensSave {
    if fenced() {
        return TokensSave::Fenced;
    }
    match save.await {
        Ok(()) => TokensSave::Saved,
        // It came up while the save waited for its turn, and the save was refused.
        Err(_) if fenced() => TokensSave::Fenced,
        Err(err) => {
            tracing::error!(
                why = %crate::logsafe::kind_any(&err),
                "could not save refreshed tokens"
            );
            TokensSave::Failed
        }
    }
}

/// Saves the session each time the SDK refreshed its tokens (`save` says whether it
/// worked). A save that failed is tried again every `retry` until one works, and `tell`
/// hears when it starts to fail (`false`) and when it works again (`true`), for the app
/// to say so until then.
#[cfg(test)]
async fn keep_tokens_saved<F: Future<Output = TokensSave>>(
    changes: tokio::sync::broadcast::Receiver<SessionChange>,
    save: impl FnMut() -> F,
    tell: impl Fn(bool),
    retry: Duration,
) {
    let again = Unfenced::never();
    keep_tokens_saved_with_initial(changes, false, again, save, tell, retry).await;
}

/// Runs the token-saver loop, saving immediately when `save_now` is true (after a
/// supervised restart), on every `TokensRefreshed`/`Lagged` broadcast, and after a save that
/// failed or was [fenced](TokensSave::Fenced) every `retry` and when `again` asks for it (the
/// fence came down; with nothing to make up for it saves nothing: the record may have newer
/// tokens than this client by then). Starts with unknown saved state (`None`) so the first
/// save of each saver instance always reports `SessionSaved(saved)` and clears any stale
/// `"session not saved"` status left from an earlier saver or worker. A fenced save is not
/// told: the page is frozen or gone, and nothing went wrong.
pub(super) async fn keep_tokens_saved_with_initial<F: Future<Output = TokensSave>>(
    mut changes: tokio::sync::broadcast::Receiver<SessionChange>,
    mut save_now: bool,
    mut again: Unfenced,
    mut save: impl FnMut() -> F,
    tell: impl Fn(bool),
    retry: Duration,
) {
    use tokio::sync::broadcast::error::RecvError;
    let mut last_saved: Option<bool> = None;
    // Whether the last save wrote nothing, so that the tokens are still to be saved.
    let mut owed = false;
    loop {
        if save_now {
            save_now = false;
        } else {
            // The time to try again, or being asked to, is a reason to save as good as news.
            let try_again = async {
                if owed {
                    rt::sleep(retry).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            // Being asked comes first: after a freeze the time to try again is often over
            // at the same moment, and one save answers both.
            let change = tokio::select! {
                biased;
                () = again.again() => {
                    if !owed {
                        continue;
                    }
                    None
                }
                change = changes.recv() => Some(change),
                () = try_again => None,
            };
            match change {
                // Having missed news means tokens may have changed: save.
                Some(Ok(SessionChange::TokensRefreshed) | Err(RecvError::Lagged(_))) | None => {}
                Some(Ok(SessionChange::UnknownToken { .. })) => continue,
                Some(Err(RecvError::Closed)) => break,
            }
        }
        let outcome = save().await;
        owed = outcome != TokensSave::Saved;
        let saved = match outcome {
            TokensSave::Saved => true,
            TokensSave::Failed => false,
            TokensSave::Fenced => continue,
        };
        if last_saved != Some(saved) {
            last_saved = Some(saved);
            tell(saved);
        }
    }
}

#[cfg(test)]
mod tests;
