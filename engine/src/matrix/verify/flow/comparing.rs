//! The comparison of the emoji, from the first step to the last. The SDK is followed step by step,
//! and it is looked at again when steps came together. When both have confirmed, this says what
//! came of it: between devices of one account only the signature counts, and another person is
//! verified only once ours is made.

use std::pin::Pin;
use std::time::Duration;

use futures::Stream;
use matrix_sdk::Client;
use matrix_sdk::encryption::verification::{SasState, SasVerification, VerificationRequest};
use matrix_sdk::ruma::{DeviceId, UserId};

use super::super::own_identity::own_identity_verified;
use super::super::signature::{
    Signature, no_signature, noted, own_device_trusted, own_signature, signature_arrived,
    signed_in_time,
};
use super::super::{SasEmoji, VerifyStage};
use super::{Flow, cancel_reason};

/// `Sas::changes`, boxed: `Send` on native, as the verification's task must be, and not in
/// the browser, where the stream is not `Send` (as matrix-sdk's own `BoxFuture`).
#[cfg(not(target_family = "wasm"))]
pub(super) type SasStream = Pin<Box<dyn Stream<Item = SasState> + Send>>;
#[cfg(target_family = "wasm")]
pub(super) type SasStream = Pin<Box<dyn Stream<Item = SasState>>>;

/// How often a comparison is looked at that the other side has finished already, and for
/// how long: half a minute, which its confirmation has to arrive.
pub(super) const LOOK_AGAIN: Duration = Duration::from_millis(250);
const LOOKS: u32 = 120;

impl Flow {
    /// The other side is done, the comparison here is not: its confirmation is still on
    /// the way, or has come after its `done` ([`CryptoHandle::done_again`]).
    ///
    /// [`CryptoHandle::done_again`]: crate::matrix::crypto_handle::CryptoHandle::done_again
    pub(super) async fn catch_up(&mut self, request: &VerificationRequest, sas: &SasVerification) {
        // (Before our own confirmation it is still the user's turn; and once the
        // comparison is over, its news say so.)
        let (Some(looked), SasState::Confirmed) = (&mut self.early, sas.state()) else {
            return;
        };
        *looked += 1;
        if *looked <= LOOKS {
            self.crypto.done_again(request).await;
            if sas.is_done() {
                // `done_again` ran outside sync, so what it queued (a signature upload on
                // the verified device, or secret requests on the new one) would otherwise
                // wait for the encryption sync's long poll.
                self.hurry.notify_one();
            }
            return;
        }
        tracing::warn!(
            flow = self.id,
            "the other side's confirmation of a verification never came"
        );
        self.show(VerifyStage::Cancelled {
            reason: "The other side finished, but its confirmation never arrived here, so \
                     nothing was verified. Verify again."
                .to_owned(),
        });
    }

    /// The comparison `new` has begun: from now on it says how this goes on.
    pub(super) async fn compare(
        &mut self,
        client: &Client,
        new: SasVerification,
        sas: &mut Option<SasVerification>,
        sas_changes: &mut Option<SasStream>,
    ) {
        // Subscribe first, then handle the current state.
        *sas_changes = Some(Box::pin(new.changes()));
        *sas = Some(new.clone());
        let state = new.state();
        self.on_sas(client, &new, state).await;
    }

