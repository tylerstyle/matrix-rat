//! What the app is told of how the encryption of this device stands ([`Security`]): the task that
//! looks again whenever something about it may have changed, and how it finds out. And recovery as
//! this device has it, which the SDK's own word for it does not always say.

use std::future::pending;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::{Stream, StreamExt, pin_mut};
use matrix_sdk::Client;
use matrix_sdk::encryption::VerificationState;
use matrix_sdk::encryption::backups::BackupState;
use matrix_sdk::ruma::UserId;
use tokio::sync::Notify;

use super::hurry::can_ask_for_keys;
use super::own_identity::{
    OnServer, identity_published, made_here, own_identity_replaced, own_identity_verified,
};
use super::{BackupStatus, DeviceTrust, Identity, Security};
use crate::matrix::direct::Door;
use crate::matrix::own_keys::{self, OwnKeys};
use crate::matrix::requests::BOTH_TRIES;
use crate::matrix::sync_back::{Returns, SyncBack};
use crate::matrix::sync_state::recovery_status;
use crate::matrix::{MatrixEvent, RecoveryStatus};
use crate::rt;

/// Whether this device is verified, for a loop that turns for other things too, polled
/// only when it woke: an eyeball subscriber, which keeps a waker on every poll that
/// finds nothing new until the state changes (`wakers`).
pub(super) fn verification_states(
    encryption: &matrix_sdk::encryption::Encryption,
) -> crate::wakers::Woken<impl Stream<Item = VerificationState> + use<>> {
    crate::wakers::Woken::new(encryption.verification_state())
}

/// Recovery's state, for a loop that turns for other things too (the session loop and
/// [`watch_security`]), polled only when it woke: an eyeball subscriber, as
/// [`verification_states`] says.
pub(in crate::matrix) fn recovery_states(
    encryption: &matrix_sdk::encryption::Encryption,
) -> crate::wakers::Woken<impl Stream<Item = matrix_sdk::encryption::recovery::RecoveryState> + use<>>
{
    crate::wakers::Woken::new(encryption.recovery().state_stream())
}

/// Sends [`Security`] at the start and whenever it changes, for the whole session.
pub(super) async fn watch_security(
    client: Client,
    door: Door,
    events: crate::matrix::MatrixEventTx,
    refresh: Arc<Notify>,
    askable: Arc<AtomicBool>,
    own_keys: own_keys::Found,
    mut again: AskAgain,
) {
    let Some(user_id) = client.user_id().map(ToOwned::to_owned) else {
        return;
    };
    let encryption = client.encryption();
    // Polled on every turn (each change of anyone's devices is one), these kept a waker
    // more each time for the whole session; now only when they woke.
    let mut verification = verification_states(&encryption);
    let mut recovery = recovery_states(&encryption);
    let backup = encryption.backups().state_stream();
    let devices = encryption.devices_stream().await.ok();
    let identities = encryption.user_identities_stream().await.ok();
    pin_mut!(backup);
    let mut devices = devices.map(Box::pin);
    let mut identities = identities.map(Box::pin);

    let mut checks = IdentityChecks::default();
    let mut last = None;
    loop {
        again.returns.asks_now();
        let mut now = security(&client, &door, &user_id, &mut checks).await;
        now.own_keys = own_keys.get();
        askable.store(can_ask_for_keys(&client).await, Ordering::Relaxed);
        if last != Some(now) {
            tracing::info!(?now, "encryption status");
            let _ = events.send(MatrixEvent::Security(now));
            last = Some(now);
        }
        // Wait for anything that may have changed it.
        tokio::select! {
            Some(_) = verification.next() => {}
            Some(_) = recovery.next() => {}
            Some(_) = backup.next() => {}
            Some(updates) = async {
                match devices.as_mut() {
                    Some(stream) => stream.next().await,
                    None => pending().await,
                }
            } => {
                if !updates.new.contains_key(&user_id) && !updates.changed.contains_key(&user_id) {
                    continue;
                }
            }
            Some(updates) = async {
                match identities.as_mut() {
                    Some(stream) => stream.next().await,
                    None => pending().await,
                }
            } => {
                if !updates.new.contains_key(&user_id) && !updates.changed.contains_key(&user_id) {
                    continue;
                }
            }
            _ = refresh.notified() => {}
            () = again.returns.next(), if checks.unasked => {}
            () = rt::sleep(again.every), if checks.unasked => {}
        }
    }
}

