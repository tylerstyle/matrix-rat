//! Local repair for wedged 1-to-1 Olm sessions.
//!
//! `matrix-sdk-crypto 0.20.0` leaves two gaps when an incoming `m.room.encrypted`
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
//! sender device from the local crypto store, and sends an encrypted `m.dummy` over the
//! newest Olm session via `Encryption::encrypt_and_send_raw_to_device`. That establishes
//! (or uses the freshly claimed) Olm session with a PreKey message so the sender bumps
//! `olm_wedging_index` and re-shares its active outbound Megolm session on the next
//! message.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::event_handler::EventHandlerHandle;
use matrix_sdk::ruma::events::dummy::ToDeviceDummyEventContent;
use matrix_sdk::ruma::events::room::encrypted::{
    EncryptedEventScheme, ToDeviceRoomEncryptedEventContent,
};
use matrix_sdk::ruma::events::{AnyToDeviceEventContent, ToDeviceEvent};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{DeviceId, OwnedDeviceId, OwnedUserId, UserId};
use matrix_sdk_base::crypto::CollectStrategy;
use tokio::sync::mpsc;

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

/// Active to-device UTD listener and background repair task for one logged-in client.
pub(crate) struct Unwedge {
    client: Client,
    handler: Option<EventHandlerHandle>,
    tasks: rt::JoinSet<()>,
}

