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

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::pin::Pin;
use std::time::Duration;

use futures::{Stream, StreamExt};
use matrix_sdk::Client;
use matrix_sdk::encryption::identities::{Device, DeviceUpdates};
use matrix_sdk::event_handler::EventHandlerHandle;
use matrix_sdk::ruma::events::dummy::ToDeviceDummyEventContent;
use matrix_sdk::ruma::events::room::encrypted::{
    EncryptedEventScheme, ToDeviceRoomEncryptedEventContent,
};
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::ruma::events::{AnyToDeviceEventContent, ToDeviceEvent};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{DeviceId, OwnedDeviceId, OwnedUserId, UserId};
use matrix_sdk_base::crypto::CollectStrategy;
use tokio::sync::mpsc;

use super::direct::Door;
use crate::logsafe;
use crate::rt;
use crate::time::Instant;

/// Bounded queue from the sync event handler to the background repair task.
const QUEUE_CAP: usize = 16;
/// Upper bound on an untrusted Curve25519 key string (standard base64 is 43 bytes).
const MAX_SENDER_KEY_BYTES: usize = 128;
/// Maximum distinct peer devices remembered in the cooldown table.
const MAX_COOLDOWN_ENTRIES: usize = 256;
/// Cooldown per `(user_id, device_id)`: matches `SessionManager::UNWEDGING_INTERVAL` (1 h)
/// and prevents ping-pong loops when both peers are within the SDK's 1 h window.
const PER_DEVICE_COOLDOWN: Duration = Duration::from_secs(60 * 60);
/// Minimum spacing between any two repair sends.
const GLOBAL_SPACING: Duration = Duration::from_secs(2);
/// Sliding window for the global repair cap.
const GLOBAL_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Maximum repair sends across all peers within [`GLOBAL_WINDOW`].
const GLOBAL_WINDOW_MAX: usize = 10;
/// Short pause before sending so `SlidingSync`'s post-response `send_outgoing_requests`
/// gets first turn at claiming keys for `> 1 h` wedged sessions.
const SETTLE_DELAY: Duration = Duration::from_millis(250);
/// Time budget for one `/keys/claim` + `/sendToDevice` repair attempt.
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
/// Time budget for one fallback `/keys/query` for a known shared-room peer whose device
/// keys have not yet reached the local crypto store.
const KEYS_QUERY_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum unresolved candidates held while waiting for the SDK's device sync to populate
/// the local crypto store.
const MAX_PENDING_DEVICES: usize = QUEUE_CAP;
/// How long an unresolved candidate waits for device keys before expiring.
const PENDING_DEVICE_TTL: Duration = Duration::from_secs(15);
/// Per-sender cooldown on the local joined-room scan so hostile to-device spam cannot
/// amplify local store reads.
const ROOM_SCAN_COOLDOWN: Duration = Duration::from_secs(15);
/// Fallback local/room re-check cadence while pending candidates exist (never fires when
/// the pending queue is empty).
const PENDING_RECHECK_INTERVAL: Duration = Duration::from_secs(2);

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

/// Resolved peer device key for the cooldown map.
#[derive(Clone, PartialEq, Eq, Hash)]
struct PeerDevice {
    user: OwnedUserId,
    device: OwnedDeviceId,
}

impl fmt::Debug for PeerDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PeerDevice(..)")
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

/// Decision returned by [`Limiter::check_and_reserve`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    /// Proceed with the repair send now (cooldown and global budget already reserved).
    SendNow,
    /// Wait this long for global spacing, then call [`Limiter::check_and_reserve`] again.
    Wait(Duration),
    /// Drop this repair attempt (peer on cooldown or global sliding window full).
    Drop,
}

/// Bounded per-device cooldown and global rate limiter for unwedge `m.dummy` sends.
struct Limiter {
    per_device_cooldown: Duration,
    global_spacing: Duration,
    global_window: Duration,
    global_window_max: usize,
    max_entries: usize,
    cooldowns: HashMap<PeerDevice, Instant>,
    recent: VecDeque<Instant>,
    last_send: Option<Instant>,
}

impl Default for Limiter {
    fn default() -> Self {
        Self::new(
            PER_DEVICE_COOLDOWN,
            GLOBAL_SPACING,
            GLOBAL_WINDOW,
            GLOBAL_WINDOW_MAX,
            MAX_COOLDOWN_ENTRIES,
        )
    }
}

impl Limiter {
    fn new(
        per_device_cooldown: Duration,
        global_spacing: Duration,
        global_window: Duration,
        global_window_max: usize,
        max_entries: usize,
    ) -> Self {
        Self {
            per_device_cooldown,
            global_spacing,
            global_window,
            global_window_max,
            max_entries: max_entries.max(1),
            cooldowns: HashMap::new(),
            recent: VecDeque::new(),
            last_send: None,
        }
    }

    /// Read-only check matching [`Self::check_and_reserve`] without consuming budget.
    fn would_allow(&self, peer: &PeerDevice, now: Instant) -> bool {
        if let Some(&last) = self.cooldowns.get(peer)
            && now.saturating_duration_since(last) < self.per_device_cooldown
        {
            return false;
        }
        let active_recent = self
            .recent
            .iter()
            .filter(|&&at| now.saturating_duration_since(at) < self.global_window)
            .count();
        if active_recent >= self.global_window_max {
            return false;
        }
        if let Some(last) = self.last_send
            && now.saturating_duration_since(last) < self.global_spacing
        {
            return false;
        }
        true
    }

