//! What the app asks for ([`DevicesCmd`]). What it waits for is done in a task of its own and
//! answered, also when that panics; only adding a device with a QR code is not, once it was ended.
//! The rest needs no answer: a list that is closed, the digits of a new device, a hint that was
//! seen. What changes the sessions, their keys or the recovery has the list looked at again. All
//! tasks end with the session.

use std::future::{Future, pending};
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::ruma::OwnedDeviceId;
use matrix_sdk::{Client, SendOutsideWasm};
use tokio::sync::Notify;
use tokio::sync::mpsc::unbounded_channel;

use super::key_files::{export_keys, import_keys};
use super::list::watch;
use super::recovery_key::{new_recovery_key, set_up_recovery};
use super::sign_out::sign_out;
use super::{Devices, DevicesCmd, DevicesEvent, Granting, SignOutOutcome};
use crate::matrix::answer::{self, Listener as _, afterwards, answer};
use crate::matrix::crypto_handle::CryptoHandle;
use crate::matrix::dehydrated::{CatchOutcome, Catcher};
use crate::matrix::direct::Door;
use crate::matrix::grant::{self, GrantEnd, GrantStep, GrantSupport};
use crate::matrix::reason::explain;
use crate::matrix::sync_back::SyncBack;
use crate::matrix::{MatrixEvent, WorkerOptions, recovery, requests};
use crate::rt::{self, AbortHandle, JoinSet};

impl Devices {
    pub fn new(client: Client, events: crate::matrix::MatrixEventTx) -> Self {
        let (imported_tx, imported_rx) = unbounded_channel();
        Self {
            client,
            events,
            watcher: None,
            refresh: Arc::new(Notify::new()),
            tasks: JoinSet::new(),
            imported_tx,
            imported_rx,
            catcher: None,
            listening: None,
            budget: requests::STEP,
            granting: None,
            patience: grant::PATIENCE,
            door: Door::default(),
            sync_back: SyncBack::default(),
        }
    }

    /// With the session's door (the default never closes).
    pub(in crate::matrix) fn with_door(mut self, door: Door) -> Self {
        self.door = door;
        self
    }

    /// Looks after the device that catches messages while the account is logged out, from
    /// now to the end of the session. Off (nothing is asked of the server) until the user
    /// turns it on.
    pub fn catch_messages(&mut self, crypto: &CryptoHandle, options: &WorkerOptions) {
        if !options.catch_messages {
            return;
        }
        let catcher = Catcher::new(
            self.client.clone(),
            self.door.clone(),
            crypto.clone(),
            self.events.clone(),
            self.refresh.clone(),
            self.imported_tx.clone(),
        );
        self.listening = Some(catcher.listen());
        self.catcher = Some(catcher.clone());
        self.tasks.spawn(async move {
            crate::reply_guard::supervise_background_loop(
                "devices::look_after_catcher",
                move || catcher.clone().look_after(),
            )
            .await;
        });
    }

    /// The sync gets answers again: what the open window lacks is asked now.
    pub(in crate::matrix) fn sync_is_back(&self) {
        self.sync_back.tell();
    }

    /// Resolves each time keys were imported from a file: what is on screen may be
    /// readable now.
    pub async fn next_imported(&mut self) {
        if self.imported_rx.recv().await.is_none() {
            pending::<()>().await;
        }
    }