impl Unwedge {
    /// Registers the to-device UTD listener and starts the bounded background repair task.
    /// Call once per logged-in client before starting sync.
    pub(crate) async fn start(client: Client) -> Self {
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
struct Candidate {
    sender: OwnedUserId,
    sender_key: String,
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

async fn run_worker(
    client: Client,
    mut rx: mpsc::Receiver<Candidate>,
    own_curve_key: Option<String>,
    own_user: Option<OwnedUserId>,
    own_device: Option<OwnedDeviceId>,
    settle_delay: Duration,
) {
    let mut limiter = Limiter::default();
    let mut cached_curve_key = own_curve_key;
    while let Some(candidate) = rx.recv().await {
        Box::pin(handle_candidate(
            &client,
            candidate,
            &mut cached_curve_key,
            own_user.as_deref(),
            own_device.as_deref(),
            settle_delay,
            &mut limiter,
        ))
        .await;
    }
}

async fn handle_candidate(
    client: &Client,
    candidate: Candidate,
    cached_curve_key: &mut Option<String>,
    own_user: Option<&UserId>,
    own_device: Option<&DeviceId>,
    settle_delay: Duration,
    limiter: &mut Limiter,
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

    // Resolve the device strictly from the local crypto store (never queries unknown users).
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
            return;
        }
    };

    let Some(device) = devices.devices().find(|d| {
        !d.is_deleted()
            && d.curve25519_key()
                .is_some_and(|k| k.to_base64() == candidate.sender_key)
    }) else {
        return;
    };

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
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use matrix_sdk::ruma::events::room::encrypted::{
        CiphertextInfo, MegolmV1AesSha2ContentInit, OlmV1Curve25519AesSha2Content,
    };
    use matrix_sdk::ruma::{UInt, device_id, user_id};

    use super::*;

    fn make_olm_event(
        sender: &str,
        sender_key: &str,
        recipient_key: &str,
    ) -> ToDeviceEvent<ToDeviceRoomEncryptedEventContent> {
        let mut ciphertext = BTreeMap::new();
        if !recipient_key.is_empty() {
            ciphertext.insert(
                recipient_key.to_owned(),
                CiphertextInfo::new("opaque-ciphertext".to_owned(), UInt::from(1u32)),
            );
        }
        ToDeviceEvent::new(
            sender.try_into().expect("valid user id"),
            ToDeviceRoomEncryptedEventContent::new(EncryptedEventScheme::OlmV1Curve25519AesSha2(
                OlmV1Curve25519AesSha2Content::new(ciphertext, sender_key.to_owned()),
            )),
        )
    }

    #[test]
    fn extract_candidate_filters_by_scheme_key_length_and_recipient() {
        let own = "ourCurveKeyBase64";
        // Matching Olm event addressed to our key passes.
        let good = make_olm_event("@bot:example.org", "botCurveKey", own);
        let cand = extract_candidate(&good, Some(own)).expect("valid candidate");
        assert_eq!(cand.sender, user_id!("@bot:example.org"));
        assert_eq!(cand.sender_key, "botCurveKey");

        // Olm event addressed to a different recipient key is dropped.
        let wrong_recipient = make_olm_event("@bot:example.org", "botCurveKey", "otherKey");
        assert!(extract_candidate(&wrong_recipient, Some(own)).is_none());

        // Empty ciphertext map is dropped even when own key is not cached yet.
        let empty_ct = make_olm_event("@bot:example.org", "botCurveKey", "");
        assert!(extract_candidate(&empty_ct, None).is_none());

        // Empty or oversized sender_key is dropped (hostile input bound).
        let empty_sk = make_olm_event("@bot:example.org", "", own);
        assert!(extract_candidate(&empty_sk, Some(own)).is_none());
        let huge_sk = make_olm_event(
            "@bot:example.org",
            &"A".repeat(MAX_SENDER_KEY_BYTES + 1),
            own,
        );
        assert!(extract_candidate(&huge_sk, Some(own)).is_none());

        // Non-Olm (Megolm) scheme is dropped.
        let megolm = ToDeviceEvent::new(
            user_id!("@bot:example.org").to_owned(),
            ToDeviceRoomEncryptedEventContent::new(EncryptedEventScheme::MegolmV1AesSha2(
                MegolmV1AesSha2ContentInit {
                    ciphertext: "ct".to_owned(),
                    sender_key: "sk".to_owned(),
                    device_id: device_id!("DEV").to_owned(),
                    session_id: "sess".to_owned(),
                }
                .into(),
            )),
        );
        assert!(extract_candidate(&megolm, Some(own)).is_none());
    }

    #[test]
    fn limiter_enforces_per_device_cooldown() {
        let t0 = Instant::now();
        let mut limiter = Limiter::new(
            Duration::from_secs(3600),
            Duration::ZERO,
            Duration::from_secs(600),
            10,
            256,
        );
        let p1 = PeerDevice {
            user: user_id!("@bot:example.org").to_owned(),
            device: device_id!("BOTDEV1").to_owned(),
        };
        let p2 = PeerDevice {
            user: user_id!("@bot:example.org").to_owned(),
            device: device_id!("BOTDEV2").to_owned(),
        };

        assert_eq!(limiter.check_and_reserve(p1.clone(), t0), Decision::SendNow);
        // Same device within 60 min is dropped.
        assert_eq!(
            limiter.check_and_reserve(p1.clone(), t0 + Duration::from_secs(3599)),
            Decision::Drop
        );
        // Different device of the same user is still allowed.
        assert_eq!(
            limiter.check_and_reserve(p2, t0 + Duration::from_secs(10)),
            Decision::SendNow
        );
        // Same device after 60 min is allowed again.
        assert_eq!(
            limiter.check_and_reserve(p1, t0 + Duration::from_secs(3600)),
            Decision::SendNow
        );
    }

    #[test]
    fn limiter_enforces_global_spacing_and_sliding_window() {
        let t0 = Instant::now();
        let mut limiter = Limiter::new(
            Duration::from_secs(3600),
            Duration::from_secs(2),
            Duration::from_secs(600),
            3,
            256,
        );
        let peer = |n: usize| PeerDevice {
            user: user_id!("@bot:example.org").to_owned(),
            device: format!("DEV{n}").into(),
        };

        assert_eq!(limiter.check_and_reserve(peer(1), t0), Decision::SendNow);
        // Within 2 s spacing -> Wait(1500 ms).
        assert_eq!(
            limiter.check_and_reserve(peer(2), t0 + Duration::from_millis(500)),
            Decision::Wait(Duration::from_millis(1500))
        );
        assert_eq!(
            limiter.check_and_reserve(peer(2), t0 + Duration::from_secs(2)),
            Decision::SendNow
        );
        assert_eq!(
            limiter.check_and_reserve(peer(3), t0 + Duration::from_secs(4)),
            Decision::SendNow
        );
        // Sliding window (cap 3 in 600 s) is now full.
        assert_eq!(
            limiter.check_and_reserve(peer(4), t0 + Duration::from_secs(10)),
            Decision::Drop
        );
        // Once the first send ages past 600 s, one slot reopens.
        assert_eq!(
            limiter.check_and_reserve(peer(4), t0 + Duration::from_secs(600)),
            Decision::SendNow
        );
    }

    #[test]
    fn limiter_evicts_oldest_device_at_capacity() {
        let t0 = Instant::now();
        let mut limiter = Limiter::new(
            Duration::from_secs(3600),
            Duration::ZERO,
            Duration::from_secs(600),
            100,
            2,
        );
        let peer = |n: usize| PeerDevice {
            user: user_id!("@bot:example.org").to_owned(),
            device: format!("DEV{n}").into(),
        };

        assert_eq!(limiter.check_and_reserve(peer(1), t0), Decision::SendNow);
        assert_eq!(
            limiter.check_and_reserve(peer(2), t0 + Duration::from_secs(1)),
            Decision::SendNow
        );
        assert_eq!(limiter.cooldowns.len(), 2);

        // Inserting peer(3) at capacity 2 evicts oldest (peer(1)) and keeps peer(2).
        assert_eq!(
            limiter.check_and_reserve(peer(3), t0 + Duration::from_secs(2)),
            Decision::SendNow
        );
        assert_eq!(limiter.cooldowns.len(), 2);
        assert!(!limiter.cooldowns.contains_key(&peer(1)));
        assert!(limiter.cooldowns.contains_key(&peer(2)));
        assert!(limiter.cooldowns.contains_key(&peer(3)));
    }

    #[test]
    fn debug_and_logs_never_leak_ids_keys_or_server_words() {
        let cand = Candidate {
            sender: user_id!("@secret_alice:example.org").to_owned(),
            sender_key: "secretCurveKey12345".to_owned(),
        };
        let peer = PeerDevice {
            user: user_id!("@secret_alice:example.org").to_owned(),
            device: device_id!("SECRETDEV99").to_owned(),
        };
        let dbg = format!("{cand:?} {peer:?}");
        for private in [
            "secret_alice",
            "example.org",
            "secretCurveKey",
            "SECRETDEV99",
        ] {
            assert!(!dbg.contains(private), "{private} leaked in Debug: {dbg}");
        }

        // Capture all tracing output from `log_outcome` across every branch.
        #[derive(Clone, Default)]
        struct Buf(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Buf {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(data);
                Ok(data.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Buf {
            type Writer = Self;
            fn make_writer(&'a self) -> Self::Writer {
                self.clone()
            }
        }

        let buf = Buf::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(buf.clone())
            .finish();

        tracing::subscriber::with_default(subscriber, || {
            log_outcome(Ok(Ok(Vec::new())));
            log_outcome(Ok(Ok(vec![(
                user_id!("@secret_alice:example.org").to_owned(),
                device_id!("SECRETDEV99").to_owned(),
            )])));
            let answer = matrix_sdk::ruma::api::error::ErrorBody::Standard(
                matrix_sdk::ruma::api::error::StandardErrorBody::new(
                    matrix_sdk::ruma::api::error::ErrorKind::Forbidden,
                    "secret server explanation for @secret_alice:example.org".to_owned(),
                ),
            )
            .into_error(matrix_sdk::reqwest::StatusCode::FORBIDDEN);
            let http_err = matrix_sdk::HttpError::from(
                matrix_sdk::ruma::api::error::FromHttpResponseError::Server(
                    matrix_sdk::ruma::api::client::uiaa::UiaaResponse::MatrixError(answer),
                ),
            );
            log_outcome(Ok(Err(matrix_sdk::Error::Http(Box::new(http_err)))));
        });

        let logged = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        assert!(logged.contains("sent unwedge dummy"), "{logged}");
        assert!(logged.contains("undelivered=1"), "{logged}");
        assert!(logged.contains("HTTP 403 M_FORBIDDEN"), "{logged}");
        for private in [
            "secret_alice",
            "example.org",
            "SECRETDEV99",
            "secret server explanation",
        ] {
            assert!(
                !logged.contains(private),
                "{private} leaked in log: {logged}"
            );
        }
    }

    #[cfg(not(target_family = "wasm"))]
    async fn register_disposable(
        homeserver: &str,
        username: &str,
        password: &str,
        reg_token: &str,
    ) {
        use matrix_sdk::ruma::api::client::account::register::v3::Request as RegisterRequest;
        use matrix_sdk::ruma::api::client::uiaa::{AuthData, RegistrationToken};

        let reg_client = Client::builder()
            .homeserver_url(homeserver)
            .build()
            .await
            .expect("reg client");
        let mut request = RegisterRequest::new();
        request.username = Some(username.to_owned());
        request.password = Some(password.to_owned());
        request.inhibit_login = true;
        if let Err(err) = reg_client.matrix_auth().register(request.clone()).await {
            let session = err
                .as_uiaa_response()
                .expect("registration UIAA response")
                .session
                .clone();
            let mut auth = RegistrationToken::new(reg_token.to_owned());
            auth.session = session;
            request.auth = Some(AuthData::RegistrationToken(auth));
            reg_client
                .matrix_auth()
                .register(request)
                .await
                .expect("register with token");
        }
    }

    /// Regression test for Bugs 6-D + 6-E (`matrix-rust-sdk` #7488): an existing Olm
    /// session older than `UNWEDGING_INTERVAL` (1 h) rolls back and wedges. Stock
    /// `matrix-sdk-crypto 0.20` claims and saves a new Olm session `O_new` but never sends
    /// a PreKey `m.dummy` over it, leaving `m1` and `m2` (same outbound Megolm session)
    /// stuck on the key-backup copy (`InsecureSource`). With [`Unwedge`], `R2` sends the
    /// PreKey `m.dummy` over `O_new` without writing any chat message, `S` bumps
    /// `olm_wedging_index` and re-shares its active outbound session on `m2`, and both `m1`
    /// and `m2` heal to `UnverifiedIdentity`.
    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    #[ignore = "needs a local homeserver"]
    async fn olm_unwedge_repairs_stale_wedged_session_over_one_hour() {
        use std::time::{SystemTime, UNIX_EPOCH};

        use matrix_sdk::SqliteCryptoStore;
        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::encryption::{BackupDownloadStrategy, EncryptionSettings};
        use matrix_sdk::room::MessagesOptions;
        use matrix_sdk::ruma::SecondsSinceUnixEpoch;
        use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
        use matrix_sdk::ruma::events::InitialStateEvent;
        use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
        use matrix_sdk::ruma::events::room::message::{MessageType, RoomMessageEventContent};
        use matrix_sdk_base::crypto::store::{CryptoStore as _, types::Changes};
        use matrix_sdk_base::deserialized_responses::{
            AlgorithmInfo, DeviceLinkProblem, VerificationLevel, VerificationState,
        };
        use matrix_sdk_ui::sync_service::SyncService;
        use matrix_sdk_ui::timeline::{RoomExt as _, TimelineItemContent};

        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let reg_token =
            std::env::var("MATRIX_RAT_REG_TOKEN").unwrap_or_else(|_| "devtoken".to_owned());
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let s_user = format!("unw_s_{stamp}");
        let r_user = format!("unw_r_{stamp}");
        let pass = format!("unw-pw-{stamp}");
        register_disposable(&homeserver, &s_user, &pass, &reg_token).await;
        register_disposable(&homeserver, &r_user, &pass, &reg_token).await;

        let root = std::env::temp_dir().join(format!("matrix-rat-unwedge-{stamp}"));
        let _ = std::fs::remove_dir_all(&root);
        let r2_dir = root.join("r2");
        std::fs::create_dir_all(&r2_dir).unwrap();

        let enc_settings = || EncryptionSettings {
            auto_enable_cross_signing: false,
            auto_enable_backups: false,
            backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
        };

        // 1. S: login, initial sync + cross-signing + recovery, then SyncService.
        let s = Client::builder()
            .homeserver_url(&homeserver)
            .with_encryption_settings(enc_settings())
            .build()
            .await
            .expect("client S");
        s.matrix_auth()
            .login_username(&s_user, &pass)
            .send()
            .await
            .expect("login S");
        s.sync_once(SyncSettings::default())
            .await
            .expect("S initial sync");
        assert_eq!(
            crate::matrix::verify::set_up_cross_signing(&s, Some(pass.clone().into())).await,
            crate::matrix::verify::SetUpOutcome::Done
        );
        s.encryption()
            .recovery()
            .enable()
            .await
            .expect("S recovery");
        let s_sync = SyncService::builder(s.clone())
            .build()
            .await
            .expect("S sync");
        s_sync.start().await;

        // 2. R1: login, initial sync + cross-signing + recovery/backup, then SyncService.
        let r1 = Client::builder()
            .homeserver_url(&homeserver)
            .with_encryption_settings(enc_settings())
            .build()
            .await
            .expect("client R1");
        r1.matrix_auth()
            .login_username(&r_user, &pass)
            .send()
            .await
            .expect("login R1");
        r1.sync_once(SyncSettings::default())
            .await
            .expect("R1 initial sync");
        assert_eq!(
            crate::matrix::verify::set_up_cross_signing(&r1, Some(pass.clone().into())).await,
            crate::matrix::verify::SetUpOutcome::Done
        );
        let recovery_key = r1
            .encryption()
            .recovery()
            .enable()
            .await
            .expect("R1 recovery");
        let r1_sync = SyncService::builder(r1.clone())
            .build()
            .await
            .expect("R1 sync");
        r1_sync.start().await;

        let r_uid = r1.user_id().expect("R user id").to_owned();
        let s_uid = s.user_id().expect("S user id").to_owned();

        let make_enc_room = |name: &str| {
            let s = s.clone();
            let r1 = r1.clone();
            let r_uid = r_uid.clone();
            let name = name.to_owned();
            async move {
                let mut req = CreateRoom::new();
                req.name = Some(name);
                req.invite = vec![r_uid];
                req.initial_state = vec![
                    InitialStateEvent::with_empty_state_key(
                        RoomEncryptionEventContent::with_recommended_defaults(),
                    )
                    .to_raw_any(),
                ];
                let room = s.create_room(req).await.expect("create room");
                let rid = room.room_id().to_owned();
                r1.join_room_by_id(&rid).await.expect("R1 join");
                rid
            }
        };

        let warm_id = make_enc_room("UnwWarm").await;
        let adv1_id = make_enc_room("UnwAdv1").await;
        let adv2_id = make_enc_room("UnwAdv2").await;
        let wedge_id = make_enc_room("UnwWedge").await;

        let wait_room = |client: Client, rid: matrix_sdk::ruma::OwnedRoomId| async move {
            for _ in 0..100 {
                if let Some(room) = client.get_room(&rid) {
                    return room;
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
            panic!("timed out waiting for room {rid}");
        };

        let wait_body = |room: matrix_sdk::Room, needle: &'static str| async move {
            let tl = room.timeline().await.expect("timeline");
            for _ in 0..160 {
                let items = tl.items().await;
                for item in &items {
                    if let Some(ev) = item.as_event()
                        && let TimelineItemContent::MsgLike(msg) = ev.content()
                        && let matrix_sdk_ui::timeline::MsgLikeKind::Message(m) = &msg.kind
                        && let MessageType::Text(t) = m.msgtype()
                        && t.body == needle
                    {
                        return ev
                            .encryption_info()
                            .map(|info| info.verification_state.clone());
                    }
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
            panic!("timed out waiting for message {needle:?}");
        };

        // 3. R2: login with unencrypted SQLite store, unlock recovery/backup, warm up Olm O1.
        let r2 = Client::builder()
            .homeserver_url(&homeserver)
            .sqlite_store(&r2_dir, None)
            .with_encryption_settings(enc_settings())
            .build()
            .await
            .expect("client R2");
        r2.matrix_auth()
            .login_username(&r_user, &pass)
            .send()
            .await
            .expect("login R2");
        let r2_session = r2.matrix_auth().session().expect("R2 session");
        r2.sync_once(SyncSettings::default())
            .await
            .expect("R2 initial sync");
        r2.encryption()
            .recovery()
            .recover(&recovery_key)
            .await
            .expect("R2 recover");
        let r2_sync = SyncService::builder(r2.clone())
            .build()
            .await
            .expect("R2 sync");
        r2_sync.start().await;

        let s_warm = wait_room(s.clone(), warm_id.clone()).await;
        let r2_warm = wait_room(r2.clone(), warm_id.clone()).await;
        // Wait deterministically until S sees R2's device and R2 sees S's cross-signed
        // device, so warm-1 encrypts to R2 and lands as UnverifiedIdentity.
        let s_dev = s.device_id().expect("S device id").to_owned();
        let r2_dev = r2.device_id().expect("R2 device id").to_owned();
        let mut keys_ready = false;
        for _ in 0..40 {
            let _ = s.encryption().request_user_identity(&r_uid).await;
            let _ = r2.encryption().request_user_identity(&s_uid).await;
            let s_sees_r2 = s
                .encryption()
                .get_device(&r_uid, &r2_dev)
                .await
                .ok()
                .flatten()
                .is_some();
            let r2_sees_s = r2
                .encryption()
                .get_device(&s_uid, &s_dev)
                .await
                .ok()
                .flatten()
                .is_some_and(|d| d.is_cross_signed_by_owner());
            if s_sees_r2 && r2_sees_s {
                keys_ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert!(
            keys_ready,
            "S and R2 did not exchange cross-signed device keys"
        );
        s_warm
            .send(RoomMessageEventContent::text_plain("warm-1"))
            .await
            .expect("send warm-1");
        let warm_vs = wait_body(r2_warm, "warm-1").await;
        assert_eq!(
            warm_vs,
            Some(VerificationState::Unverified(
                VerificationLevel::UnverifiedIdentity
            )),
            "warmup should arrive with direct key"
        );

        let s_curve_key = s
            .encryption()
            .curve25519_key()
            .await
            .expect("S curve key")
            .to_base64();

        // 4. Stop R2, snapshot its initial Olm session O1 with S from SQLite.
        r2_sync.stop().await;
        drop(r2_sync);
        drop(r2);
        let stale_sessions = {
            let store = SqliteCryptoStore::open(&r2_dir, None)
                .await
                .expect("open R2 sqlite crypto store");
            store.load_account().await.expect("load R2 account");
            let sessions = store
                .get_sessions(&s_curve_key)
                .await
                .expect("get_sessions")
                .expect("R2 must have Olm session with S after warmup");
            assert!(!sessions.is_empty());
            sessions
        };

        // 5. Reopen R2 and advance 3 DH ratchet turns (R2->S, S->R2, R2->S).
        let open_r2 = || {
            let homeserver = homeserver.clone();
            let r2_dir = r2_dir.clone();
            let r2_session = r2_session.clone();
            async move {
                let c = Client::builder()
                    .homeserver_url(&homeserver)
                    .sqlite_store(&r2_dir, None)
                    .with_encryption_settings(enc_settings())
                    .build()
                    .await
                    .expect("reopen R2");
                c.restore_session(r2_session)
                    .await
                    .expect("restore R2 session");
                c
            }
        };

        {
            let r2 = open_r2().await;
            let r2_sync = SyncService::builder(r2.clone())
                .build()
                .await
                .expect("R2 sync adv");
            r2_sync.start().await;

            let s_adv1 = wait_room(s.clone(), adv1_id.clone()).await;
            let r2_adv1 = wait_room(r2.clone(), adv1_id.clone()).await;
            r2_adv1
                .send(RoomMessageEventContent::text_plain("adv1-r2"))
                .await
                .expect("send adv1-r2");
            let _ = wait_body(s_adv1.clone(), "adv1-r2").await;
            s_adv1
                .send(RoomMessageEventContent::text_plain("adv1-s"))
                .await
                .expect("send adv1-s");
            let _ = wait_body(r2_adv1, "adv1-s").await;

            let s_adv2 = wait_room(s.clone(), adv2_id.clone()).await;
            let r2_adv2 = wait_room(r2.clone(), adv2_id.clone()).await;
            r2_adv2
                .send(RoomMessageEventContent::text_plain("adv2-r2"))
                .await
                .expect("send adv2-r2");
            let _ = wait_body(s_adv2, "adv2-r2").await;

            r2_sync.stop().await;
        }

        // 6. Roll back R2's Olm session with S AND backdate creation_time by 3601 s (> 1 h)
        //    so SessionManager::UNWEDGING_INTERVAL allows unwedging (exposing Bugs 6-D + 6-E).
        {
            let store = SqliteCryptoStore::open(&r2_dir, None)
                .await
                .expect("open R2 sqlite store for rollback");
            store
                .load_account()
                .await
                .expect("load R2 account for rollback");
            let backdated: Vec<_> = stale_sessions
                .into_iter()
                .map(|mut sess| {
                    let secs = u64::from(sess.creation_time.get()).saturating_sub(3601);
                    sess.creation_time =
                        SecondsSinceUnixEpoch(secs.try_into().expect("valid epoch"));
                    sess
                })
                .collect();
            store
                .save_changes(Changes {
                    sessions: backdated,
                    ..Default::default()
                })
                .await
                .expect("save backdated stale session");
        }

        // 7. While R2 is offline, S sends m1 in UnwWedge (new Megolm session S1); R1 backs S1
        //    up to server key backup and then stops so R1 cannot gossip/forward it.
        let s_wedge = wait_room(s.clone(), wedge_id.clone()).await;
        let r1_wedge = wait_room(r1.clone(), wedge_id.clone()).await;
        s_wedge
            .send(RoomMessageEventContent::text_plain("wedge-m1"))
            .await
            .expect("send wedge-m1");
        let _ = wait_body(r1_wedge, "wedge-m1").await;
        r1.encryption()
            .backups()
            .wait_for_steady_state()
            .await
            .expect("R1 backup steady");
        r1_sync.stop().await;
        drop(r1_sync);
        drop(r1);

        // 8. Reopen R2 with Unwedge registered BEFORE sync starts so the wedged Olm
        //    to-device event in the first sync response triggers repair.
        let r2 = open_r2().await;
        let unwedge = Unwedge::start(r2.clone()).await;
        let r2_sync = SyncService::builder(r2.clone())
            .build()
            .await
            .expect("R2 sync final");
        r2_sync.start().await;

        let r2_wedge = wait_room(r2.clone(), wedge_id.clone()).await;
        let m1_initial = wait_body(r2_wedge.clone(), "wedge-m1").await;
        assert_eq!(
            m1_initial,
            Some(VerificationState::Unverified(VerificationLevel::None(
                DeviceLinkProblem::InsecureSource
            ))),
            "m1 must initially fall back to key backup because Olm is wedged"
        );

        // Give Unwedge's PreKey m.dummy time to reach S and bump olm_wedging_index.
        tokio::time::sleep(Duration::from_secs(4)).await;

        // S sends m2 (same Megolm session S1) without R2 ever writing a message in the room.
        s_wedge
            .send(RoomMessageEventContent::text_plain("wedge-m2"))
            .await
            .expect("send wedge-m2");

        // Confirm S reused the exact same outbound Megolm session for m1 and m2.
        let msgs = s_wedge
            .messages(MessagesOptions::backward())
            .await
            .expect("S room messages");
        let s_sids: Vec<String> = msgs
            .chunk
            .iter()
            .filter_map(|ev| {
                let info = ev.encryption_info()?;
                let raw: serde_json::Value = ev.raw().deserialize_as().ok()?;
                if raw.get("sender")?.as_str()? != s_uid.as_str() {
                    return None;
                }
                match &info.algorithm_info {
                    AlgorithmInfo::MegolmV1AesSha2 { session_id, .. } => session_id.clone(),
                    _ => None,
                }
            })
            .collect();
        assert_eq!(s_sids.len(), 2, "expected 2 encrypted messages from S");
        assert_eq!(
            s_sids[0], s_sids[1],
            "S must reuse the same outbound Megolm session"
        );

        // Poll R2's timeline until BOTH m1 and m2 upgrade to UnverifiedIdentity (direct key).
        let tl = r2_wedge.timeline().await.expect("R2 wedge timeline");
        let want = Some(VerificationState::Unverified(
            VerificationLevel::UnverifiedIdentity,
        ));
        let mut m1_final = None;
        let mut m2_final = None;
        for _ in 0..80 {
            let items = tl.items().await;
            m1_final = None;
            m2_final = None;
            for item in &items {
                if let Some(ev) = item.as_event()
                    && let TimelineItemContent::MsgLike(msg) = ev.content()
                    && let matrix_sdk_ui::timeline::MsgLikeKind::Message(m) = &msg.kind
                    && let MessageType::Text(t) = m.msgtype()
                {
                    let vs = ev
                        .encryption_info()
                        .map(|info| info.verification_state.clone());
                    if t.body == "wedge-m1" {
                        m1_final = vs;
                    } else if t.body == "wedge-m2" {
                        m2_final = vs;
                    }
                }
            }
            if m1_final == want && m2_final == want {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        unwedge.stop();
        r2_sync.stop().await;
        s_sync.stop().await;
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(
            m1_final, want,
            "m1 should heal from backup-only (InsecureSource) to direct key (UnverifiedIdentity)"
        );
        assert_eq!(
            m2_final, want,
            "m2 should decrypt with the re-shared direct key (UnverifiedIdentity)"
        );
    }
}