/// When the server is asked again which identity the account has, while it does not answer that.
pub(super) struct AskAgain {
    /// As the sync is back.
    pub returns: Returns,
    /// And this often: nothing else may come that says so.
    pub every: Duration,
}

impl AskAgain {
    pub fn new(sync_back: &SyncBack) -> Self {
        Self {
            returns: sync_back.returns(),
            every: Duration::from_secs(30),
        }
    }
}

/// What the server said about the account's cross-signing identity.
#[derive(Default)]
pub(super) struct IdentityChecks {
    /// The account has none.
    confirmed_missing: bool,
    /// The identity this device created is on the server.
    published: bool,
    /// This device is verified, and whatever was made here is not marked as
    /// [`UNPUBLISHED`](super::own_identity::UNPUBLISHED) any more.
    out: bool,
    /// The server did not answer which identity the account has.
    unasked: bool,
}

/// How many devices this account has, and whether another one is cross-signed, so it
/// can vouch for this one. The stored device that catches messages is neither.
pub(in crate::matrix) async fn own_devices(client: &Client) -> (usize, bool) {
    let (Some(user_id), Some(own)) = (client.user_id(), client.device_id()) else {
        return (0, false);
    };
    match client.encryption().get_user_devices(user_id).await {
        Ok(devices) => {
            let devices: Vec<_> = devices.devices().filter(|d| !d.is_dehydrated()).collect();
            let other = devices
                .iter()
                .any(|d| d.device_id() != own && d.is_cross_signed_by_owner());
            (devices.len(), other)
        }
        Err(_) => (0, false),
    }
}

/// How this device stands, now that the account's identity has signed it: that counts once
/// the identity itself is verified here. Unknown while the store does not say.
async fn signed_device(client: &Client) -> DeviceTrust {
    match own_identity_verified(client).await {
        Some(true) => DeviceTrust::Verified,
        Some(false) => DeviceTrust::Unverified,
        None => DeviceTrust::Unknown,
    }
}

/// Whether the account has an identity, where none is marked as [`UNPUBLISHED`]. `holds_keys`:
/// this device has the signing keys of one, and is not signed by it.
///
/// [`UNPUBLISHED`]: super::own_identity::UNPUBLISHED
async fn known_identity(
    client: &Client,
    door: &Door,
    user_id: &UserId,
    holds_keys: bool,
    checks: &mut IdentityChecks,
) -> Identity {
    let encryption = client.encryption();
    match encryption.get_user_identity(user_id).await {
        // Made here but maybe never uploaded, by an earlier matrix-rat that did not mark it:
        // only the server can tell.
        Ok(Some(_)) if holds_keys && !checks.published => {
            match identity_published(client, user_id).await {
                Ok(true) => {
                    checks.published = true;
                    Identity::Present
                }
                Ok(false) => Identity::Missing,
                // Offline: believe the store.
                Err(_) => Identity::Present,
            }
        }
        Ok(Some(_)) => {
            checks.confirmed_missing = false;
            Identity::Present
        }
        Ok(None) if checks.confirmed_missing => Identity::Missing,
        // Not known locally (yet): ask the server. (Behind the write fence that waits: nothing else
        // comes after it that would have this looked at again.)
        Ok(None) => match door
            .ask_for_identity_whenever(client, user_id, BOTH_TRIES)
            .await
        {
            Ok(Some(_)) => Identity::Present,
            Ok(None) => {
                checks.confirmed_missing = true;
                Identity::Missing
            }
            Err(_) => {
                checks.unasked = true;
                Identity::Unknown
            }
        },
        Err(_) => Identity::Unknown,
    }
}