    pub fn handle(&mut self, command: DevicesCmd) {
        while self.tasks.try_join_next().is_some() {}
        let client = self.client.clone();
        let events = self.events.clone();
        let refresh = self.refresh.clone();
        let (door, budget) = (self.door.clone(), self.budget);
        match command {
            DevicesCmd::Watch(watch_id) => {
                if let Some(old) = self.watcher.take() {
                    old.abort();
                }
                if let Some(id) = watch_id {
                    let ended = DevicesEvent::List {
                        watch: id,
                        list: Err("Session updates stopped unexpectedly.".to_owned()),
                    };
                    self.watcher = Some(rt::spawn(answer::watch(
                        "devices::watch",
                        events.clone(),
                        MatrixEvent::Devices(ended),
                        watch(
                            client,
                            door,
                            self.catcher.clone(),
                            events,
                            refresh,
                            self.sync_back.returns(),
                            id,
                            budget,
                        ),
                    )));
                }
            }
            DevicesCmd::Rename {
                request,
                device_id,
                name,
            } => {
                let failed = |why: String| Err(format!("Could not rename the session: {why}"));
                self.change(
                    "devices::rename",
                    move |result| DevicesEvent::Renamed { request, result },
                    Err("Could not rename the session".to_owned()),
                    async move {
                        let device: OwnedDeviceId = device_id.into();
                        let renaming = client.rename_device(&device, name.trim());
                        let result = match rt::timeout(budget, renaming).await {
                            Ok(Ok(_)) => Ok(()),
                            Ok(Err(err)) => failed(explain(&err)),
                            Err(_) => failed(requests::TOO_SLOW.to_owned()),
                        };
                        // (What went wrong is told to the user; its text can name
                        // sessions and servers and stays out of the log.)
                        if result.is_err() {
                            tracing::warn!("a session could not be renamed");
                        }
                        result
                    },
                );
            }
            DevicesCmd::SignOut {
                request,
                device_id,
                password,
            } => {
                self.change(
                    "devices::sign_out",
                    move |outcome| DevicesEvent::SignedOut { request, outcome },
                    SignOutOutcome::Failed("Could not sign out the session".to_owned()),
                    async move {
                        // Natively each request ends with the client's timeout; the
                        // browser's SDK has none, so the wait is bounded here: the two
                        // requests of a sign-out with a password.
                        let outcome = rt::timeout(
                            budget.saturating_mul(2),
                            sign_out(&client, &device_id, password),
                        )
                        .await
                        .unwrap_or_else(|_| {
                            SignOutOutcome::Failed(format!(
                                "Could not sign the session out: {}",
                                requests::TOO_SLOW
                            ))
                        });
                        if matches!(outcome, SignOutOutcome::Failed(_)) {
                            tracing::warn!("a session could not be signed out");
                        }
                        if outcome == SignOutOutcome::Done {
                            // The crypto store forgets the device when the keys are
                            // fetched again.
                            own_keys_again(&client, &door, budget).await;
                        }
                        outcome
                    },
                );
            }
            DevicesCmd::ExportKeys {
                request,
                path,
                passphrase,
            } => {
                self.answer(
                    "devices::export_keys",
                    move |result| DevicesEvent::Exported { request, result },
                    Err("Could not export the message keys".to_owned()),
                    async move {
                        let result = export_keys(&client, path, passphrase).await;
                        // (The reason names the file; it is shown, not logged.)
                        if result.is_err() {
                            tracing::warn!("the message keys could not be exported");
                        }
                        result
                    },
                );
            }
            DevicesCmd::ImportKeys {
                request,
                path,
                passphrase,
            } => {
                let imported = self.imported_tx.clone();
                // (Looked at again: a backup takes the new keys up.)
                self.change(
                    "devices::import_keys",
                    move |result| DevicesEvent::Imported { request, result },
                    Err("Could not import the message keys".to_owned()),
                    async move {
                        let result = import_keys(&client, path, passphrase).await;
                        match &result {
                            Ok(_) => {
                                let _ = imported.send(());
                            }
                            Err(_) => {
                                tracing::warn!("the message keys could not be imported")
                            }
                        }
                        result
                    },
                );
            }
            DevicesCmd::SetUpRecovery { request, password } => {
                let catcher = self.catcher.clone();
                self.new_key(request, async move {
                    set_up_recovery(&client, &door, catcher.as_ref(), password).await
                });
            }
            DevicesCmd::ResetRecoveryKey { request, may_lose } => {
                let catcher = self.catcher.clone();
                self.new_key(request, async move {
                    new_recovery_key(&client, catcher.as_ref(), may_lose).await
                });
            }
            DevicesCmd::Catch { request, command } => {
                let catcher = self.catcher.clone();
                self.change(
                    "devices::catch",
                    move |outcome| DevicesEvent::Catch { request, outcome },
                    CatchOutcome::Failed(CATCH_FAILED.to_owned()),
                    async move {
                        match catcher {
                            Some(catcher) => catcher.handle(command).await,
                            None => CatchOutcome::Failed(CATCH_FAILED.to_owned()),
                        }
                    },
                );
            }
            DevicesCmd::CatchesAfterLogout { request } => {
                let catcher = self.catcher.clone();
                self.answer(
                    "devices::catches_after_logout",
                    move |caught| DevicesEvent::CatchesAfterLogout { request, caught },
                    false,
                    async move {
                        match catcher {
                            Some(catcher) => catcher.catches().await,
                            None => false,
                        }
                    },
                );
            }
            DevicesCmd::SaveRecoveryKey {
                request,
                dir,
                name,
                text,
            } => {
                self.answer(
                    "devices::save_recovery_key",
                    move |result| DevicesEvent::RecoveryKeySaved { request, result },
                    Err("Could not save the recovery key.".to_owned()),
                    recovery::save_key(dir, name, text),
                );
            }
            DevicesCmd::GrantSupport { request } => {
                self.answer(
                    "devices::grant_support",
                    move |support| DevicesEvent::GrantSupport { request, support },
                    GrantSupport::Unknown,
                    async move { grant::support(&client, budget).await },
                );
            }
            DevicesCmd::Grant { request } => {
                self.stop_granting();
                let (digits, typed) = unbounded_channel();
                let patience = self.patience;
                let task = self.change(
                    "devices::grant",
                    move |step| DevicesEvent::Grant { request, step },
                    GrantStep::Ended(GrantEnd::Failed),
                    async move {
                        // Each step on the way; the last one is the answer.
                        let tell = |step| {
                            events.tell(MatrixEvent::Devices(DevicesEvent::Grant { request, step }))
                        };
                        let end = grant::run(&client, typed, budget, patience, &tell).await;
                        if end == GrantStep::Done {
                            tracing::info!("a device was added with a QR code");
                            // So that the list shows the new device's keys.
                            own_keys_again(&client, &door, budget).await;
                        }
                        end
                    },
                );
                self.granting = Some(Granting {
                    request,
                    task,
                    digits,
                });
            }
            DevicesCmd::GrantDigits { request, digits } => {
                if let Some(granting) = &self.granting
                    && granting.request == request
                {
                    let _ = granting.digits.send(digits);
                }
            }
            DevicesCmd::GrantCancel { request } => {
                if self
                    .granting
                    .as_ref()
                    .is_some_and(|granting| granting.request == request)
                {
                    self.stop_granting();
                    // It may have come in all the same.
                    refresh.notify_one();
                }
            }
            DevicesCmd::DismissRecoveryHint => {
                self.tasks.spawn(async move {
                    recovery::dismiss_hint(&client).await;
                });
            }
            DevicesCmd::KeyConfirmed => {
                self.tasks.spawn(async move {
                    recovery::key_confirmed(&client).await;
                });
            }
        }
    }