    fn check_and_reserve(&mut self, peer: PeerDevice, now: Instant) -> Decision {
        while let Some(&oldest) = self.recent.front() {
            if now.saturating_duration_since(oldest) >= self.global_window {
                self.recent.pop_front();
            } else {
                break;
            }
        }

        if let Some(&last) = self.cooldowns.get(&peer)
            && now.saturating_duration_since(last) < self.per_device_cooldown
        {
            return Decision::Drop;
        }

        if self.recent.len() >= self.global_window_max {
            return Decision::Drop;
        }

        if let Some(last) = self.last_send {
            let elapsed = now.saturating_duration_since(last);
            if elapsed < self.global_spacing {
                return Decision::Wait(self.global_spacing.saturating_sub(elapsed));
            }
        }

        if !self.cooldowns.contains_key(&peer)
            && self.cooldowns.len() >= self.max_entries
            && let Some(oldest_key) = self
                .cooldowns
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(k, _)| k.clone())
        {
            self.cooldowns.remove(&oldest_key);
        }

        self.cooldowns.insert(peer, now);
        self.recent.push_back(now);
        self.last_send = Some(now);
        Decision::SendNow
    }
}

struct PendingEntry {
    candidate: Candidate,
    added_at: Instant,
}

/// Bounded, TTL-expiring set of unwedge candidates whose sender device keys are not yet
/// in the local crypto store (e.g. a wedged to-device event arrived in the first sync
/// response before startup `/keys/query` or room-member sync committed).
struct PendingDevices {
    max_entries: usize,
    ttl: Duration,
    entries: VecDeque<PendingEntry>,
}

impl fmt::Debug for PendingDevices {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingDevices")
            .field("len", &self.entries.len())
            .finish()
    }
}

impl Default for PendingDevices {
    fn default() -> Self {
        Self::new(MAX_PENDING_DEVICES, PENDING_DEVICE_TTL)
    }
}

impl PendingDevices {
    fn new(max_entries: usize, ttl: Duration) -> Self {
        Self {
            max_entries: max_entries.max(1),
            ttl,
            entries: VecDeque::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn prune(&mut self, now: Instant) {
        self.entries
            .retain(|entry| now.saturating_duration_since(entry.added_at) < self.ttl);
    }

    /// Inserts `candidate` if not already waiting, evicting the oldest entry at capacity.
    /// Does not refresh an existing entry's expiry so spam cannot pin entries alive.
    fn push(&mut self, candidate: Candidate, now: Instant) {
        self.prune(now);
        if self
            .entries
            .iter()
            .any(|entry| entry.candidate == candidate)
        {
            return;
        }
        if self.entries.len() >= self.max_entries {
            self.entries.pop_front();
        }
        self.entries.push_back(PendingEntry {
            candidate,
            added_at: now,
        });
    }

    /// Prunes expired entries and extracts every waiting candidate matching `pred`.
    fn take_matching<F>(&mut self, now: Instant, mut pred: F) -> Vec<Candidate>
    where
        F: FnMut(&Candidate) -> bool,
    {
        self.prune(now);
        let mut matched = Vec::new();
        let mut remaining = VecDeque::with_capacity(self.entries.len());
        while let Some(entry) = self.entries.pop_front() {
            if pred(&entry.candidate) {
                matched.push(entry.candidate);
            } else {
                remaining.push_back(entry);
            }
        }
        self.entries = remaining;
        matched
    }

    /// Prunes expired entries and returns waiting candidates for local re-check.
    fn candidates(&mut self, now: Instant) -> Vec<Candidate> {
        self.prune(now);
        self.entries
            .iter()
            .map(|entry| entry.candidate.clone())
            .collect()
    }

    /// Removes a resolved candidate from the waiting set.
    fn remove(&mut self, candidate: &Candidate) {
        self.entries.retain(|entry| &entry.candidate != candidate);
    }
}

/// Abstract local/peer device resolution used by [`resolve_initial`] and
/// [`recheck_pending`] so room-scan bounds and query-limiter ordering are unit-tested
/// directly without a live homeserver.
trait PeerLookup {
    type Device;

    async fn local_device(&self, candidate: &Candidate) -> Option<Self::Device>;
    async fn shares_encrypted_room(&self, sender: &UserId) -> bool;
    async fn query_user(&self, sender: &UserId) -> bool;
}

struct ClientPeerLookup<'a> {
    client: &'a Client,
    /// The session's: behind its write fence nobody is asked.
    door: &'a Door,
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
async fn resolve_initial<L: PeerLookup>(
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
async fn recheck_pending<L: PeerLookup>(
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

async fn next_device_updates<S>(stream: &mut Option<Pin<Box<S>>>) -> Option<DeviceUpdates>
where
    S: Stream<Item = DeviceUpdates> + ?Sized,
{
    match stream.as_mut() {
        Some(stream) => stream.next().await,
        None => std::future::pending().await,
    }
}

async fn run_worker(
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
async fn handle_candidate(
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

/// Looks up `candidate` strictly in the local crypto store. A stored device (MSC3814) is
/// not looked for: it only receives, so whoever writes with its key is not worth an answer.
pub(super) async fn resolve_local_device(client: &Client, candidate: &Candidate) -> Option<Device> {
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
async fn shares_encrypted_room(client: &Client, sender: &UserId) -> bool {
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
fn resolve_from_updates(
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