pub(super) async fn security(
    client: &Client,
    door: &Door,
    user_id: &UserId,
    checks: &mut IdentityChecks,
) -> Security {
    let encryption = client.encryption();
    let device = match encryption.get_own_device().await {
        Ok(Some(device)) if device.is_cross_signed_by_owner() => signed_device(client).await,
        Ok(Some(_)) => DeviceTrust::Unverified,
        _ => match encryption.verification_state().get() {
            VerificationState::Verified => signed_device(client).await,
            VerificationState::Unverified => DeviceTrust::Unverified,
            VerificationState::Unknown => DeviceTrust::Unknown,
        },
    };
    let cross_signing = client.encryption().cross_signing_status().await;
    let mut signing_keys = cross_signing
        .as_ref()
        .is_some_and(|status| status.has_self_signing && status.has_user_signing);
    let mut master_key = cross_signing.is_some_and(|status| status.has_master);
    // An identity made here may never have got out: only the server can tell. A device can be
    // signed by it all the same, since the keys of one that was not known there yet go up on
    // their own.
    let to_ask = match device {
        DeviceTrust::Verified => !checks.out,
        DeviceTrust::Unverified | DeviceTrust::Unknown => signing_keys && !checks.published,
    };
    let made = if to_ask {
        made_here(client, door).await
    } else {
        Ok(None)
    };
    checks.unasked = made.is_err();
    let device = match (&made, device) {
        (Ok(None | Some(OnServer::Ours)), DeviceTrust::Verified) => {
            checks.out = true;
            device
        }
        (Ok(Some(OnServer::Nothing | OnServer::Another)), DeviceTrust::Verified) => {
            DeviceTrust::Unverified
        }
        (Err(_), DeviceTrust::Verified) => DeviceTrust::Unknown,
        (_, DeviceTrust::Unverified | DeviceTrust::Unknown) => device,
    };
    let identity = match made {
        Ok(Some(OnServer::Nothing)) => Identity::Missing,
        Ok(Some(OnServer::Ours)) => {
            checks.published = true;
            Identity::Present
        }
        Ok(Some(OnServer::Another)) => {
            // The keys here are those of the one that was made here.
            (signing_keys, master_key) = (false, false);
            Identity::Present
        }
        Err(_) => Identity::Unknown,
        Ok(None) => {
            let holds_keys = signing_keys && device != DeviceTrust::Verified;
            known_identity(client, door, user_id, holds_keys, checks).await
        }
    };
    let backup = match encryption.backups().state() {
        BackupState::Unknown => BackupStatus::Inactive,
        BackupState::Creating | BackupState::Enabling | BackupState::Resuming => {
            BackupStatus::Enabling
        }
        BackupState::Downloading => BackupStatus::Downloading,
        BackupState::Enabled => BackupStatus::Enabled,
        BackupState::Disabling => BackupStatus::Disabling,
    };
    let (devices, other_devices) = own_devices(client).await;
    Security {
        device,
        identity,
        replaced: identity == Identity::Present && own_identity_replaced(client).await,
        signing_keys,
        master_key,
        other_devices,
        devices,
        recovery: recovery_here(client).await,
        backup,
        // (Not this one's to know: see `watch_security`.)
        own_keys: OwnKeys::There,
    }
}

/// The recovery state as the SDK keeps it, except that "incomplete" with every secret
/// it counts here after all (all the cross-signing keys, and the backup in use) is
/// ready. The SDK works the state out with requests to the server and sets what it
/// found when they end, so one begun before a recovery ended can land after the
/// recovery's own and put back its stale "incomplete" (matrix-sdk's
/// `Recovery::update_recovery_state`; a key query of this account, which the
/// recovery's signing of this device sets off, begins one), and that stays until
/// something else works it out again: the recovery key would be asked for again.
pub(in crate::matrix) async fn recovery_here(client: &Client) -> RecoveryStatus {
    let encryption = client.encryption();
    let status = recovery_status(encryption.recovery().state());
    if status == RecoveryStatus::NeedsKey
        && encryption
            .cross_signing_status()
            .await
            .is_some_and(|status| status.is_complete())
        && encryption.backups().are_enabled().await
    {
        return RecoveryStatus::Ready;
    }
    status
}

/// What the app is told of recovery, to ask for the recovery key by itself: as
/// [`recovery_here`], but nothing is asked for while the account's identity is one that took
/// the place of the one this device had verified. Then the way on is to look at who replaced
/// it, and the key the user has may belong to the identity before.
pub(in crate::matrix) async fn recovery_to_ask(client: &Client) -> RecoveryStatus {
    let status = recovery_here(client).await;
    if status == RecoveryStatus::NeedsKey && own_identity_replaced(client).await {
        return RecoveryStatus::Unknown;
    }
    status
}

#[cfg(test)]
mod tests;