    /// A shorter time for the code to be used in.
    #[cfg(all(test, not(target_family = "wasm")))]
    pub(in crate::matrix) fn set_patience(&mut self, patience: Duration) {
        self.patience = patience;
    }

    #[cfg(all(test, not(target_family = "wasm")))]
    pub(in crate::matrix) fn is_granting(&self) -> bool {
        self.granting.is_some()
    }

    /// Drops the exchange with another device, if one is under way: the SDK's future with
    /// it, wherever it was.
    fn stop_granting(&mut self) {
        if let Some(granting) = self.granting.take() {
            granting.task.abort();
        }
    }

    /// Does `work` in a task of its own, and tells what came of it.
    fn answer<R: SendOutsideWasm + 'static>(
        &mut self,
        label: &'static str,
        event: impl FnOnce(R) -> DevicesEvent + SendOutsideWasm + 'static,
        panicked: R,
        work: impl Future<Output = R> + SendOutsideWasm + 'static,
    ) -> AbortHandle {
        let event = |result| MatrixEvent::Devices(event(result));
        let events = self.events.clone();
        self.tasks
            .spawn(answer(label, events, event, panicked, work))
    }

    /// [`Self::answer`] for work that changes something: the list of sessions and the state of
    /// the recovery are looked at again then. Whatever came of it, as a change that failed or
    /// panicked may have reached the server.
    fn change<R: SendOutsideWasm + 'static>(
        &mut self,
        label: &'static str,
        event: impl FnOnce(R) -> DevicesEvent + SendOutsideWasm + 'static,
        panicked: R,
        work: impl Future<Output = R> + SendOutsideWasm + 'static,
    ) -> AbortHandle {
        let event = |result| MatrixEvent::Devices(event(result));
        let answered = answer(label, self.events.clone(), event, panicked, work);
        let refresh = self.refresh.clone();
        self.tasks.spawn(async move {
            answered.await;
            refresh.notify_one();
        })
    }

    pub fn stop(&mut self) {
        if let Some(watcher) = self.watcher.take() {
            watcher.abort();
        }
        self.tasks.abort_all();
        self.listening = None;
    }
}

impl Drop for Devices {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Fetches the keys of the account's devices, one of which has gone or come. That it has is told
/// whatever becomes of this.
async fn own_keys_again(client: &Client, door: &Door, budget: Duration) {
    let fetching = async {
        if let Some(user) = client.user_id() {
            let _ = door.ask_for_identity(client, user, budget).await;
        }
    };
    afterwards("devices::own_keys_again", budget, fetching).await;
}

const CATCH_FAILED: &str = "Something went wrong on this device.";

#[cfg(test)]
mod tests;
