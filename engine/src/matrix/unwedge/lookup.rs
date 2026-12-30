//! Which device a broken event came from. The SDK's own store is asked first. If it does not know
//! the device and the sender shares an encrypted room with the user, the server is asked for the
//! sender's devices, at most once in an hour ([`resolve_initial`]). An event that no device is
//! found for waits. Every later look is in what is known here alone ([`recheck_pending`],
//! [`resolve_from_updates`]), so a stranger cannot make the app ask the server.

use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::encryption::identities::{Device, DeviceUpdates};
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::ruma::{OwnedDeviceId, UserId};

use super::Candidate;
use super::limits::{Decision, Limiter, PeerDevice};
use super::pending::PendingDevices;
use crate::logsafe;
use crate::matrix::direct::Door;
use crate::time::Instant;

/// Time budget for one fallback `/keys/query` for a known shared-room peer whose device
/// keys have not yet reached the local crypto store.
const KEYS_QUERY_TIMEOUT: Duration = Duration::from_secs(10);

/// Abstract local/peer device resolution used by [`resolve_initial`] and
/// [`recheck_pending`] so room-scan bounds and query-limiter ordering are unit-tested
/// directly without a live homeserver.
pub(super) trait PeerLookup {
    type Device;

    async fn local_device(&self, candidate: &Candidate) -> Option<Self::Device>;
    async fn shares_encrypted_room(&self, sender: &UserId) -> bool;
    async fn query_user(&self, sender: &UserId) -> bool;
}

pub(super) struct ClientPeerLookup<'a> {
    pub(super) client: &'a Client,
    /// The session's: behind its write fence nobody is asked.
    pub(super) door: &'a Door,
}

impl PeerLookup for ClientPeerLookup<'_> {
    type Device = Device;

    async fn local_device(&self, candidate: &Candidate) -> Option<Self::Device> {
        resolve_local_device(self.client, candidate).await
    }

    async fn shares_encrypted_room(&self, sender: &UserId) -> bool {
        shares_encrypted_room(self.client, sender).await
    }

    async fn query_user(&self, sender: &UserId) -> bool {
        // (Asked again after the fence: the limiter lets nobody ask for them a second time soon.)
        let asking = self
            .door
            .ask_for_identity_whenever(self.client, sender, KEYS_QUERY_TIMEOUT);
        match asking.await {
            Ok(_) => true,
            Err(unsaid) => {
                tracing::warn!(
                    why = %unsaid.why(),
                    "could not query room peer devices for unwedge"
                );
                false
            }
        }
    }
}

fn query_key(sender: &UserId) -> PeerDevice {
    PeerDevice {
        user: sender.to_owned(),
        device: OwnedDeviceId::from(""),
    }
}

/// Resolves an arriving `candidate`: checks the local crypto store first; only if missing
/// AND both `query_limiter` and `scan_limiter` allow it does it run the one-time local
/// joined-encrypted-room check and at most one rate-limited `/keys/query`. Unresolved
/// candidates park in `pending` where periodic re-checks only read the local crypto store.
pub(super) async fn resolve_initial<L: PeerLookup>(
    lookup: &L,
    candidate: Candidate,
    now: Instant,
    query_limiter: &mut Limiter,
    scan_limiter: &mut Limiter,
    pending: &mut PendingDevices,
) -> Option<L::Device> {
    if let Some(device) = lookup.local_device(&candidate).await {
        return Some(device);
    }

    let key = query_key(&candidate.sender);
    if query_limiter.would_allow(&key, now)
        && scan_limiter.check_and_reserve(key.clone(), now) == Decision::SendNow
        && lookup.shares_encrypted_room(&candidate.sender).await
        && query_limiter.check_and_reserve(key, now) == Decision::SendNow
        && lookup.query_user(&candidate.sender).await
        && let Some(device) = lookup.local_device(&candidate).await
    {
        return Some(device);
    }

    pending.push(candidate, now);
    None
}

/// Re-checks waiting candidates using only local crypto-store lookups (never re-scanning
/// joined rooms or issuing network queries).
pub(super) async fn recheck_pending<L: PeerLookup>(
    lookup: &L,
    now: Instant,
    pending: &mut PendingDevices,
) -> Vec<L::Device> {
    let snapshot = pending.candidates(now);
    let mut resolved = Vec::new();
    for candidate in snapshot {
        if let Some(device) = lookup.local_device(&candidate).await {
            pending.remove(&candidate);
            resolved.push(device);
        }
    }
    resolved
}

/// Looks up `candidate` strictly in the local crypto store. A stored device (MSC3814) is
/// not looked for: it only receives, so whoever writes with its key is not worth an answer.
pub(in crate::matrix) async fn resolve_local_device(
    client: &Client,
    candidate: &Candidate,
) -> Option<Device> {
    let devices = match client
        .encryption()
        .get_user_devices(&candidate.sender)
        .await
    {
        Ok(devices) => devices,
        Err(err) => {
            tracing::warn!(
                why = %logsafe::kind(&err),
                "could not read local devices for unwedge"
            );
            return None;
        }
    };
    devices.devices().find(|d| {
        !d.is_deleted()
            && !d.is_dehydrated()
            && d.curve25519_key()
                .is_some_and(|k| k.to_base64() == candidate.sender_key)
    })
}

/// Returns whether `sender` is locally known to be a joined member of at least one joined
/// encrypted room (zero network requests).
pub(super) async fn shares_encrypted_room(client: &Client, sender: &UserId) -> bool {
    for room in client.joined_rooms() {
        if !room.encryption_state().is_encrypted() {
            continue;
        }
        if matches!(
            room.get_member_no_sync(sender).await,
            Ok(Some(member)) if *member.membership() == MembershipState::Join
        ) {
            return true;
        }
    }
    false
}

/// Matches any waiting candidates against newly discovered or updated devices.
pub(super) fn resolve_from_updates(
    pending: &mut PendingDevices,
    updates: &DeviceUpdates,
    now: Instant,
) -> Vec<Device> {
    let find_in = |candidate: &Candidate| -> Option<Device> {
        updates
            .new
            .get(&candidate.sender)
            .into_iter()
            .chain(updates.changed.get(&candidate.sender))
            .flat_map(|devices| devices.values())
            .find(|d| {
                !d.is_deleted()
                    && d.curve25519_key()
                        .is_some_and(|k| k.to_base64() == candidate.sender_key)
            })
            .cloned()
    };
    let mut resolved = Vec::new();
    let _ = pending.take_matching(now, |candidate| {
        if let Some(device) = find_in(candidate) {
            resolved.push(device);
            true
        } else {
            false
        }
    });
    resolved
}

#[cfg(test)]
mod tests;
