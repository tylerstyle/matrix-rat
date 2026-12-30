//! The task behind [`Unwedge`](super::Unwedge). [`run_worker`] takes the events one after the
//! other, finds out which device each came from (`lookup.rs`), and sends that device an encrypted
//! `m.dummy`, if the limits allow it. An event whose device is not known yet waits, and is looked
//! at again when the SDK has heard of new devices, and every few seconds.

use std::pin::Pin;
use std::time::Duration;

use futures::{Stream, StreamExt};
use matrix_sdk::Client;
use matrix_sdk::encryption::identities::{Device, DeviceUpdates};
use matrix_sdk::ruma::events::AnyToDeviceEventContent;
use matrix_sdk::ruma::events::dummy::ToDeviceDummyEventContent;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{DeviceId, OwnedDeviceId, OwnedUserId, UserId};
use matrix_sdk_base::crypto::CollectStrategy;
use tokio::sync::mpsc;

use super::Candidate;
use super::limits::{
    Decision, GLOBAL_WINDOW, GLOBAL_WINDOW_MAX, Limiter, MAX_COOLDOWN_ENTRIES, PER_DEVICE_COOLDOWN,
    PeerDevice, ROOM_SCAN_COOLDOWN,
};
use super::lookup::{ClientPeerLookup, recheck_pending, resolve_from_updates, resolve_initial};
use super::pending::PendingDevices;
use crate::logsafe;
use crate::matrix::direct::Door;
use crate::rt;
use crate::time::Instant;

/// Time budget for one `/keys/claim` + `/sendToDevice` repair attempt.
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
/// Fallback local/room re-check cadence while pending candidates exist (never fires when
/// the pending queue is empty).
const PENDING_RECHECK_INTERVAL: Duration = Duration::from_secs(2);

async fn next_device_updates<S>(stream: &mut Option<Pin<Box<S>>>) -> Option<DeviceUpdates>
where
    S: Stream<Item = DeviceUpdates> + ?Sized,
{
    match stream.as_mut() {
        Some(stream) => stream.next().await,
        None => std::future::pending().await,
    }
}

