//! Local repair for wedged 1-to-1 Olm sessions.
//!
//! `matrix-sdk-crypto 0.21.0` leaves two gaps when an incoming `m.room.encrypted`
//! to-device event fails Olm decryption (`OlmError::SessionWedged`):
//!
//! - When no Olm session exists for the sender device (`matrix-rust-sdk` #3427),
//!   `SessionManager::mark_device_as_wedged` does nothing.
//! - When an existing session is older than `UNWEDGING_INTERVAL` (1 h), the SDK claims a
//!   new one-time key and saves the fresh Olm session, but encrypts its `m.dummy` over the
//!   old session before saving the new one and puts the request in a queue that
//!   `OlmMachine::outgoing_requests` never drains (`matrix-rust-sdk` #7488).
//!
//! In both cases the receiver advances `to_device.since` past the missed `m.room_key`,
//! falls back to key backup (`"sender not confirmed"` / `InsecureSource`), and the sender
//! never learns that a new Olm session is needed and keeps using its current Megolm
//! session without re-sharing.
//!
//! This module listens for undecrypted to-device `m.room.encrypted` events (which the SDK
//! dispatches as raw `ToDeviceEvent<ToDeviceRoomEncryptedEventContent>` only when
//! decryption failed), waits briefly for the sync's outgoing key-claim step, resolves the
//! sender device from the local crypto store (falling back to one rate-limited
//! `/keys/query` only for senders locally known to share a joined encrypted room, or
//! briefly waiting on `devices_stream` for startup sync to populate the store without
//! ever querying unknown senders), and sends an encrypted `m.dummy` over the newest Olm
//! session via `Encryption::encrypt_and_send_raw_to_device`. That establishes (or uses
//! the freshly claimed) Olm session with a PreKey message so the sender bumps
//! `olm_wedging_index` and re-shares its active outbound Megolm session on the next
//! message.
//!
//! Here is what hears of these events ([`Unwedge`]) and what is kept of one ([`Candidate`]). What
//! becomes of it:
//!
//! | File | Holds |
//! |---|---|
//! | `unwedge/repair.rs` | the task that takes one after the other and sends the `m.dummy`; read it next |
//! | `unwedge/lookup.rs` | which device an event came from, and when the server is asked for it |
//! | `unwedge/pending.rs` | the events whose device is not known yet |
//! | `unwedge/limits.rs` | how often something is done, for one device and for all of them |

mod limits;
mod lookup;
mod pending;
mod repair;

use std::fmt;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::event_handler::EventHandlerHandle;
use matrix_sdk::ruma::OwnedUserId;
use matrix_sdk::ruma::events::ToDeviceEvent;
use matrix_sdk::ruma::events::room::encrypted::{
    EncryptedEventScheme, ToDeviceRoomEncryptedEventContent,
};
use repair::run_worker;
use tokio::sync::mpsc;

use super::direct::Door;
use crate::rt;

#[cfg(test)]
pub(super) use lookup::resolve_local_device;

/// Bounded queue from the sync event handler to the background repair task.
const QUEUE_CAP: usize = 16;
/// Upper bound on an untrusted Curve25519 key string (standard base64 is 43 bytes).
const MAX_SENDER_KEY_BYTES: usize = 128;
/// Short pause before sending so `SlidingSync`'s post-response `send_outgoing_requests`
/// gets first turn at claiming keys for `> 1 h` wedged sessions.
const SETTLE_DELAY: Duration = Duration::from_millis(250);

/// Active to-device UTD listener and background repair task for one logged-in client.
pub(crate) struct Unwedge {
    client: Client,
    handler: Option<EventHandlerHandle>,
    tasks: rt::JoinSet<()>,
}

impl Unwedge {
    /// Registers the to-device UTD listener and starts the bounded background repair task.
    /// Call once per logged-in client before starting sync.
    pub(super) async fn start(client: Client, door: Door) -> Self {
        let own_curve_key = client
            .encryption()
            .curve25519_key()
            .await
            .map(|k| k.to_base64());
        let own_user = client.user_id().map(ToOwned::to_owned);
        let own_device = client.device_id().map(ToOwned::to_owned);

        let (tx, rx) = mpsc::channel(QUEUE_CAP);
        let handler_own_key = own_curve_key.clone();
        let handler = client.add_event_handler(
            move |ev: ToDeviceEvent<ToDeviceRoomEncryptedEventContent>| {
                if let Some(candidate) = extract_candidate(&ev, handler_own_key.as_deref()) {
                    let _ = tx.try_send(candidate);
                }
                std::future::ready(())
            },
        );

        let mut tasks = rt::JoinSet::new();
        tasks.spawn(run_worker(
            client.clone(),
            door,
            rx,
            own_curve_key,
            own_user,
            own_device,
            SETTLE_DELAY,
        ));

        Self {
            client,
            handler: Some(handler),
            tasks,
        }
    }

    /// Detaches the event handler and cancels the background repair task.
    pub(crate) fn stop(mut self) {
        if let Some(handle) = self.handler.take() {
            self.client.remove_event_handler(handle);
        }
        self.tasks.abort_all();
    }
}

impl Drop for Unwedge {
    fn drop(&mut self) {
        if let Some(handle) = self.handler.take() {
            self.client.remove_event_handler(handle);
        }
    }
}

/// Sender identity extracted from an undecryptable Olm to-device event.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Candidate {
    pub(super) sender: OwnedUserId,
    pub(super) sender_key: String,
}

impl fmt::Debug for Candidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Candidate(..)")
    }
}

/// Synchronous, zero-await filter run directly inside the sync event handler.
fn extract_candidate(
    ev: &ToDeviceEvent<ToDeviceRoomEncryptedEventContent>,
    own_curve_key: Option<&str>,
) -> Option<Candidate> {
    let EncryptedEventScheme::OlmV1Curve25519AesSha2(olm) = &ev.content.scheme else {
        return None;
    };
    if olm.sender_key.is_empty() || olm.sender_key.len() > MAX_SENDER_KEY_BYTES {
        return None;
    }
    if let Some(own_key) = own_curve_key {
        if !olm.ciphertext.contains_key(own_key) {
            return None;
        }
    } else if olm.ciphertext.is_empty() {
        return None;
    }
    Some(Candidate {
        sender: ev.sender.clone(),
        sender_key: olm.sender_key.clone(),
    })
}

#[cfg(test)]
mod tests;
