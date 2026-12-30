//! Requests of others and their steps: which of them mean this account and are of now, and what
//! becomes of a request. It is shown, declined, or left to another device of ours that can answer
//! it. One that the SDK did not take in is handed to it once more, after the keys of the sender's
//! devices were fetched.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use matrix_sdk::encryption::verification::VerificationRequestState;
use matrix_sdk::ruma::events::room::message::MessageType;
use matrix_sdk::ruma::events::{
    AnyMessageLikeEvent, AnySyncMessageLikeEvent, MessageLikeEvent, MessageLikeEventType,
};
use matrix_sdk::ruma::{MilliSecondsSinceUnixEpoch, OwnedUserId, UserId};

use super::flow::Target;
use super::own_identity::own_identity_verified;
use super::signing_keys::has_signing_keys;
use super::{Incoming, Verifier};
use crate::matrix::crypto_handle::CryptoHandle;
use crate::matrix::{MatrixEvent, requests};
use crate::text::sanitize_line;

/// A request or step further in the past or future than this is ignored (the SDK
/// allows ten minutes past and five minutes ahead; a few minutes of clock
/// difference are allowed for).
const FRESH_MS: u64 = 5 * 60 * 1000;

fn is_fresh_at(now: MilliSecondsSinceUnixEpoch, sent: MilliSecondsSinceUnixEpoch) -> bool {
    within(now, sent, FRESH_MS)
}

pub(super) fn within(
    now: MilliSecondsSinceUnixEpoch,
    sent: MilliSecondsSinceUnixEpoch,
    ms: u64,
) -> bool {
    u64::from(now.get()).abs_diff(sent.get().into()) < ms
}

pub(super) fn is_fresh(sent: MilliSecondsSinceUnixEpoch) -> bool {
    is_fresh_at(MilliSecondsSinceUnixEpoch::now(), sent)
}

/// A request by the id of its message, with that itself if it came in a chat.
type Asked = (String, Option<Box<AnyMessageLikeEvent>>);

/// The last request of each person whose requests are looked at again.
pub(super) type Looks = Arc<Mutex<BTreeMap<OwnedUserId, Asked>>>;

/// At how many people's requests at most; each look asks the server for their keys.
pub(super) const LOOKS_AT_ONCE: usize = 8;

/// Someone's place in [`Looks`], for as long as it lives.
pub(super) struct LookAgain {
    looks: Looks,
    sender: OwnedUserId,
}

impl LookAgain {
    /// `None` if they are looked at already (by this request from now on), or if there are
    /// too many.
    pub(super) fn begin(looks: &Looks, incoming: Incoming) -> Option<Self> {
        let Incoming {
            sender,
            flow_id,
            event,
            ..
        } = incoming;
        let mut open = looks.lock().ok()?;
        if let Some(last) = open.get_mut(&sender) {
            *last = (flow_id, event);
            return None;
        }
        if open.len() >= LOOKS_AT_ONCE {
            tracing::warn!("too many verification requests from unknown devices");
            return None;
        }
        open.insert(sender.clone(), (flow_id, event));
        Some(Self {
            looks: looks.clone(),
            sender,
        })
    }

    pub(super) fn last(&self) -> Option<Asked> {
        self.looks.lock().ok()?.get(&self.sender).cloned()
    }
}

impl Drop for LookAgain {
    fn drop(&mut self) {
        if let Ok(mut open) = self.looks.lock() {
            open.remove(&self.sender);
        }
    }
}

/// Hands the SDK the request of `sender` in `event`, if there is one. `false` while a
/// verification with them is going on, which is the answer to it then.
async fn offer(
    crypto: &CryptoHandle,
    sender: &UserId,
    event: Option<&AnyMessageLikeEvent>,
) -> bool {
    if let Some(event) = event {
        if crypto.verifies(sender).await {
            return false;
        }
        crypto.take_in(event).await;
    }
    true
}

/// An in-room verification request is for us only if it names us: in a room with
/// several people, everyone sees requests meant for someone else.
pub(super) fn addressed_to(msgtype: &MessageType, own: Option<&UserId>) -> bool {
    matches!(msgtype, MessageType::VerificationRequest(request) if Some(&*request.to) == own)
}

/// Who is asked in `event`, if that is a verification request.
pub(super) fn asks(event: &AnyMessageLikeEvent) -> Option<&UserId> {
    if let AnyMessageLikeEvent::RoomMessage(MessageLikeEvent::Original(message)) = event
        && let MessageType::VerificationRequest(request) = &message.content.msgtype
    {
        Some(&request.to)
    } else {
        None
    }
}

/// Whether this room event is a step of a verification taken by someone else just now
/// (anything after the request itself: ready, start, accept, key, mac, done, cancel).
/// The SDK may answer such a step by itself; see [`send_queued`](super::hurry::send_queued).
pub(super) fn in_room_step(event: &AnySyncMessageLikeEvent, own: Option<&UserId>) -> bool {
    is_step(
        &event.event_type(),
        event.sender(),
        event.origin_server_ts(),
        own,
    )
}

pub(super) fn is_step(
    kind: &MessageLikeEventType,
    sender: &UserId,
    sent: MilliSecondsSinceUnixEpoch,
    own: Option<&UserId>,
) -> bool {
    is_step_kind(kind)
        && Some(sender) != own
        // Not history that comes in when a room is first loaded, nor skewed far into the future.
        && is_fresh(sent)
}

