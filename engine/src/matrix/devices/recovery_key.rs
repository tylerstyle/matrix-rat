//! Making a recovery key, the first or another one, and what that means for the messages caught
//! while the account is logged out: the secret that opens them goes under the new key. Also the
//! hint that recovery can be set up. The keys themselves are made in `matrix/recovery/new_key.rs`.

use std::future::Future;

use matrix_sdk::{Client, SendOutsideWasm};
use zeroize::Zeroizing;

use super::{Devices, DevicesEvent};
use crate::matrix::answer::{Listener as _, caught};
use crate::matrix::dehydrated::{BeforeNewKey, Catcher, Rest};
use crate::matrix::direct::Door;
use crate::matrix::recovery::new_key::{self, Made, Which};
use crate::matrix::recovery::{self, RecoveryKey, RecoveryOutcome};
use crate::matrix::{MatrixEvent, WorkerOptions};

impl Devices {
    /// To be run once the recovery key was accepted on this device: fetches what was
    /// caught while the account was logged out, if it has that on.
    pub(in crate::matrix) fn after_recovery(
        &self,
        recovery_key: RecoveryKey,
    ) -> impl Future<Output = ()> + SendOutsideWasm + use<> {
        let catcher = self.catcher.clone();
        async move {
            if let Some(catcher) = catcher {
                catcher.after_recovery(&recovery_key).await;
            }
        }
    }

    /// Has `making` make a recovery key, and gives it to the user. What is left to do for the
    /// messages caught while the account is logged out comes after that: nobody waits for it,
    /// and a panic there answers nothing a second time, over the key on the screen.
    ///
    /// The limits and the catches are inside of `making`, where they cannot come between the user
    /// and a key that is made already ([`recovery::new_key`]): none belongs here.
    pub(super) fn new_key(
        &mut self,
        request: u64,
        making: impl Future<Output = Made<Rest>> + SendOutsideWasm + 'static,
    ) {
        let (events, refresh) = (self.events.clone(), self.refresh.clone());
        let catcher = self.catcher.clone();
        self.tasks.spawn(async move {
            let (outcome, rest) = making.await.told();
            events.tell(MatrixEvent::Devices(DevicesEvent::Recovery {
                request,
                outcome,
            }));
            refresh.notify_one();
            if let (Some(catcher), Some(rest)) = (catcher, rest) {
                caught("devices::after_recovery_key", (), catcher.finish(rest)).await;
            }
        });
    }

    /// Finds out, once, whether the app may offer to set up recovery: tells it with
    /// [`DevicesEvent::RecoveryHint`] if so. Not for a worker without a screen
    /// (`serve`'s, [`WorkerOptions::recovery_hint`]): it neither asks nor waits.
    pub fn offer_recovery_hint(&mut self, options: &WorkerOptions) {
        if !options.recovery_hint {
            return;
        }
        let client = self.client.clone();
        let events = self.events.clone();
        self.tasks.spawn(async move {
            // A key nobody may have comes first: the hint is for an account without
            // recovery.
            if recovery::key_unconfirmed(&client).await {
                let _ = events.send(MatrixEvent::Devices(DevicesEvent::KeyUnconfirmed));
            } else if recovery::hint_wanted(&client).await {
                let _ = events.send(MatrixEvent::Devices(DevicesEvent::RecoveryHint));
            }
        });
    }
}

/// Sets up key backup and recovery, and has what an earlier recovery left of the messages caught
/// while the account is logged out cleared away once the user has the key.
pub(in crate::matrix) async fn set_up_recovery(
    client: &Client,
    door: &Door,
    catcher: Option<&Catcher>,
    password: Option<Zeroizing<String>>,
) -> Made<Rest> {
    let before = recovery::ready_to_set_up(client, door, password);
    new_key::make(client, Which::First, before, |_, ()| async move {
        let rest = match catcher {
            Some(catcher) => Some(catcher.after_set_up().await),
            None => None,
        };
        (true, rest)
    })
    .await
}

/// Makes a new recovery key, with what it means for the messages caught while the account
/// is logged out: the secret that opens them goes under the new key and off the old one.
/// Where this device cannot open them, they are only given up if `may_lose` says so.
pub(in crate::matrix) async fn new_recovery_key(
    client: &Client,
    catcher: Option<&Catcher>,
    may_lose: bool,
) -> Made<Rest> {
    let before = async {
        let caught = match catcher {
            Some(catcher) => catcher.before_new_key().await,
            None => Ok(BeforeNewKey::Off),
        };
        let caught = match caught {
            Ok(BeforeNewKey::Lose { holds: true }) if !may_lose => {
                return Err(RecoveryOutcome::LosesCaught);
            }
            Ok(caught) => caught,
            Err(failed) => return Err(RecoveryOutcome::Failed(failed.to_owned())),
        };
        recovery::ready_for_another(client).await?;
        Ok(caught)
    };
    new_key::make(client, Which::Another, before, |key, caught| async move {
        let Some(catcher) = catcher else {
            return (true, None);
        };
        let (done, rest) = catcher.after_new_key(&key, caught).await;
        if !done {
            tracing::warn!(
                "the secret of the stored device is not under the new recovery key alone"
            );
        }
        (done, rest)
    })
    .await
}

#[cfg(test)]
mod tests;
