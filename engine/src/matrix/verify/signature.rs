//! What a comparison leaves behind is a signature, and only that counts. In here is whether the
//! account's identity has signed this device, and the wait for it after a comparison (it is the
//! other device that signs, a moment later). Also whether a signature made here has arrived: on a
//! device of ours by this device's own store, on another person by what the server answers. And why
//! none was made.

use std::future::Future;
use std::time::Duration;

use futures::{StreamExt, pin_mut};
use matrix_sdk::Client;
use matrix_sdk::ruma::{DeviceId, UserId};
use tokio::sync::Notify;

use super::hurry::HURRY;
use super::own_identity::{own_identity_verified, refresh_own_keys};
use super::signing_keys::has_signing_keys;
use super::status::verification_states;
use crate::matrix::direct::Door;
use crate::rt;

/// Whether the account's identity, as this device has confirmed it, has signed this device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Signature {
    /// It has: that makes this device verified.
    There,
    /// Not as far as is known here.
    Missing,
    /// The identity is one that this device has not confirmed, so its signature says nothing
    /// here.
    Unconfirmed,
}

pub(super) async fn own_signature(client: &Client) -> Signature {
    // One answer to both questions, about the identity as it was read once: it can be replaced
    // at any moment.
    if matches!(
        client.encryption().get_own_device().await,
        Ok(Some(device)) if device.is_verified_with_cross_signing()
    ) {
        Signature::There
    } else if own_identity_verified(client).await == Some(false) {
        Signature::Unconfirmed
    } else {
        Signature::Missing
    }
}

/// Whether a verification with another device of the account verifies this one. A device that
/// is verified but lacks the signing keys gets them with a new verification: it is the one
/// being verified then, too. So is one that is signed, but by an identity it has not confirmed.
pub(super) async fn needs_verifying(client: &Client) -> bool {
    !(own_signature(client).await == Signature::There && has_signing_keys(client).await)
}

/// How long the other device has to sign this one while the window says that it is waited
/// for. It does that as soon as it hears that the comparison is over, which takes a second or
/// two.
const SIGNED_WITHIN: Duration = Duration::from_secs(12);

/// Waits for the signature that makes this device verified ([`SIGNED_WITHIN`]), as long as the
/// identity stays the confirmed one. The server is asked again and again: the signature
/// otherwise shows up when it next mentions a change.
pub(super) async fn signed_in_time(client: &Client, door: &Door) -> Signature {
    let asking = async {
        for delay in [300, 700, 1000, 2000, 3000, 4000] {
            rt::sleep(Duration::from_millis(delay)).await;
            if own_signature(client).await == Signature::Missing {
                refresh_own_keys(client, door).await;
            }
            let signature = own_signature(client).await;
            if signature != Signature::Missing {
                return signature;
            }
        }
        Signature::Missing
    };
    rt::timeout(SIGNED_WITHIN, asking)
        .await
        .unwrap_or(Signature::Missing)
}

/// After how many seconds the server is asked for a signature that has not come in time, each
/// counted from the one before. The other device signs nothing any more once it has heard
/// nothing of the comparison for a minute (matrix-sdk 0.21).
const ASK_FOR_SIGNATURE: [u64; 4] = if cfg!(test) {
    [1, 2, 3, 4]
} else {
    [5, 10, 20, 40]
};

/// Goes on waiting for it while it can still come: until the last of [`ASK_FOR_SIGNATURE`]. A
/// sync can bring it in between, and later than that the status says so ([`watch_security`]).
///
/// [`watch_security`]: super::status::watch_security
pub(super) async fn signed_at_last(client: &Client, door: &Door) -> Signature {
    let encryption = client.encryption();
    let mut states = verification_states(&encryption);
    for delay in ASK_FOR_SIGNATURE {
        let ask = rt::sleep(Duration::from_secs(delay));
        pin_mut!(ask);
        loop {
            let signature = own_signature(client).await;
            if signature != Signature::Missing {
                return signature;
            }
            tokio::select! {
                Some(_) = states.next() => {}
                () = &mut ask => break,
            }
        }
        refresh_own_keys(client, door).await;
    }
    own_signature(client).await
}