pub(super) async fn run_worker(
    client: Client,
    door: Door,
    mut rx: mpsc::Receiver<Candidate>,
    own_curve_key: Option<String>,
    own_user: Option<OwnedUserId>,
    own_device: Option<OwnedDeviceId>,
    settle_delay: Duration,
) {
    let mut limiter = Limiter::default();
    let mut query_limiter = Limiter::new(
        PER_DEVICE_COOLDOWN,
        Duration::ZERO,
        GLOBAL_WINDOW,
        GLOBAL_WINDOW_MAX,
        MAX_COOLDOWN_ENTRIES,
    );
    let mut scan_limiter = Limiter::new(
        ROOM_SCAN_COOLDOWN,
        Duration::ZERO,
        GLOBAL_WINDOW,
        GLOBAL_WINDOW_MAX,
        MAX_COOLDOWN_ENTRIES,
    );
    let mut pending = PendingDevices::default();
    let mut next_recheck: Option<Instant> = None;
    let mut cached_curve_key = own_curve_key;
    // Subscribe before processing candidates so concurrent `/keys/query` writes cannot
    // race between an empty local lookup and waiting for the device stream.
    let mut devices_stream = client
        .encryption()
        .devices_stream()
        .await
        .ok()
        .map(Box::pin);

    loop {
        if pending.is_empty() {
            next_recheck = None;
        } else if next_recheck.is_none() {
            next_recheck = Some(Instant::now() + PENDING_RECHECK_INTERVAL);
        }
        tokio::select! {
            maybe_candidate = rx.recv() => {
                let Some(candidate) = maybe_candidate else {
                    break;
                };
                Box::pin(handle_candidate(
                    &client,
                    &door,
                    candidate,
                    &mut cached_curve_key,
                    own_user.as_deref(),
                    own_device.as_deref(),
                    settle_delay,
                    &mut limiter,
                    &mut query_limiter,
                    &mut scan_limiter,
                    &mut pending,
                ))
                .await;
            }
            updates = next_device_updates(&mut devices_stream) => {
                let Some(updates) = updates else {
                    devices_stream = None;
                    continue;
                };
                // Keep draining even when `pending` is empty so the underlying broadcast
                // stream does not fall behind during initial sync.
                if pending.is_empty() {
                    continue;
                }
                let matched = resolve_from_updates(&mut pending, &updates, Instant::now());
                for device in matched {
                    Box::pin(send_repair(
                        &client,
                        device,
                        own_user.as_deref(),
                        own_device.as_deref(),
                        &mut limiter,
                    ))
                    .await;
                }
            }
            () = rt::until(next_recheck) => {
                next_recheck = None;
                let lookup = ClientPeerLookup {
                    client: &client,
                    door: &door,
                };
                let resolved = Box::pin(recheck_pending(
                    &lookup,
                    Instant::now(),
                    &mut pending,
                ))
                .await;
                for device in resolved {
                    Box::pin(send_repair(
                        &client,
                        device,
                        own_user.as_deref(),
                        own_device.as_deref(),
                        &mut limiter,
                    ))
                    .await;
                }
            }
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal worker helper passing explicit state handles"
)]
pub(super) async fn handle_candidate(
    client: &Client,
    door: &Door,
    candidate: Candidate,
    cached_curve_key: &mut Option<String>,
    own_user: Option<&UserId>,
    own_device: Option<&DeviceId>,
    settle_delay: Duration,
    limiter: &mut Limiter,
    query_limiter: &mut Limiter,
    scan_limiter: &mut Limiter,
    pending: &mut PendingDevices,
) {
    if !settle_delay.is_zero() {
        rt::sleep(settle_delay).await;
    }

    // If our Curve25519 key was not yet available at start, fetch it lazily and reject
    // self-keyed candidates.
    if cached_curve_key.is_none() {
        *cached_curve_key = client
            .encryption()
            .curve25519_key()
            .await
            .map(|k| k.to_base64());
    }
    if cached_curve_key.as_deref() == Some(candidate.sender_key.as_str()) {
        return;
    }

    let lookup = ClientPeerLookup { client, door };
    let Some(device) = Box::pin(resolve_initial(
        &lookup,
        candidate,
        Instant::now(),
        query_limiter,
        scan_limiter,
        pending,
    ))
    .await
    else {
        return;
    };

    Box::pin(send_repair(client, device, own_user, own_device, limiter)).await;
}

async fn send_repair(
    client: &Client,
    device: Device,
    own_user: Option<&UserId>,
    own_device: Option<&DeviceId>,
    limiter: &mut Limiter,
) {
    if own_user == Some(device.user_id()) && own_device == Some(device.device_id()) {
        return;
    }

    let peer = PeerDevice {
        user: device.user_id().to_owned(),
        device: device.device_id().to_owned(),
    };

    let mut reserved = false;
    for _ in 0..4 {
        match limiter.check_and_reserve(peer.clone(), Instant::now()) {
            Decision::Drop => return,
            Decision::Wait(wait) => rt::sleep(wait.max(Duration::from_millis(1))).await,
            Decision::SendNow => {
                reserved = true;
                break;
            }
        }
    }
    if !reserved {
        return;
    }

    let Ok(raw_dummy) = Raw::new(&ToDeviceDummyEventContent::new()) else {
        return;
    };
    let content: Raw<AnyToDeviceEventContent> = raw_dummy.cast();

    let result = rt::timeout(
        SEND_TIMEOUT,
        client.encryption().encrypt_and_send_raw_to_device(
            vec![&device],
            "m.dummy",
            content,
            CollectStrategy::AllDevices,
        ),
    )
    .await;
    log_outcome(result);
}

fn log_outcome(result: Result<matrix_sdk::Result<Vec<(OwnedUserId, OwnedDeviceId)>>, rt::Elapsed>) {
    match result {
        Ok(Ok(failures)) if failures.is_empty() => {
            tracing::info!("sent unwedge dummy to-device event");
        }
        Ok(Ok(failures)) => {
            tracing::warn!(
                undelivered = failures.len(),
                "unwedge dummy could not be delivered"
            );
        }
        Ok(Err(err)) => {
            tracing::warn!(why = %logsafe::kind(&err), "could not send unwedge dummy");
        }
        Err(_) => {
            tracing::warn!(why = %logsafe::TIMED_OUT, "could not send unwedge dummy");
        }
    }
}

#[cfg(test)]
mod tests;