    pub(super) async fn on_sas(&mut self, client: &Client, sas: &SasVerification, state: SasState) {
        let other = sas.other_device();
        self.set_peer(
            sas.other_user_id(),
            sas.own_user_id(),
            other.display_name(),
            other.device_id(),
        );
        // The device as this one's store knows it now: the comparison's copy is a
        // snapshot from its start.
        self.peer_verified = matches!(
            client.encryption().get_device(sas.other_user_id(), other.device_id()).await,
            Ok(Some(device)) if device.is_verified()
        );
        match state {
            SasState::Created { .. } | SasState::Accepted { .. } => {
                self.show(VerifyStage::Starting)
            }
            SasState::Started { .. } => {
                // The other side began the comparison: the user already agreed to verify.
                // Also where ours was the request (`we_started` says no more than that): if
                // both begin, one of the two beginnings counts, and it may be the other one.
                self.show(VerifyStage::Starting);
                if let Err(err) = sas.accept().await {
                    self.fail("accept the emoji comparison", err);
                }
            }
            SasState::KeysExchanged { emojis, decimals } => self.show(VerifyStage::Compare {
                emoji: emojis
                    .map(|sas| {
                        sas.emojis
                            .iter()
                            .map(|e| SasEmoji {
                                symbol: e.symbol.to_owned(),
                                name: e.description.to_owned(),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                decimals,
            }),
            // Shown once our confirmation is out (see `answer`), not as it is made.
            SasState::Confirmed => {}
            SasState::Done {
                verified_identities,
                ..
            } if self.own => {
                let own = sas.own_user_id();
                let told = verified_identities
                    .iter()
                    .any(|identity| identity.user_id() == own);
                self.finish_own(client, other.device_id(), told).await;
            }
            SasState::Done {
                verified_identities,
                ..
            } => {
                let user = sas.other_user_id();
                let told = verified_identities
                    .iter()
                    .any(|identity| identity.user_id() == user);
                self.finish(client, user, told).await;
            }
            SasState::Cancelled(info) => self.show(VerifyStage::Cancelled {
                reason: cancel_reason(info.cancel_code(), info.cancelled_by_us(), self.said_no),
            }),
        }
    }

    /// Both of the user's devices have confirmed. That the comparison is over does not say
    /// what came of it: the SDK leaves out an identity the other device did not vouch for
    /// (`told`: it vouched for the account's), and a device that is gone or has other keys by
    /// now. So the store is asked, for a moment: the SDK writes there just after it says that
    /// the comparison is over.
    ///
    /// This device is verified once the other one has signed it, too, which that does when it
    /// hears of our end of the comparison: only then the account's other devices, and other
    /// people, count this one as verified. If the identity is replaced meanwhile, the comparison
    /// confirmed the old one, and the new one's signature does not count.
    async fn finish_own(&mut self, client: &Client, other: &DeviceId, told: bool) {
        let verified = if self.this_device {
            let known = move || async move { own_identity_verified(client).await == Some(true) };
            told && noted(known).await
        } else {
            noted(move || own_device_trusted(client, other)).await
        };
        let mut signature = Signature::There;
        if verified && self.this_device {
            signature = own_signature(client).await;
            if signature == Signature::Missing {
                self.show(VerifyStage::Saving);
                signature = signed_in_time(client, &self.door).await;
            }
        }
        if signature == Signature::Missing {
            tracing::info!("the other device has not signed this one in time");
            self.show(VerifyStage::Unsigned);
            return;
        }
        self.show(if verified && signature == Signature::There {
            VerifyStage::Done
        } else {
            tracing::info!(
                this_device = self.this_device,
                told,
                "a comparison between our own devices verified nothing"
            );
            VerifyStage::Unconfirmed
        });
    }

    /// Both sides have confirmed. Another person counts as verified by our signature on
    /// their identity, which the SDK has made by now but keeps in memory until it is
    /// sent: if matrix-rat ended before, the verification would be lost without a word,
    /// for every device of ours. So it is done once the server shows the signature. Where
    /// the SDK has made none, they are not verified, and the user is told why: among the
    /// reasons is that their device did not vouch for their identity (`told`: it did).
    async fn finish(&mut self, client: &Client, user: &UserId, told: bool) {
        if let Some(why) = no_signature(client, user, told).await {
            let reason = why.reason(&self.peer);
            self.show(VerifyStage::Cancelled { reason });
            return;
        }
        self.show(VerifyStage::Saving);
        let stage = if signature_arrived(client, &self.door, user, &self.hurry).await {
            crate::matrix::identity::verified_here(client, user).await;
            VerifyStage::Done
        } else {
            tracing::warn!("the signature of a verification did not reach the server in time");
            VerifyStage::Cancelled {
                reason: format!(
                    "You both confirmed, but your server has not stored it yet. Keep matrix-rat \
                     open for a minute; if {} is not shown as verified then, verify again.",
                    self.peer
                ),
            }
        };
        self.show(stage);
    }
}

#[cfg(test)]
mod tests;