/// Before each look at what a comparison between our own devices has changed in the store:
/// some four seconds in all.
const LOOKS_FOR_IT: [Duration; 7] = [
    Duration::ZERO,
    Duration::from_millis(50),
    Duration::from_millis(100),
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

/// Whether `there` holds now or in the next moments.
pub(super) async fn noted<F: Future<Output = bool>>(there: impl Fn() -> F) -> bool {
    for delay in LOOKS_FOR_IT {
        rt::sleep(delay).await;
        if there().await {
            return true;
        }
    }
    false
}

/// Whether this device trusts the account's device `device` now.
pub(super) async fn own_device_trusted(client: &Client, device: &DeviceId) -> bool {
    let Some(own) = client.user_id() else {
        return false;
    };
    matches!(
        client.encryption().get_device(own, device).await,
        Ok(Some(device)) if device.is_verified()
    )
}

/// Why a verification of another person makes no signature of ours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NoSignature {
    /// This device does not know the account's own identity for sure.
    ThisDevice,
    /// It lacks the key that signs people.
    Keys,
    /// The person has no identity that could be signed.
    Theirs,
    /// Their device did not say which one it is: it does not know it for sure itself.
    TheirDevice,
}

impl NoSignature {
    /// What the popup says when both sides have confirmed.
    pub(super) fn reason(self, peer: &str) -> String {
        match self {
            Self::ThisDevice => format!(
                "You both confirmed, but this device is not verified, so {peer} does not count \
                 as verified. Verify this device first, then them again."
            ),
            Self::Keys => format!(
                "You both confirmed, but this device lacks your signing keys, so {peer} does \
                 not count as verified. Get the keys first (Settings → Encryption), then verify \
                 them again."
            ),
            Self::Theirs => format!(
                "You both confirmed, but {peer} has no encryption identity yet, so only the \
                 device they used counts as verified."
            ),
            Self::TheirDevice => format!(
                "You both confirmed, but the device {peer} used is not verified itself, so they \
                 do not count as verified. Once they have verified it, verify each other again."
            ),
        }
    }
}

/// Whether anything keeps a verification of `user` from making a signature of ours that can
/// be seen: they have an identity, which their device vouched for (`told`), and this device has
/// the key that signs people and trusts its own identity.
pub(super) async fn no_signature(
    client: &Client,
    user: &UserId,
    told: bool,
) -> Option<NoSignature> {
    let encryption = client.encryption();
    if own_identity_verified(client).await != Some(true) {
        return Some(NoSignature::ThisDevice);
    }
    let status = encryption.cross_signing_status().await;
    if !status.is_some_and(|status| status.has_user_signing) {
        return Some(NoSignature::Keys);
    }
    match encryption.get_user_identity(user).await {
        // (Whoever is verified already stays it.)
        Ok(Some(theirs)) if told || theirs.is_verified() => None,
        Ok(Some(_)) => Some(NoSignature::TheirDevice),
        _ => Some(NoSignature::Theirs),
    }
}

/// How long the server has to show our signature of a person.
const STORED: Duration = Duration::from_secs(25);

/// Asks the server for the identity of `user` until our signature is on it, for as long
/// as [`STORED`]. This also teaches this device's own store that they are verified: the
/// SDK goes by what the server answers here, too.
pub(super) async fn signature_arrived(
    client: &Client,
    door: &Door,
    user: &UserId,
    hurry: &Notify,
) -> bool {
    let asking = async {
        for delay in [0, 200, 400, 800, 1600, 3000, 6000, 8000] {
            rt::sleep(Duration::from_millis(delay)).await;
            let answer = door.ask_for_identity_whenever(client, user, HURRY).await;
            if matches!(answer, Ok(Some(them)) if them.is_verified()) {
                return true;
            }
            // The last nudge was for a step of the other side; the signature may have been
            // queued after it (`Flow::catch_up`).
            hurry.notify_one();
        }
        false
    };
    rt::timeout(STORED, asking).await.unwrap_or(false)
}

#[cfg(test)]
mod tests;