/// Whether messages of this kind belong to a verification in a room, after the request.
pub(super) fn is_step_kind(kind: &MessageLikeEventType) -> bool {
    use MessageLikeEventType as T;
    matches!(
        kind,
        T::KeyVerificationReady
            | T::KeyVerificationStart
            | T::KeyVerificationAccept
            | T::KeyVerificationKey
            | T::KeyVerificationMac
            | T::KeyVerificationDone
            | T::KeyVerificationCancel
    )
}

impl Verifier {
    pub async fn on_incoming(&mut self, incoming: Incoming) {
        let user_id = incoming.sender.clone();
        let own = self.client.user_id() == Some(&*user_id);
        if self.elsewhere.has(&incoming.flow_id) {
            tracing::info!("a verification request that another device of ours has answered");
            self.crypto.leave(&user_id, &incoming.flow_id).await;
            return;
        }
        let Some(request) = self
            .client
            .encryption()
            .get_verification_request(&user_id, &incoming.flow_id)
            .await
        else {
            // Too old, or not taken in by the SDK. It could not be read when the sync brought
            // it ([`late`]), or this device does not know the sender's device (yet): one of our
            // own devices that just logged in (the server reports new devices with the next
            // sync, which can take a while), or someone whose devices were never fetched
            // (nothing was sent to them yet). A request in a chat is looked at once more; any
            // other has to be sent again, and gets through once the keys are fetched.
            if incoming.fresh {
                let hopeless = incoming.again || incoming.event.is_none();
                if !incoming.again {
                    self.look_again(incoming, own);
                }
                if !hopeless {
                    return;
                }
                let _ = self.events.send(MatrixEvent::ActionFailed(if own {
                    "A device of yours that this one did not know yet asked for verification. \
                     Ask again from that device."
                        .to_owned()
                } else {
                    format!(
                        "{} asked to verify you before this device knew their keys. \
                         Ask them to try again.",
                        sanitize_line(user_id.as_str())
                    )
                }));
            }
            return;
        };
        if request.we_started()
            || !matches!(request.state(), VerificationRequestState::Requested { .. })
        {
            return;
        }
        if !own && own_identity_verified(&self.client).await == Some(false) {
            // Not declined: it is over for the user's other devices then, too, and one of them
            // may be verified.
            tracing::info!("a verification request while this device is not verified");
            self.crypto.leave(&user_id, &incoming.flow_id).await;
            let told = crate::verify::asked_unverified(&sanitize_line(user_id.as_str()));
            let _ = self.events.send(MatrixEvent::ActionFailed(told));
            return;
        }
        if !own && !self.keys_may_come() && !has_signing_keys(&self.client).await {
            // The same: a comparison here would verify nobody.
            tracing::info!("a verification request while this device lacks the signing keys");
            self.crypto.leave(&user_id, &incoming.flow_id).await;
            let told = crate::verify::asked_without_keys(&sanitize_line(user_id.as_str()));
            let _ = self.events.send(MatrixEvent::ActionFailed(told));
            return;
        }
        if self.busy() {
            // One at a time. Say no rather than leave the sender waiting.
            tracing::info!(
                own,
                "declining a verification request while another one runs"
            );
            let _ = self.events.send(MatrixEvent::ActionFailed(format!(
                "Declined a verification request from {}: another verification is running",
                sanitize_line(user_id.as_str())
            )));
            self.spawn(async move {
                if let Err(err) = request.cancel().await {
                    tracing::warn!(why = %crate::logsafe::kind(&err), "could not decline a verification request");
                }
            });
            return;
        }
        self.launch(Some(request), Target::Own);
    }

    /// Hands the SDK the request `incoming`, which it did not take in when the sync brought
    /// it: it could not be read then, or the sender's device was not known. In that case
    /// their keys are fetched first, also where there is no message to hand over. What the write
    /// fence cuts short is fetched after it: the request may still wait for its answer.
    ///
    /// One look per person at a time, which goes by their last request: the SDK ends both
    /// when it is told of two. And not at more than a few people at once.
    pub(super) fn look_again(&mut self, incoming: Incoming, own: bool) {
        let Some(look) = LookAgain::begin(&self.looks, incoming) else {
            return;
        };
        let (client, crypto) = (self.client.clone(), self.crypto.clone());
        let (requests, door) = (self.requests.clone(), self.door.clone());
        self.spawn(async move {
            let sender = &look.sender;
            let Some((mut flow_id, mut event)) = look.last() else {
                return;
            };
            if !offer(&crypto, sender, event.as_deref()).await {
                return;
            }
            let keys = client.encryption();
            if keys
                .get_verification_request(sender, &flow_id)
                .await
                .is_none()
            {
                tracing::info!(own, "verification request from an unknown device");
                let fetched = door.ask_for_identity_whenever(&client, sender, requests::STEP);
                if let Err(unsaid) = fetched.await {
                    tracing::warn!(own, why = %unsaid.why(), "could not fetch the sender's keys");
                }
                let Some(last) = look.last() else {
                    return;
                };
                (flow_id, event) = last;
                if !offer(&crypto, sender, event.as_deref()).await {
                    return;
                }
            }
            if event.is_some() {
                let _ = requests.send(Incoming {
                    sender: sender.clone(),
                    flow_id,
                    fresh: true,
                    event: None,
                    again: true,
                });
            }
        });
    }
}

#[cfg(test)]
mod tests;
