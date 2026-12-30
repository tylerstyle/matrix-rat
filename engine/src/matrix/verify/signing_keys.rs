//! The account's private keys, which a verified device gets from the one that verified it. The SDK
//! asks for them by itself; in here is whether they are there, how long they are waited for, and
//! asking for them again when the other device was not ready for the first request.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use matrix_sdk::Client;
use tokio::sync::Notify;

use super::signature::{Signature, own_signature};
use super::status::recovery_here;
use crate::matrix::RecoveryStatus;
use crate::matrix::crypto_handle::CryptoHandle;
use crate::rt;

/// This device holds the private self-signing and user-signing keys: what it needs to
/// verify the account's other devices and other people. The master key is left out:
/// some clients keep it to themselves.
pub(super) async fn has_signing_keys(client: &Client) -> bool {
    client
        .encryption()
        .cross_signing_status()
        .await
        .is_some_and(|status| status.has_self_signing && status.has_user_signing)
}

/// Whether this device still lacks any of the account's cross-signing private keys
/// (master, self-signing, user-signing) or the backup decryption key when recovery says
/// one is needed.
async fn needs_secrets(client: &Client) -> bool {
    let encryption = client.encryption();
    let complete = encryption
        .cross_signing_status()
        .await
        .is_some_and(|status| status.is_complete());
    if !complete {
        return true;
    }
    recovery_here(client).await == RecoveryStatus::NeedsKey
        && !encryption.backups().are_enabled().await
}

/// Hard cap on secret re-requests per verification after the other device has signed this
/// one.
pub(super) const MAX_SECRET_RETRIES: u8 = 2;

/// When [`await_signing_keys`] looks for the keys after this device is signed, and whether
/// to ask the other devices once more at that look (`(delay, ask_again)`).
///
/// Retries go out at 3 s and 15 s (at most two):
/// - 3 s leaves normal replies to the SDK's initial requests untouched so keys that arrive in
///   time cause no second request;
/// - 12 s between the two retries lets even a slow answer (3–9 s) to the first retry arrive
///   before the second replaces its request id in the store;
/// - 16 s after the last retry leaves the final request id unreplaced through the 30 s grace.
pub(super) const KEY_WAIT: [(Duration, bool); 7] = [
    (Duration::ZERO, false),
    (Duration::from_secs(1), false),
    (Duration::from_secs(2), true),
    (Duration::from_secs(1), false),
    (Duration::from_secs(3), false),
    (Duration::from_secs(8), true),
    (Duration::from_secs(16), false),
];

/// After this device was verified and signed: the other device sends it the signing keys it
/// lacks. When both sides confirm within one round trip, this device's `m.key.verification.done`
/// can overtake its own `m.key.verification.mac` at the other device (or a secret request can
/// arrive before `done`), so the other device does not trust this one yet when the first
/// `m.secret.request`s arrive and drops them. Once the other device's signature on this one is
/// present, this asks again up to [`MAX_SECRET_RETRIES`] times if any key is still missing.
pub(super) async fn await_signing_keys(
    client: &Client,
    crypto: &CryptoHandle,
    refresh: &Notify,
    hurry: &Notify,
    awaits_keys: &AtomicBool,
    key_wait: &[(Duration, bool)],
) {
    let mut retries = 0u8;
    for &(delay, ask) in key_wait {
        rt::sleep(delay).await;
        let signing = has_signing_keys(client).await;
        if signing {
            awaits_keys.store(false, Ordering::SeqCst);
        }
        let missing = needs_secrets(client).await;
        refresh.notify_one();
        if !missing {
            return;
        }
        if ask && retries < MAX_SECRET_RETRIES {
            if own_signature(client).await != Signature::There {
                tracing::info!("this device is no longer signed; stopping key wait");
                return;
            }
            if crypto.ask_for_missing_secrets(client).await {
                retries += 1;
                hurry.notify_one();
                tracing::info!(
                    attempt = retries,
                    "asking other devices again for missing keys"
                );
            }
        }
    }
    if !has_signing_keys(client).await {
        // The other device went offline or never sends the keys; the status says so, and the
        // app offers the way out.
        tracing::info!("this device is verified, but its signing keys did not come");
    }
}
