//! Verifications between two devices of one account, with a small server in between that
//! keeps the account's keys. Ours is a client as this app builds it, with the
//! [`Verifier`]; the other device is moved by hand. And what becomes of the people the
//! account had verified when its identity is replaced.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::authentication::matrix::MatrixSession;
use matrix_sdk::authentication::oauth::{ClientId, OAuthSession, UserSession};
use matrix_sdk::config::{StoreConfig, SyncSettings};
use matrix_sdk::encryption::identities::UserIdentity;
use matrix_sdk::ruma::api::client::keys::claim_keys::v3::Response as KeysClaimResponse;
use matrix_sdk::ruma::api::client::keys::get_keys::v3::Response as KeysQueryResponse;
use matrix_sdk::ruma::api::client::keys::upload_keys::v3::Response as KeysUploadResponse;
use matrix_sdk::ruma::api::client::keys::upload_signatures::v3::Response as SignaturesResponse;
use matrix_sdk::ruma::api::client::sync::sync_events::DeviceLists;
use matrix_sdk::ruma::api::client::to_device::send_event_to_device::v3::Response as ToDeviceResponse;
use matrix_sdk::ruma::events::key::verification::VerificationMethod;
use matrix_sdk::ruma::events::secret::request::SecretName;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{RoomId, TransactionId, UserId, device_id, user_id};
use matrix_sdk::{AuthSession, Client};
use matrix_sdk_base::cross_process_lock::CrossProcessLockConfig;
use matrix_sdk_base::crypto::secret_storage::SecretStorageKey;
use matrix_sdk_base::crypto::types::requests::{
    AnyIncomingResponse, AnyOutgoingRequest, OutgoingVerificationRequest, ToDeviceRequest,
};
use matrix_sdk_base::crypto::{
    DecryptionSettings, EncryptionSyncChanges, OlmMachine, Sas, TrustRequirement, Verification,
    VerificationRequest,
};
use serde_json::{Value, json};

use super::{
    Answer, DeviceTrust, Identity, IdentityChecks, KEY_WAIT, MAX_SECRET_RETRIES, NoSignature,
    SET_UP_ELSEWHERE, Security, SetUpOutcome, THIS_DEVICE_FIRST, TWO_AT_ONCE, Target, UNPUBLISHED,
    Verifier, VerifyCmd, VerifyStage, VerifyUpdate, has_signing_keys, no_signature,
    own_identity_verified, recovery_to_ask, security, set_up_cross_signing, watch_security,
};
use crate::identity::{IdentityKey, Warning};
use crate::matrix::crypto_handle::CryptoHandle;
use crate::matrix::crypto_handle::tests::{
    FLOW, Side, Two, client_at, client_on, event, ours_at, person, room, session, them, them_on,
    up_to_the_emoji_with,
};
use crate::matrix::direct::Door;
use crate::matrix::identity::{
    Identities, IdentityCmd, IdentityEvent, OWN_REPLACED, Watch as IdentityWatch, kept, seen,
};
use crate::matrix::invite::tests::encryption;
use crate::matrix::people::{self, UserVerifyStatus};
use crate::matrix::recovery::tests::uploads;
use crate::matrix::spaces::fake::{self, Reply};
use crate::matrix::verify::late::tests::said;
use crate::matrix::{
    MatrixEvent, MatrixEventRx, Recovered, RecoveryOutcome, RecoveryStatus, recovery,
};

fn me() -> &'static UserId {
    user_id!("@me:localhost")
}

async fn lookup_verify_status(client: &Client, user: &UserId) -> UserVerifyStatus {
    people::lookup_verify_status(client, &Door::default(), user)
        .await
        .0
}

const OURS: &str = "OURS";
const OTHER: &str = "OTHER";
const THIRD: &str = "THIRD";

/// What the server has of the account, and what waits there for our device.
#[derive(Default)]
struct Home {
    devices: serde_json::Map<String, Value>,
    /// `master_keys` and so on, each with the key itself.
    identity: serde_json::Map<String, Value>,
    /// Who is in the chat is said a moment later than asked.
    members_late: bool,
    /// It takes no identity without the account's password.
    wants_password: bool,
    /// It takes no identity before that was approved, and what it names for it.
    wants_approval: Option<Value>,
    /// It was approved, which counts for one identity: the one that comes with the approval
    /// and the session of the last refusal.
    approved: bool,
    /// What happens to the next one that comes with an approval.
    trips: Option<Trip>,
    /// It answers nothing any more.
    down: bool,
    /// It passes messages between devices on, and its answers are lost on the way.
    loses_answers: bool,
    /// Answers `m.key.verification.cancel` slowly (`Reply::Late`), delivering it to `from_us`
    /// only after a short delay (modeling a slow network where a new request could overtake
    /// the withdrawal of a failed one).
    cancel_late: bool,
    /// What it answers to the next messages between devices, which get no further.
    refuses: VecDeque<Reply>,
    /// It takes keys, and does not say which ones there are.
    keeps_quiet: bool,
    /// The account data, by its type.
    data: serde_json::Map<String, Value>,
    /// The keys of the other person, as the server answers with them.
    them: Value,
    /// The chat with them, for the next sync.
    chat: Option<Value>,
    for_us: Vec<Value>,
    from_us: VecDeque<Value>,
    /// Uploaded one-time keys per device, for `KeysClaim` in secret-sharing tests.
    one_time_keys: BTreeMap<String, VecDeque<(String, Value)>>,
    /// Hold `m.key.verification.done` from our device until released, so outgoing
    /// `m.secret.request`s overtake it on the way to the other device.
    hold_ours_done: bool,
    held_ours_done: Vec<Value>,
    /// Hold initial `m.secret.request` events for these secret names until released, so
    /// only the remaining secret requests overtake `done` (partial loss).
    hold_secret_names: Vec<String>,
    held_secret_requests: Vec<Value>,
    /// Hold encrypted to-device events (`m.secret.send`) from the other device instead of
    /// delivering them immediately.
    hold_other_encrypted: Option<Vec<Value>>,
    /// Drop encrypted to-device events from the other device permanently.
    drop_other_encrypted: bool,
    /// The other device cannot send its signatures now: they wait here.
    held: Option<Vec<Value>>,
}

/// The server answers with an error.
#[derive(Clone, Copy, Debug)]
enum Trip {
    /// And did nothing.
    Before,
    /// It did what was asked all the same.
    After,
}

impl Home {
    /// The answer to an identity that is not approved, where the server wants that.
    fn refuses(&mut self, upload: &Value) -> Option<Value> {
        let ways = self.wants_approval.as_mut()?;
        let auth = &upload["auth"];
        if self.approved && auth["type"] == "m.oauth" && auth["session"] == ways["session"] {
            self.approved = false;
            return None;
        }
        ways["session"] = json!(TransactionId::new());
        Some(ways.clone())
    }

    /// The answer to who asks for the account's keys.
    fn keys(&self) -> Value {
        let mut answer = json!({ "device_keys": { me(): self.devices } });
        for (kind, key) in &self.identity {
            answer[kind] = json!({ me(): key });
        }
        for (kind, theirs) in self.them.as_object().into_iter().flatten() {
            for (user, keys) in theirs.as_object().unwrap() {
                answer[kind][user] = keys.clone();
            }
        }
        answer
    }

    /// Takes our signature of the other person in.
    fn sign_them(&mut self, signed: &Value) {
        let them = room_with().1;
        let master = &mut self.them["master_keys"][them.as_str()];
        for object in signed[them.as_str()].as_object().into_iter().flatten() {
            for (key, signature) in object.1["signatures"][me().as_str()].as_object().unwrap() {
                master["signatures"][me().as_str()][key] = signature.clone();
            }
        }
    }

    fn sign(&mut self, signed: &Value) {
        let Some(objects) = signed[me().as_str()].as_object() else {
            return;
        };
        for (id, object) in objects {
            let master = self.identity.get_mut("master_keys").filter(|key| {
                let keys = key["keys"].as_object();
                keys.is_some_and(|keys| keys.values().any(|key| key == id))
            });
            let Some(known) = self.devices.get_mut(id).or(master) else {
                continue;
            };
            for (user, signatures) in object["signatures"].as_object().unwrap() {
                for (key, signature) in signatures.as_object().unwrap() {
                    known["signatures"][user][key] = signature.clone();
                }
            }
        }
    }

    /// The other device sends its signatures.
    fn other_signs(&mut self, signed: Value) {
        match &mut self.held {
            Some(held) => held.push(signed),
            None => self.sign(&signed),
        }
    }

    /// It can send again, and does.
    fn other_is_back(&mut self) {
        for signed in self.held.take().into_iter().flatten() {
            self.sign(&signed);
        }
    }

    /// Releases any held `m.key.verification.done` from our device, followed by any held
    /// `m.secret.request`s (modeling partial loss where those arrived after `done`).
    fn release_ours_done(&mut self) {
        self.hold_ours_done = false;
        self.hold_secret_names.clear();
        for ev in self.held_ours_done.drain(..) {
            self.from_us.push_back(ev);
        }
        for ev in self.held_secret_requests.drain(..) {
            self.from_us.push_back(ev);
        }
    }

    fn answer(&mut self, request: &fake::Request) -> Option<Value> {
        let body = || serde_json::from_str::<Value>(&request.body).unwrap();
        let path = request.path.as_str();
        Some(if path.ends_with("/sync") {
            let rooms = match self.chat.take() {
                Some(chat) => json!({ "join": { room_with().0: chat } }),
                None => json!({}),
            };
            // (Another name each time: the SDK takes no answer in twice.)
            json!({
                "next_batch": TransactionId::new(),
                "rooms": rooms,
                "to_device": { "events": std::mem::take(&mut self.for_us) },
                "device_lists": { "changed": [me()] },
                "device_one_time_keys_count": { "signed_curve25519": 50 },
            })
        } else if path.ends_with("/keys/query") {
            self.keys()
        } else if path.ends_with("/keys/upload") {
            let uploaded = body();
            let keys = &uploaded["device_keys"];
            if keys.is_object() {
                self.devices.insert(OURS.to_owned(), keys.clone());
            }
            if let Some(otks) = uploaded["one_time_keys"].as_object() {
                let queue = self.one_time_keys.entry(OURS.to_owned()).or_default();
                for (id, key) in otks {
                    queue.push_back((id.clone(), key.clone()));
                }
            }
            json!({ "one_time_key_counts": { "signed_curve25519": 50 } })
        } else if path.ends_with("/keys/device_signing/upload") {
            let mut keys = body();
            for kind in ["master_key", "self_signing_key", "user_signing_key"] {
                self.identity.insert(format!("{kind}s"), keys[kind].take());
            }
            json!({})
        } else if path.ends_with("/signatures/upload") {
            self.sign(&body());
            self.sign_them(&body());
            json!({ "failures": {} })
        } else if path.ends_with("/members") {
            json!({ "chunk": members() })
        } else if request.method == "PUT" && path.contains("/send/") {
            json!({ "event_id": "$sent:localhost" })
        } else if let Some((_, rest)) = path.split_once("/sendToDevice/") {
            let kind = rest.split('/').next().unwrap();
            let to = &body()["messages"][me().as_str()];
            let to = to.as_object().into_iter().flatten();
            for (_, content) in to.filter(|(device, _)| *device != OURS && *device != THIRD) {
                let ev = json!({ "type": kind, "sender": me(), "content": content });
                if kind == "m.key.verification.done" && self.hold_ours_done {
                    self.held_ours_done.push(ev);
                } else if kind == "m.secret.request"
                    && content["action"] == "request"
                    && content["name"]
                        .as_str()
                        .is_some_and(|name| self.hold_secret_names.iter().any(|h| h == name))
                {
                    self.held_secret_requests.push(ev);
                } else {
                    self.from_us.push_back(ev);
                }
            }
            json!({})
        } else {
            return None;
        })
    }
}

/// The server of `home`.
async fn serving(home: &Arc<Mutex<Home>>) -> fake::Server {
    let home = home.clone();
    fake::Server::answering(
        json!({}),
        Box::new(move |request| {
            let delayed_home = home.clone();
            let mut home = home.lock().unwrap();
            let path = request.path.as_str();
            if home.down || (home.keeps_quiet && path.ends_with("/keys/query")) {
                return Some(Reply::Status(500, "{}".to_owned()));
            }
            if path.contains("/sendToDevice/")
                && let Some(refused) = home.refuses.pop_front()
            {
                return Some(refused);
            }
            if home.members_late && path.ends_with("/members") {
                return Some(Reply::Late(home.answer(request)?.to_string()));
            }
            if home.cancel_late && path.contains("/sendToDevice/m.key.verification.cancel/") {
                let body: Value = serde_json::from_str(&request.body).unwrap();
                let mut events = Vec::new();
                if let Some(to) = body["messages"][me().as_str()].as_object() {
                    for (device, content) in to {
                        if device != OURS && device != THIRD {
                            events.push(json!({
                                "type": "m.key.verification.cancel",
                                "sender": me(),
                                "content": content,
                            }));
                        }
                    }
                }
                drop(home);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    delayed_home.lock().unwrap().from_us.extend(events);
                });
                return Some(Reply::Late("{}".to_owned()));
            }
            if home.loses_answers && path.contains("/sendToDevice/") {
                home.answer(request);
                return Some(Reply::Status(500, "{}".to_owned()));
            }
            if path.ends_with("/keys/device_signing/upload")
                && home.wants_password
                && !request.body.contains(PASSWORD)
            {
                let ways = json!({
                    "flows": [{ "stages": ["m.login.password"] }],
                    "params": {},
                    "session": "uia-session",
                });
                return Some(Reply::Status(401, ways.to_string()));
            }
            if path.ends_with("/keys/device_signing/upload") {
                let upload = serde_json::from_str::<Value>(&request.body).unwrap();
                let trip = home.trips.take_if(|_| upload["auth"]["type"] == "m.oauth");
                if matches!(trip, Some(Trip::Before)) {
                    return Some(Reply::Status(500, "{}".to_owned()));
                }
                if let Some(ways) = home.refuses(&upload) {
                    return Some(Reply::Status(401, ways.to_string()));
                }
                if matches!(trip, Some(Trip::After)) {
                    home.answer(request)?;
                    return Some(Reply::Status(500, "{}".to_owned()));
                }
            }
            let kept = path.split_once("/account_data/").map(|(_, kind)| kind);
            if request.method == "GET"
                && let Some(content) = kept.and_then(|kind| home.data.get(kind))
            {
                return Some(Reply::Json(content.to_string()));
            }
            // (A chat that is encrypted says so in the sync.)
            let not_there = ["/room_keys/version", "/state/m.room.encryption/"];
            let not_there = not_there.iter().any(|end| path.ends_with(end));
            if request.method == "GET" && (kept.is_some() || not_there) {
                let nothing = json!({ "errcode": "M_NOT_FOUND", "error": "nothing there" });
                return Some(Reply::Status(404, nothing.to_string()));
            }
            Some(Reply::Json(home.answer(request)?.to_string()))
        }),
    )
    .await
}

const PASSWORD: &str = "the password";

/// The chat with the other person, and who that is.
fn room_with() -> (&'static RoomId, &'static UserId) {
    (room(), user_id!("@them:localhost"))
}

pub(super) fn members() -> Vec<Value> {
    [me(), room_with().1]
        .map(|user| {
            let mut joined = fake::state(
                "m.room.member",
                user.as_str(),
                json!({ "membership": "join" }),
            );
            joined["sender"] = json!(user);
            joined["room_id"] = json!(room());
            joined
        })
        .to_vec()
}

/// Makes an identity for the account on `machine` and gives it to the server, with the
/// keys of that device, signed by it.
async fn makes_the_identity(machine: &OlmMachine, home: &Mutex<Home>) {
    let made = machine.bootstrap_cross_signing(true).await.unwrap();
    let mut home = home.lock().unwrap();
    if let Some(upload) = &made.upload_keys_req {
        let AnyOutgoingRequest::KeysUpload(keys) = upload.request() else {
            panic!("no upload of the device's keys");
        };
        if let Some(keys) = &keys.device_keys {
            let keys = serde_json::to_value(keys).unwrap();
            home.devices.insert(machine.device_id().to_string(), keys);
        }
    }
    let identity = &made.upload_signing_keys_req;
    let kinds = [
        ("master_keys", &identity.master_key),
        ("self_signing_keys", &identity.self_signing_key),
        ("user_signing_keys", &identity.user_signing_key),
    ];
    for (kind, key) in kinds {
        let key = serde_json::to_value(key.as_ref().unwrap()).unwrap();
        home.identity.insert(kind.to_owned(), key);
    }
    home.sign(&serde_json::to_value(&made.upload_signatures_req.signed_keys).unwrap());
}

/// Two devices of one account.
struct Pair {
    client: Client,
    home: Arc<Mutex<Home>>,
    /// The other one.
    other: OlmMachine,
    /// A third one, which has no part in the verification.
    third: OlmMachine,
    /// The other one does not ask the server for keys.
    behind: bool,
    /// Answer `KeysClaim` for the other device so it can establish an Olm session and
    /// encrypt `m.secret.send` replies to ours.
    share_secrets: bool,
    verifier: Verifier,
    events: MatrixEventRx,
    /// Everything the app was told, in order.
    stages: Vec<VerifyUpdate>,
    status: Vec<Security>,
    failed: Vec<String>,
    /// The identity of the other person that the last warning was about.
    told: Option<IdentityKey>,
    /// What the app was told of people while an answer was waited for.
    unread: Vec<MatrixEvent>,
    server: fake::Server,
}

impl Pair {
    /// The account's identity is that of the device `owner`.
    async fn new(owner: &str) -> Self {
        Self::with(OTHER, owner).await
    }

    /// The same, and the other device is called `other`.
    async fn with(other: &str, owner: &str) -> Self {
        let home = Arc::new(Mutex::new(Home::default()));
        let server = serving(&home).await;
        let ours = client_at(&server.url, me(), device_id!("OURS")).await;
        Self::of(ours, home, server, other, owner).await
    }

    /// The same, with stores in `dir` that have the fewest connections there can be: one to
    /// write, and one to read.
    async fn on_one_connection(dir: &std::path::Path, owner: &str) -> Self {
        let home = Arc::new(Mutex::new(Home::default()));
        let server = serving(&home).await;
        let config = matrix_sdk::SqliteStoreConfig::new(dir).pool_max_size(2);
        let state = matrix_sdk::SqliteStateStore::open_with_config(&config).await;
        let crypto = matrix_sdk::SqliteCryptoStore::open_with_config(&config).await;
        let (crypto, handle) = CryptoHandle::share(crypto.unwrap());
        let stores = StoreConfig::new(CrossProcessLockConfig::SingleProcess)
            .state_store(state.unwrap())
            .crypto_store(crypto);
        let ours = client_on(stores, handle, &server.url, me(), device_id!("OURS")).await;
        Self::of(ours, home, server, OTHER, owner).await
    }

    async fn of(
        (client, crypto, ours): (Client, CryptoHandle, OlmMachine),
        home: Arc<Mutex<Home>>,
        server: fake::Server,
        other: &str,
        owner: &str,
    ) -> Self {
        let other = OlmMachine::new(me(), other.into()).await;
        let third = OlmMachine::new(me(), device_id!("THIRD")).await;
        let owner = [&ours, &other, &third]
            .into_iter()
            .find(|machine| machine.device_id() == owner)
            .unwrap();
        makes_the_identity(owner, &home).await;
        let (tx, events) = crate::matrix::matrix_event_channel();
        let verifier = Verifier::start(&client, &crypto, tx, Door::default());
        let mut pair = Self {
            client,
            home,
            other,
            third,
            behind: false,
            share_secrets: false,
            verifier,
            events,
            stages: Vec::new(),
            status: Vec::new(),
            failed: Vec::new(),
            told: None,
            unread: Vec::new(),
            server,
        };
        // Each gets to know the other.
        for _ in 0..3 {
            pair.round().await;
        }
        pair
    }

    /// The server's answer to who asks for the account's keys.
    fn keys(&self) -> KeysQueryResponse {
        let keys = self.home.lock().unwrap().keys();
        let of = |kind: &str| keys.get(kind).cloned().unwrap_or(json!({}));
        let mut answer = KeysQueryResponse::new();
        answer.device_keys = serde_json::from_value(of("device_keys")).unwrap();
        answer.master_keys = serde_json::from_value(of("master_keys")).unwrap();
        answer.self_signing_keys = serde_json::from_value(of("self_signing_keys")).unwrap();
        answer.user_signing_keys = serde_json::from_value(of("user_signing_keys")).unwrap();
        answer
    }

    /// The third device, which has the identity, signs `device`.
    async fn the_third_signs(&self, device: &str) {
        let (id, _) = self.third.query_keys_for_users([me()]);
        self.third
            .mark_request_as_sent(&id, AnyIncomingResponse::KeysQuery(&self.keys()))
            .await
            .unwrap();
        let device = self.third.get_device(me(), device.into(), None).await;
        let signed = device.unwrap().unwrap().verify().await.unwrap();
        let signed = serde_json::to_value(&signed.signed_keys).unwrap();
        self.home.lock().unwrap().sign(&signed);
    }

    /// The keys of the other person `theirs`, signed by the other device, which has the
    /// identity. (Ours sees nothing of it yet.)
    async fn the_other_signs(&self, theirs: Value) -> Value {
        let them = room_with().1;
        self.home.lock().unwrap().them = theirs;
        let (id, _) = self.other.query_keys_for_users([me(), them]);
        self.other
            .mark_request_as_sent(&id, AnyIncomingResponse::KeysQuery(&self.keys()))
            .await
            .unwrap();
        let identity = self.other.get_identity(them, None).await.unwrap();
        let identity = identity.and_then(|identity| identity.other()).unwrap();
        let signed = identity.verify().await.unwrap();
        let signed = serde_json::to_value(&signed.signed_keys).unwrap();
        let mut home = self.home.lock().unwrap();
        home.sign_them(&signed);
        std::mem::take(&mut home.them)
    }

    /// The other device's `request` goes to ours, with the next sync.
    async fn sends(&self, request: &ToDeviceRequest) {
        for devices in request.messages.values() {
            for (device, content) in devices {
                if [OURS, "*"].contains(&device.to_string().as_str()) {
                    let ev = json!({
                        "type": request.event_type, "sender": me(), "content": content,
                    });
                    let mut home = self.home.lock().unwrap();
                    if request.event_type.to_string() == "m.room.encrypted" {
                        if home.drop_other_encrypted {
                            continue;
                        }
                        if let Some(held) = &mut home.hold_other_encrypted {
                            held.push(ev);
                            continue;
                        }
                    }
                    home.for_us.push(ev);
                }
            }
        }
        let sent = ToDeviceResponse::new();
        self.other
            .mark_request_as_sent(&request.txn_id, AnyIncomingResponse::ToDevice(&sent))
            .await
            .unwrap();
    }

    async fn sends_this(&self, request: OutgoingVerificationRequest) {
        match request {
            OutgoingVerificationRequest::ToDevice(request) => self.sends(&request).await,
            OutgoingVerificationRequest::InRoom(_) => panic!("not between devices"),
        }
    }

    /// Both devices sync once: what waits goes to and fro.
    async fn round(&mut self) {
        for waiting in self.other.outgoing_requests().await.unwrap() {
            let id = waiting.request_id();
            #[expect(clippy::wildcard_enum_match_arm, reason = "the rest is not looked at")]
            match waiting.request() {
                AnyOutgoingRequest::ToDeviceRequest(request) => self.sends(request).await,
                AnyOutgoingRequest::KeysQuery(_) if self.behind => {}
                AnyOutgoingRequest::KeysQuery(_) => {
                    let answer = self.keys();
                    self.other
                        .mark_request_as_sent(id, AnyIncomingResponse::KeysQuery(&answer))
                        .await
                        .unwrap();
                }
                AnyOutgoingRequest::KeysUpload(request) => {
                    if let Some(keys) = &request.device_keys {
                        let keys = serde_json::to_value(keys).unwrap();
                        let mut home = self.home.lock().unwrap();
                        home.devices
                            .insert(self.other.device_id().to_string(), keys);
                    }
                    let counts = json!({ "signed_curve25519": 50 });
                    let answer = KeysUploadResponse::new(serde_json::from_value(counts).unwrap());
                    self.other
                        .mark_request_as_sent(id, AnyIncomingResponse::KeysUpload(&answer))
                        .await
                        .unwrap();
                }
                AnyOutgoingRequest::KeysClaim(claim) if self.share_secrets => {
                    let mut claimed = serde_json::Map::new();
                    {
                        let mut home = self.home.lock().unwrap();
                        for (user, devices) in &claim.one_time_keys {
                            let mut user_map = serde_json::Map::new();
                            for device in devices.keys() {
                                if let Some((key_id, key)) = home
                                    .one_time_keys
                                    .get_mut(device.as_str())
                                    .and_then(VecDeque::pop_front)
                                {
                                    user_map.insert(device.to_string(), json!({ key_id: key }));
                                }
                            }
                            if !user_map.is_empty() {
                                claimed.insert(user.to_string(), Value::Object(user_map));
                            }
                        }
                    }
                    let answer = KeysClaimResponse::new(
                        serde_json::from_value(Value::Object(claimed)).unwrap(),
                    );
                    self.other
                        .mark_request_as_sent(id, AnyIncomingResponse::KeysClaim(&answer))
                        .await
                        .unwrap();
                }
                AnyOutgoingRequest::SignatureUpload(request) => {
                    let signed = serde_json::to_value(&request.signed_keys).unwrap();
                    self.home.lock().unwrap().other_signs(signed);
                    let answer = SignaturesResponse::new();
                    self.other
                        .mark_request_as_sent(id, AnyIncomingResponse::SignatureUpload(&answer))
                        .await
                        .unwrap();
                }
                _ => {}
            }
        }
        self.client
            .sync_once(SyncSettings::default())
            .await
            .unwrap();
        let came: Vec<_> = self.home.lock().unwrap().from_us.drain(..).collect();
        let mut changed = DeviceLists::new();
        changed.changed.push(me().to_owned());
        let changes = EncryptionSyncChanges {
            to_device_events: came
                .iter()
                .map(|event| Raw::from_json_string(event.to_string()).unwrap())
                .collect(),
            changed_devices: &changed,
            one_time_keys_counts: &serde_json::from_value(json!({ "signed_curve25519": 50 }))
                .unwrap(),
            unused_fallback_keys: None,
            next_batch_token: None,
        };
        let settings = DecryptionSettings {
            sender_device_trust_requirement: TrustRequirement::Untrusted,
        };
        self.other
            .receive_sync_changes(changes, &settings)
            .await
            .unwrap();
        // As the session's loop does it.
        let request = self.verifier.next_incoming();
        if let Ok(request) = tokio::time::timeout(Duration::from_millis(5), request).await {
            self.verifier.on_incoming(request).await;
        }
        self.take_events();
    }

    fn take_events(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            #[expect(clippy::wildcard_enum_match_arm, reason = "the rest is not looked at")]
            match event {
                MatrixEvent::Verification(update) => self.stages.push(update),
                MatrixEvent::Security(status) => self.status.push(status),
                MatrixEvent::ActionFailed(why) => self.failed.push(why),
                _ => {}
            }
        }
    }

    /// Goes on until `there`.
    async fn until(&mut self, what: &str, there: impl Fn(&Self) -> bool) {
        let began = std::time::Instant::now();
        while !there(self) {
            assert!(
                began.elapsed() < Duration::from_secs(40),
                "never came to: {what}; {:?} {:?} {:?}",
                self.stages,
                self.status,
                self.failed
            );
            self.round().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Until this device knows the account's own identity for sure, or no longer.
    async fn until_own(&mut self, wanted: bool) {
        for _ in 0..200 {
            if own_identity_verified(&self.client).await == Some(wanted) {
                return;
            }
            self.round().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the own identity never got there: {:?}", self.status);
    }

    /// This device verifies the account's own identity, whichever that is now.
    async fn knows_our_own(&mut self) {
        let own = self.client.encryption().get_user_identity(me()).await;
        own.unwrap().unwrap().verify().await.unwrap();
        self.until_own(true).await;
    }

    /// Until `people` have so many members of the chat still to look at.
    async fn looks_at(&mut self, people: &Identities, wanted: usize) {
        let chat = self.client.get_room(room_with().0).unwrap();
        for _ in 0..200 {
            if people.still_to_look_at(&chat).await == wanted {
                return;
            }
            self.round().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("never {wanted} to look at");
    }

    /// The other person, with `keys`: in a chat with us, their keys known here.
    async fn knows_them(&mut self, keys: Value) -> UserIdentity {
        let mut chat = fake::joined(false, vec![encryption()]);
        let events = chat["state"]["events"].as_array_mut().unwrap();
        events.extend(members());
        {
            let mut home = self.home.lock().unwrap();
            home.them = keys;
            home.chat = Some(chat);
        }
        self.round().await;
        self.they_are_looked_up().await
    }

    async fn they_are_looked_up(&self) -> UserIdentity {
        let them = crate::matrix::direct::identity_now(&self.client, room_with().1).await;
        them.unwrap().expect("their identity")
    }

    /// Until the identity the other person has here is the one a change is measured by.
    async fn until_kept(&mut self) {
        let began = std::time::Instant::now();
        while !kept(&self.client, room_with().1).await {
            assert!(began.elapsed() < Duration::from_secs(20), "not looked at");
            self.round().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Until the last word of `warnings` is that nobody (`None`), or only the other person,
    /// has a warning, and which.
    async fn warned(&mut self, warnings: &mut MatrixEventRx, wanted: Option<Warning>) {
        let mut last = None;
        for _ in 0..200 {
            let mut news = std::mem::take(&mut self.unread);
            news.extend(std::iter::from_fn(|| warnings.try_recv().ok()));
            for event in news {
                if let MatrixEvent::Identity(IdentityEvent::Changed { people, .. }) = event {
                    last = Some(people.first().map(|person| person.warning));
                    self.told = people.first().and_then(|person| person.key);
                }
            }
            if last == Some(wanted) {
                return;
            }
            self.round().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("wanted {wanted:?}, was {last:?}");
    }

    /// Decides what `warning` asks for (to accept the new identity of the other person, or to
    /// withdraw their verification), about the identity that was told: what is said.
    async fn decides(
        &mut self,
        people: &mut Identities,
        warnings: &mut MatrixEventRx,
        warning: Warning,
    ) -> Result<(), String> {
        people.handle(IdentityCmd::Resolve {
            request: 1,
            user_id: room_with().1.to_string(),
            warning,
            key: self.told,
        });
        let answer = async {
            loop {
                match warnings.recv().await.expect("no answer comes any more") {
                    MatrixEvent::Identity(IdentityEvent::Resolved { result, .. }) => return result,
                    // The list can be told anew before the answer.
                    other => self.unread.push(other),
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(20), answer)
            .await
            .expect("no answer")
    }

    fn stage(&self) -> Option<&VerifyStage> {
        self.stages.last().map(|update| &update.stage)
    }

    async fn answers(&mut self, answer: Answer) {
        let flow = self.stages.last().unwrap().flow;
        self.verifier
            .handle(VerifyCmd::Answer { flow, answer })
            .await;
    }

    /// The other person asks in the chat to verify us: what the user is told instead of being
    /// asked.
    async fn is_asked_by_them(&mut self, id: &str) -> String {
        let asked = json!({
            "msgtype": "m.key.verification.request", "body": "", "from_device": "THEIRS",
            "methods": ["m.sas.v1"], "to": me(),
        });
        let mut chat = fake::joined(false, vec![encryption()]);
        chat["timeline"]["events"] =
            json!([said("m.room.message", room_with().1.as_str(), id, asked)]);
        self.home.lock().unwrap().chat = Some(chat);
        self.until("a word on the request", |pair| {
            !pair.failed.is_empty() || pair.stage() == Some(&VerifyStage::Requested)
        })
        .await;
        self.failed.pop().expect("the user is asked")
    }

    /// Whether the last verification still does something, over or not.
    fn is_busy(&self) -> bool {
        let running = self.verifier.running.as_ref();
        running.is_some_and(|running| !running.task.is_finished())
    }

    /// The request that is open on the other device.
    fn asked(&self) -> Option<VerificationRequest> {
        let requests = self.other.get_verification_requests(me());
        requests.into_iter().find(|request| !request.is_cancelled())
    }

    fn their_sas(&self) -> Option<Sas> {
        let request = self.asked()?;
        match self
            .other
            .get_verification(me(), request.flow_id().as_str())
        {
            Some(Verification::SasV1(sas)) => Some(*sas),
            Some(_) | None => None,
        }
    }

    /// Our device asks the other one, `other`, which says yes; ours has not heard that yet.
    async fn is_accepted(&mut self, other: &str) -> VerificationRequest {
        let device_id = other.to_owned();
        self.verifier
            .handle(VerifyCmd::RequestDevice { device_id })
            .await;
        self.until("the request arrives", |pair| pair.asked().is_some())
            .await;
        let request = self.asked().unwrap();
        let ready = request.accept_with_methods(vec![VerificationMethod::SasV1]);
        self.sends_this(ready.unwrap()).await;
        request
    }

    /// How often our device has begun a comparison.
    fn beginnings(&self) -> usize {
        let sent = self.server.requests().into_iter();
        sent.filter(|request| {
            let begins = "/sendToDevice/m.key.verification.start/";
            request.path.contains(begins)
        })
        .count()
    }

    /// Our device syncs, and the other one has heard nothing of it so far.
    async fn only_ours_syncs(&mut self) {
        let synced = self.client.sync_once(SyncSettings::default()).await;
        synced.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    /// Our device asks as `command` says, the other one accepts, and both get as far as
    /// the emoji.
    async fn we_ask(&mut self, command: VerifyCmd) -> Sas {
        self.verifier.handle(command).await;
        self.until("the request arrives", |pair| pair.asked().is_some())
            .await;
        let request = self.asked().unwrap();
        let ready = request
            .accept_with_methods(vec![VerificationMethod::SasV1])
            .unwrap();
        self.sends_this(ready).await;
        self.until("our device begins", |pair| pair.their_sas().is_some())
            .await;
        let sas = self.their_sas().unwrap();
        self.sends_this(sas.accept().unwrap()).await;
        self.up_to_the_emoji(sas).await
    }

    /// The other device asks ours.
    async fn other_asks(&self) -> VerificationRequest {
        let ours = self.other.get_device(me(), device_id!("OURS"), None).await;
        let (request, asked) = ours
            .unwrap()
            .unwrap()
            .request_verification_with_methods(vec![VerificationMethod::SasV1]);
        self.sends_this(asked).await;
        request
    }

    /// The other device asks ours, which accepts.
    async fn they_ask(&mut self) -> Sas {
        let request = self.other_asks().await;
        self.until("the request arrives", |pair| {
            pair.stage() == Some(&VerifyStage::Requested)
        })
        .await;
        self.answers(Answer::Accept).await;
        self.until("our device accepts", |_| request.is_ready())
            .await;
        let (sas, start) = request.start_sas().await.unwrap().unwrap();
        self.sends_this(start).await;
        self.up_to_the_emoji(sas).await
    }

    async fn up_to_the_emoji(&mut self, sas: Sas) -> Sas {
        self.until("the emoji", |pair| {
            matches!(pair.stage(), Some(VerifyStage::Compare { .. })) && sas.can_be_presented()
        })
        .await;
        sas
    }

    /// The user of the other device says that they match.
    async fn they_confirm(&self, sas: &Sas) {
        let (requests, signature) = sas.confirm().await.unwrap();
        for request in requests {
            self.sends_this(request).await;
        }
        if let Some(signature) = signature {
            let signed = serde_json::to_value(&signature.signed_keys).unwrap();
            self.home.lock().unwrap().other_signs(signed);
        }
    }

    /// Both say that they match, and it goes on until the end.
    async fn both_confirm(&mut self, sas: &Sas) {
        self.answers(Answer::Match).await;
        // Wait for our `mac` to reach the server before the other device sends its `mac`:
        // `self.other` is a bare `OlmMachine` without `Flow::catch_up`, so if our `done`
        // (sent on sync) overtook our `mac` (from `sas.confirm()`) into `from_us`, `other`
        // would drop `done` and never sign.
        let began = std::time::Instant::now();
        while !self
            .home
            .lock()
            .unwrap()
            .from_us
            .iter()
            .any(|ev| ev["type"] == "m.key.verification.mac")
        {
            assert!(
                began.elapsed() < Duration::from_secs(20),
                "our mac never reached the server: {:?}",
                self.stages
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        self.they_confirm(sas).await;
        self.until("the end", |pair| {
            pair.stage().is_some_and(VerifyStage::is_final)
        })
        .await;
    }

    /// How it ended: whose verification it was in the end, and the last stage.
    fn ended(&self) -> (bool, String) {
        let last = self.stages.last().unwrap();
        assert!(last.own);
        (last.this_device, format!("{:?}", last.stage))
    }

    /// Some more syncs, for what comes late: how this device is shown then.
    async fn in_the_end(&mut self) -> DeviceTrust {
        for _ in 0..40 {
            self.round().await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(self.failed.is_empty(), "{:?}", self.failed);
        self.status.last().unwrap().device
    }

    /// Whether the account's identity was ever said to have been replaced.
    fn was_replaced(&self) -> bool {
        self.status.iter().any(|status| status.replaced)
    }

    /// Whether this device was ever shown as verified.
    fn was_verified(&self) -> bool {
        self.status
            .iter()
            .any(|status| status.device == DeviceTrust::Verified)
    }

    /// `request_id`s of every `m.secret.request` (action `"request"`) sent by our device
    /// for `secret_name`.
    fn secret_requests(&self, secret_name: &str) -> Vec<String> {
        secret_requests_on(&self.server, secret_name)
    }

    /// How many `m.dummy` nudges our device sent to itself (`send_queued`).
    fn dummy_nudges(&self) -> usize {
        self.server
            .requests()
            .into_iter()
            .filter(|request| request.path.contains("/sendToDevice/m.dummy/"))
            .count()
    }

    /// Whether our device holds all three private cross-signing keys.
    async fn has_all_cross_signing(&self) -> bool {
        self.client
            .encryption()
            .cross_signing_status()
            .await
            .is_some_and(|status| status.is_complete())
    }
}

const THIS: bool = true;
const THE_OTHER: bool = false;

fn the_other() -> VerifyCmd {
    VerifyCmd::RequestDevice {
        device_id: OTHER.to_owned(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_verified_device_verifies_this_one() {
    let mut pair = Pair::new(OTHER).await;
    let sas = pair.we_ask(VerifyCmd::Request).await;
    assert!(!pair.was_verified());
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Done".to_owned()));
    assert_eq!(pair.in_the_end().await, DeviceTrust::Verified);
    assert!(!pair.was_replaced(), "{:?}", pair.status);
    pair.verifier.abandon().await;
}

/// `request_id`s of every `m.secret.request` (action `"request"`) recorded by `server`
/// for `secret_name`.
fn secret_requests_on(server: &fake::Server, secret_name: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for request in server.requests() {
        if !request.path.contains("/sendToDevice/m.secret.request/") {
            continue;
        }
        let Ok(body) = serde_json::from_str::<Value>(&request.body) else {
            continue;
        };
        let to = body["messages"][me().as_str()].as_object();
        for (_, content) in to.into_iter().flatten() {
            if content["action"] == "request"
                && content["name"] == secret_name
                && let Some(id) = content["request_id"].as_str()
            {
                ids.push(id.to_owned());
            }
        }
    }
    ids
}

/// Retry schedule for tests that expect secret recovery after dropped initial requests,
/// spaced far enough apart that each retry is flushed to the wire before the next slot
/// even under heavy CPU load.
const RETRY_KEY_WAIT: [(Duration, bool); 6] = [
    (Duration::ZERO, false),
    (Duration::from_millis(200), false),
    (Duration::from_millis(200), true),
    (Duration::from_millis(400), false),
    (Duration::from_millis(1000), true),
    (Duration::from_millis(600), false),
];

/// Schedule with three `ask` slots spaced cleanly apart to confirm `MAX_SECRET_RETRIES`
/// hard-caps at two distinct retries on the wire even under heavy load.
const THREE_ASK_WAIT: [(Duration, bool); 6] = [
    (Duration::ZERO, false),
    (Duration::from_millis(300), true),
    (Duration::from_millis(1200), true),
    (Duration::from_millis(1200), true),
    (Duration::from_millis(600), false),
    (Duration::from_millis(300), false),
];

/// Schedule whose first ask slot sits seconds after `Done`, so tests asserting that timely
/// keys or cancellation prevent a retry never race the retry clock under heavy load.
const DELAYED_KEY_WAIT: [(Duration, bool); 6] = [
    (Duration::ZERO, false),
    (Duration::from_millis(100), false),
    (Duration::from_millis(200), false),
    (Duration::from_millis(500), false),
    (Duration::from_millis(2200), true),
    (Duration::from_millis(600), false),
];

/// All three cross-signing secret names.
const CROSS_SIGNING_SECRETS: [&str; 3] = [
    "m.cross_signing.master",
    "m.cross_signing.self_signing",
    "m.cross_signing.user_signing",
];

/// When the old device has not yet marked this device trusted when the initial
/// `m.secret.request`s arrive (in real sessions typically because this device's `done`
/// overtook its `mac`, or if secret requests arrive before `done`), the old device drops
/// them all as untrusted. Once the old device signs this one, asking again recovers all
/// three cross-signing keys.
#[tokio::test(flavor = "multi_thread")]
async fn secret_requests_that_overtake_done_are_asked_again() {
    let mut pair = Pair::new(OTHER).await;
    pair.share_secrets = true;
    pair.verifier.key_wait = &RETRY_KEY_WAIT;
    pair.home.lock().unwrap().hold_ours_done = true;

    let sas = pair.we_ask(VerifyCmd::Request).await;
    // New device confirms first; old device confirms into WaitingForDone and sends mac + done.
    pair.answers(Answer::Match).await;
    pair.they_confirm(&sas).await;

    // Wait until our initial secret requests have been sent AND delivered to `other` while
    // our `done` is still held, so `other` drops them as untrusted.
    pair.until(
        "initial secret requests dropped by untrusted peer",
        |pair| {
            !pair.home.lock().unwrap().held_ours_done.is_empty()
                && CROSS_SIGNING_SECRETS
                    .iter()
                    .all(|name| pair.secret_requests(name).len() == 1)
        },
    )
    .await;
    for _ in 0..3 {
        pair.round().await;
    }
    assert!(!pair.has_all_cross_signing().await);

    // Now `done` reaches `other`, which marks ours verified and uploads its signature.
    pair.home.lock().unwrap().release_ours_done();
    pair.until("verified with all signing keys after retry", |pair| {
        pair.stage() == Some(&VerifyStage::Done)
            && pair.status.last().is_some_and(|s| {
                s.device == DeviceTrust::Verified && s.signing_keys && s.master_key
            })
    })
    .await;
    assert!(pair.has_all_cross_signing().await);
    assert!(pair.dummy_nudges() >= 1);
    for name in CROSS_SIGNING_SECRETS {
        assert!(
            pair.secret_requests(name).len() >= 2,
            "{name} should have been re-requested"
        );
    }
    pair.verifier.abandon().await;
}

/// Partial race loss: only one secret request overtakes `done` and is dropped by the old
/// device, while the other two arrive after `done` and succeed immediately (tested both
/// when the dropped key is `master` — where `has_signing_keys` is already true — and when
/// it is `user_signing`). Only the missing secret is asked for again.
#[tokio::test(flavor = "multi_thread")]
async fn partial_secret_loss_when_some_requests_overtake_done_recovers_missing_keys() {
    for (dropped, kept) in [
        (
            "m.cross_signing.master",
            [
                "m.cross_signing.self_signing",
                "m.cross_signing.user_signing",
            ],
        ),
        (
            "m.cross_signing.user_signing",
            ["m.cross_signing.master", "m.cross_signing.self_signing"],
        ),
    ] {
        const PARTIAL_KEY_WAIT: [(Duration, bool); 6] = [
            (Duration::ZERO, false),
            (Duration::from_millis(500), false),
            (Duration::from_millis(2000), true),
            (Duration::from_millis(500), false),
            (Duration::from_millis(2000), true),
            (Duration::from_millis(1000), false),
        ];
        let mut pair = Pair::new(OTHER).await;
        pair.share_secrets = true;
        pair.verifier.key_wait = &PARTIAL_KEY_WAIT;
        {
            let mut home = pair.home.lock().unwrap();
            home.hold_ours_done = true;
            home.hold_secret_names = kept.iter().map(|s| (*s).to_owned()).collect();
        }

        let sas = pair.we_ask(VerifyCmd::Request).await;
        pair.answers(Answer::Match).await;
        pair.they_confirm(&sas).await;

        pair.until(
            "the overtaking secret request reaches peer before done",
            |pair| {
                let home = pair.home.lock().unwrap();
                !home.held_ours_done.is_empty()
                    && home.held_secret_requests.len() == kept.len()
                    && pair.secret_requests(dropped).len() == 1
            },
        )
        .await;
        // Let `other` process and drop the overtaking request while `done` is still held.
        for _ in 0..3 {
            pair.round().await;
        }
        // Release `done` followed by the two kept requests: `other` serves those two, but
        // the dropped one is still missing until our retry asks for it.
        pair.home.lock().unwrap().release_ours_done();
        pair.until("all cross-signing keys recovered", |pair| {
            pair.stage() == Some(&VerifyStage::Done)
                && pair
                    .status
                    .last()
                    .is_some_and(|s| s.signing_keys && s.master_key)
        })
        .await;
        assert!(pair.has_all_cross_signing().await, "dropped={dropped}");
        assert!(
            pair.secret_requests(dropped).len() >= 2,
            "dropped={dropped} should be requested again"
        );
        for name in kept {
            assert_eq!(
                pair.secret_requests(name).len(),
                1,
                "already-received {name} should not be requested again (dropped={dropped})"
            );
        }
        pair.verifier.abandon().await;
    }
}

/// A slow first answer (3 to 9 s) whose reply arrives after our retry at 3 s replaced its
/// `request_id` in the store is dropped by the SDK; the second question's reply must still
/// arrive before retry #2 (at 15 s) and bring all keys intact. Uses the real production
/// `KEY_WAIT` schedule.
#[tokio::test(flavor = "multi_thread")]
async fn slow_first_secret_reply_dropped_after_retry_is_recovered_by_the_second_request() {
    let mut pair = Pair::new(OTHER).await;
    pair.share_secrets = true;
    // Use the exact production `KEY_WAIT` (retries at 3 s and 15 s). Hold the signature
    // until all 3 encrypted R1 replies are captured so `await_signing_keys` starts its
    // 3 s clock only after R1's replies are safely stashed, even under heavy load.
    {
        let mut home = pair.home.lock().unwrap();
        home.held = Some(Vec::new());
        home.hold_other_encrypted = Some(Vec::new());
    }

    let sas = pair.we_ask(VerifyCmd::Request).await;
    // Old device confirms first, so it trusts ours immediately and answers R1.
    pair.they_confirm(&sas).await;
    pair.until("mac arrives", |pair| {
        matches!(pair.stage(), Some(VerifyStage::Compare { .. }))
    })
    .await;
    pair.answers(Answer::Match).await;
    pair.until("first encrypted secret replies held before Done", |pair| {
        let home = pair.home.lock().unwrap();
        home.held.as_ref().is_some_and(|h| !h.is_empty())
            && home
                .hold_other_encrypted
                .as_ref()
                .is_some_and(|held| held.len() >= 3)
    })
    .await;
    // Stash R1's encrypted replies separately so they stay delayed past the 3 s retry.
    let slow_first_replies: Vec<Value> = std::mem::take(
        pair.home
            .lock()
            .unwrap()
            .hold_other_encrypted
            .as_mut()
            .unwrap(),
    );
    for name in CROSS_SIGNING_SECRETS {
        assert_eq!(pair.secret_requests(name).len(), 1);
    }
    assert!(!has_signing_keys(&pair.client).await);

    // Release the signature so `OURS` transitions to `Done` and starts `KEY_WAIT` at t=0.
    pair.home.lock().unwrap().other_is_back();
    pair.until("verified with signature", |pair| {
        pair.stage() == Some(&VerifyStage::Done)
    })
    .await;
    let done_at = std::time::Instant::now();

    // Wait for production retry #1 at 3 s to replace R1 with R2 and send R2 to `other`.
    pair.until("retry #1 sent with new request_id", |pair| {
        CROSS_SIGNING_SECRETS
            .iter()
            .all(|name| pair.secret_requests(name).len() == 2)
    })
    .await;
    for name in CROSS_SIGNING_SECRETS {
        let ids = pair.secret_requests(name);
        assert_ne!(ids[0], ids[1], "{name} retry must use a fresh request_id");
    }
    // Wait until at least 4 s after Done (inside the 3–9 s slow-reply window) before
    // delivering the slow first replies, while keeping R2's replies held for a beat.
    while done_at.elapsed() < Duration::from_secs(4) {
        pair.round().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    pair.until("R2 replies produced by peer", |pair| {
        pair.home
            .lock()
            .unwrap()
            .hold_other_encrypted
            .as_ref()
            .is_some_and(|held| held.len() >= 3)
    })
    .await;
    // Deliver ONLY the slow R1 replies now (~4 s) and confirm the SDK drops them because
    // R2 replaced R1 in the store.
    pair.home.lock().unwrap().for_us.extend(slow_first_replies);
    for _ in 0..4 {
        pair.round().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !has_signing_keys(&pair.client).await,
        "SDK must drop slow R1 replies after R2 replaced them"
    );

    // Now release R2's replies (~4.5–5 s, well before retry #2 at 15 s): R2 brings all keys.
    {
        let mut home = pair.home.lock().unwrap();
        let second_replies = home.hold_other_encrypted.take().unwrap();
        home.for_us.extend(second_replies);
    }
    pair.until("R2 replies deliver all signing keys", |pair| {
        pair.status
            .last()
            .is_some_and(|s| s.signing_keys && s.master_key)
    })
    .await;
    assert!(pair.has_all_cross_signing().await);
    for name in CROSS_SIGNING_SECRETS {
        assert_eq!(
            pair.secret_requests(name).len(),
            2,
            "retry #2 should not fire once R2 brought {name}"
        );
    }
    pair.verifier.abandon().await;
}

/// When keys arrive promptly on the first request, no second request is ever sent.
#[tokio::test(flavor = "multi_thread")]
async fn keys_that_arrive_in_time_cause_no_second_request() {
    let mut pair = Pair::new(OTHER).await;
    pair.share_secrets = true;
    pair.verifier.key_wait = &DELAYED_KEY_WAIT;

    let sas = pair.we_ask(VerifyCmd::Request).await;
    // Old device confirms first so initial secret requests succeed immediately.
    pair.they_confirm(&sas).await;
    pair.answers(Answer::Match).await;
    pair.until("verified with all keys and watcher done", |pair| {
        pair.stage() == Some(&VerifyStage::Done)
            && !pair.is_busy()
            && pair
                .status
                .last()
                .is_some_and(|s| s.signing_keys && s.master_key)
    })
    .await;
    // `await_signing_keys` has already exited cleanly (`!is_busy()`); run a few more sync
    // rounds to ensure no late request is queued.
    for _ in 0..5 {
        pair.round().await;
    }
    assert!(pair.has_all_cross_signing().await);
    for name in CROSS_SIGNING_SECRETS {
        assert_eq!(
            pair.secret_requests(name).len(),
            1,
            "{name} arrived in time and must not be requested twice"
        );
    }
    pair.verifier.abandon().await;
}

/// If the other device never answers, secret requests are retried at most twice — both in
/// the production `KEY_WAIT` schedule and under the hard `MAX_SECRET_RETRIES` cap.
#[tokio::test(flavor = "multi_thread")]
async fn missing_keys_are_retried_at_most_twice() {
    // Check the production schedule invariants directly.
    let retry_times: Vec<Duration> = KEY_WAIT
        .iter()
        .scan(Duration::ZERO, |acc, &(delay, ask)| {
            *acc += delay;
            Some((*acc, ask))
        })
        .filter_map(|(at, ask)| ask.then_some(at))
        .collect();
    assert_eq!(retry_times.len(), usize::from(MAX_SECRET_RETRIES));
    assert_eq!(
        retry_times,
        [Duration::from_secs(3), Duration::from_secs(15)]
    );

    let mut pair = Pair::new(OTHER).await;
    pair.share_secrets = true;
    // Even with 3 `ask` slots in the schedule, `MAX_SECRET_RETRIES` caps at 2.
    pair.verifier.key_wait = &THREE_ASK_WAIT;
    pair.home.lock().unwrap().drop_other_encrypted = true;

    let sas = pair.we_ask(VerifyCmd::Request).await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Done".to_owned()));
    pair.until("key wait finishes", |pair| !pair.is_busy())
        .await;
    for _ in 0..10 {
        pair.round().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!pair.has_all_cross_signing().await);
    for name in CROSS_SIGNING_SECRETS {
        assert_eq!(
            pair.secret_requests(name).len(),
            1 + usize::from(MAX_SECRET_RETRIES),
            "{name}: 1 initial request + at most 2 retries"
        );
    }
    pair.verifier.abandon().await;
}

/// No secret retry is sent while the other device's signature on this device is still
/// missing; once the signature arrives, asking again brings all keys.
#[tokio::test(flavor = "multi_thread")]
async fn no_secret_retry_before_the_other_device_signs_this_one() {
    let mut pair = Pair::new(OTHER).await;
    pair.share_secrets = true;
    pair.verifier.key_wait = &RETRY_KEY_WAIT;
    {
        let mut home = pair.home.lock().unwrap();
        home.held = Some(Vec::new());
        home.hold_ours_done = true;
    }

    let sas = pair.we_ask(VerifyCmd::Request).await;
    pair.answers(Answer::Match).await;
    pair.they_confirm(&sas).await;

    // Initial requests overtake `done` and are dropped by `other`.
    pair.until("initial requests dropped while done held", |pair| {
        !pair.home.lock().unwrap().held_ours_done.is_empty()
            && CROSS_SIGNING_SECRETS
                .iter()
                .all(|name| pair.secret_requests(name).len() == 1)
    })
    .await;
    for _ in 0..3 {
        pair.round().await;
    }
    // Release `done` so `other` signs into `held` (not yet visible on the server).
    pair.home.lock().unwrap().release_ours_done();
    pair.until("reaches Unsigned while signature is held", |pair| {
        pair.stage() == Some(&VerifyStage::Unsigned)
    })
    .await;
    // Wait past `RETRY_KEY_WAIT`'s first retry time (400 ms), bounded well below
    // `ASK_FOR_SIGNATURE` (10 s in tests) so the signature release below still lands in
    // time even under heavy load.
    let unsigned_at = std::time::Instant::now();
    while unsigned_at.elapsed() < Duration::from_millis(800) {
        pair.round().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for name in CROSS_SIGNING_SECRETS {
        assert_eq!(
            pair.secret_requests(name).len(),
            1,
            "{name} must not be retried before the other device's signature arrives"
        );
    }

    // Now the signature reaches the server: verification turns Done and retries bring keys.
    pair.home.lock().unwrap().other_is_back();
    pair.until("Done and all keys arrived after signature", |pair| {
        pair.stage() == Some(&VerifyStage::Done)
            && pair
                .status
                .last()
                .is_some_and(|s| s.signing_keys && s.master_key)
    })
    .await;
    assert!(pair.has_all_cross_signing().await);
    pair.verifier.abandon().await;
}

/// Stopping the verifier (logout) or starting a second verification cancels any pending
/// secret retry from the finished verification.
#[tokio::test(flavor = "multi_thread")]
async fn no_secret_retry_after_logout_or_second_verification() {
    // First ask is 2.5 s after Done: plenty of headroom for `stop()` or flow 2 to cancel
    // `await_signing_keys` even under heavy load, then we wait past 2.5 s to confirm 0 retries.
    const CANCEL_KEY_WAIT: [(Duration, bool); 4] = [
        (Duration::ZERO, false),
        (Duration::from_millis(2500), true),
        (Duration::from_millis(500), true),
        (Duration::from_millis(200), false),
    ];

    // Case 1: logout (`stop`) right after Done, before the first retry fires.
    {
        let mut pair = Pair::new(OTHER).await;
        pair.share_secrets = true;
        pair.verifier.key_wait = &CANCEL_KEY_WAIT;
        pair.home.lock().unwrap().drop_other_encrypted = true;

        let sas = pair.we_ask(VerifyCmd::Request).await;
        pair.both_confirm(&sas).await;
        assert_eq!(pair.ended(), (THIS, "Done".to_owned()));
        let done_at = std::time::Instant::now();
        for name in CROSS_SIGNING_SECRETS {
            assert_eq!(pair.secret_requests(name).len(), 1);
        }
        pair.verifier.stop().await;
        if let Some(left) = Duration::from_millis(3000).checked_sub(done_at.elapsed()) {
            tokio::time::sleep(left).await;
        }
        pair.client
            .sync_once(SyncSettings::default())
            .await
            .unwrap();
        for name in CROSS_SIGNING_SECRETS {
            assert_eq!(
                secret_requests_on(&pair.server, name).len(),
                1,
                "{name} must not be retried after logout"
            );
        }
    }

    // Case 2: a second verification begins right after Done, before the first retry fires.
    {
        let mut pair = Pair::new(OTHER).await;
        pair.share_secrets = true;
        pair.verifier.key_wait = &CANCEL_KEY_WAIT;
        pair.home.lock().unwrap().drop_other_encrypted = true;

        let sas = pair.we_ask(VerifyCmd::Request).await;
        let flow1 = sas.flow_id().as_str().to_owned();
        pair.both_confirm(&sas).await;
        assert_eq!(pair.ended(), (THIS, "Done".to_owned()));
        let done_at = std::time::Instant::now();
        // Let both sides finish and garbage-collect flow 1's Done request before flow 2
        // begins: `matrix-sdk-crypto` 0.21's `insert_request` cancels both when an old
        // `Done` request has not yet been swept by a subsequent sync (`garbage_collect`).
        while !sas.is_done()
            || pair
                .client
                .encryption()
                .get_verification_request(me(), &flow1)
                .await
                .is_some()
            || pair.other.get_verification_request(me(), &flow1).is_some()
        {
            assert!(
                done_at.elapsed() < Duration::from_secs(10),
                "flow 1 was never swept"
            );
            pair.round().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Start a second verification (aborts `await_signing_keys` of flow 1).
        pair.verifier.handle(VerifyCmd::Request).await;
        pair.until("second verification starts", |pair| {
            pair.stage() == Some(&VerifyStage::Waiting)
        })
        .await;
        while done_at.elapsed() < Duration::from_millis(3000) {
            pair.round().await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        for name in CROSS_SIGNING_SECRETS {
            assert_eq!(
                pair.secret_requests(name).len(),
                1,
                "{name} must not be retried once a second verification has begun"
            );
        }
        pair.verifier.abandon().await;
    }
}

/// Measured real-browser race: both devices confirm within one round trip, and the new
/// device's `done` arrives at the verified old device (`OURS`) ahead of its own `mac` in
/// the same sync answer (`[done, mac]`). `on_request(Done)` immediately invokes
/// `catch_up`, which feeds `done` back to `Sas` and hurries the queued signature upload
/// (`m.dummy`) instead of waiting for a 30 s encryption sync poll.
#[tokio::test(flavor = "multi_thread")]
async fn done_before_mac_at_old_device_uploads_signature_at_once() {
    let mut pair = Pair::new(OURS).await;
    let theirs = pair.they_ask().await;
    // New device (`OTHER`) confirms first; hold its `mac` so `done` can overtake it.
    let (mac_requests, signature) = theirs.confirm().await.unwrap();
    assert!(signature.is_none());
    // Old device (`OURS`) confirms and sends its `mac` to `home.from_us`. Wait without
    // calling `sync_once` so `OURS` sees neither `done` nor `mac` until we batch them.
    pair.answers(Answer::Match).await;
    let began = std::time::Instant::now();
    loop {
        pair.take_events();
        let mac_sent = pair
            .home
            .lock()
            .unwrap()
            .from_us
            .iter()
            .any(|ev| ev["type"] == "m.key.verification.mac");
        if mac_sent && pair.stage() == Some(&VerifyStage::Confirmed) {
            break;
        }
        assert!(
            began.elapsed() < Duration::from_secs(20),
            "OURS never confirmed and sent mac: {:?}",
            pair.stages
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Deliver `OURS`'s `mac` to `OTHER` so `OTHER` queues its `done`.
    let came: Vec<_> = pair.home.lock().unwrap().from_us.drain(..).collect();
    let mut changed = DeviceLists::new();
    changed.changed.push(me().to_owned());
    let changes = EncryptionSyncChanges {
        to_device_events: came
            .iter()
            .map(|event| Raw::from_json_string(event.to_string()).unwrap())
            .collect(),
        changed_devices: &changed,
        one_time_keys_counts: &serde_json::from_value(json!({ "signed_curve25519": 50 })).unwrap(),
        unused_fallback_keys: None,
        next_batch_token: None,
    };
    let settings = DecryptionSettings {
        sender_device_trust_requirement: TrustRequirement::Untrusted,
    };
    pair.other
        .receive_sync_changes(changes, &settings)
        .await
        .unwrap();
    // Queue `OTHER`'s `done` into `home.for_us`, then append `OTHER`'s held `mac` directly
    // behind it so a single sync delivers `[done, mac]` in that exact order.
    for request in pair.other.outgoing_requests().await.unwrap() {
        if let AnyOutgoingRequest::ToDeviceRequest(to_device) = request.request() {
            pair.sends(to_device).await;
        }
    }
    for request in mac_requests {
        pair.sends_this(request).await;
    }
    {
        let home = pair.home.lock().unwrap();
        let types: Vec<&str> = home
            .for_us
            .iter()
            .filter_map(|ev| ev["type"].as_str())
            .collect();
        let done_pos = types
            .iter()
            .position(|t| *t == "m.key.verification.done")
            .expect("done queued for ours");
        let mac_pos = types
            .iter()
            .position(|t| *t == "m.key.verification.mac")
            .expect("mac queued for ours");
        assert!(done_pos < mac_pos, "expected [done, mac], got {types:?}");
    }
    let nudges_before = pair.dummy_nudges();
    let uploads_before = pair
        .server
        .requests()
        .iter()
        .filter(|r| r.path.ends_with("/signatures/upload"))
        .count();

    // One sync delivers `[done, mac]` to `OURS`; `catch_up` finishes the comparison and
    // hurries the queued signature upload via `m.dummy`.
    pair.client
        .sync_once(SyncSettings::default())
        .await
        .unwrap();
    pair.until("done and hurry nudge sent", |pair| {
        pair.stage() == Some(&VerifyStage::Done) && pair.dummy_nudges() > nudges_before
    })
    .await;
    assert_eq!(pair.ended(), (THE_OTHER, "Done".to_owned()));
    let uploads_after = pair
        .server
        .requests()
        .iter()
        .filter(|r| r.path.ends_with("/signatures/upload"))
        .count();
    assert!(
        uploads_after > uploads_before,
        "verified device must upload its signature for the new device immediately"
    );
    let other_device = pair
        .client
        .encryption()
        .get_device(me(), OTHER.into())
        .await
        .unwrap()
        .unwrap();
    assert!(other_device.is_verified());
    pair.verifier.abandon().await;
}

/// When `done` overtakes `mac`, `Flow::catch_up` feeds `done` back to the SDK outside sync:
/// once that completes the comparison, it nudges `send_queued` (`m.dummy`) so the queued
/// signature upload (on the verified device) or secret requests (on the new one) leave right
/// away instead of waiting for the 30 s encryption sync poll. While `mac` has not arrived
/// yet, no-op `catch_up` ticks do not spam nudges.
#[tokio::test(flavor = "multi_thread")]
async fn a_done_that_overtakes_the_confirmation_hurries_what_was_queued() {
    for (owner, command, verifies) in [
        (OTHER, VerifyCmd::Request, THIS),
        (OURS, the_other(), THE_OTHER),
    ] {
        let mut pair = Pair::new(owner).await;
        let theirs = pair.we_ask(command).await;
        let ours = pair.client.encryption();
        let ours = ours
            .get_verification_request(me(), theirs.flow_id().as_str())
            .await
            .unwrap();
        let (confirmation, signature) = theirs.confirm().await.unwrap();
        assert!(signature.is_none());
        pair.answers(Answer::Match).await;
        pair.until("the word that it is done", |_| ours.is_done())
            .await;
        let nudges_before_mac = pair.dummy_nudges();
        // While `mac` is still on its way, `catch_up` ticks are no-ops and send no nudges.
        for _ in 0..20 {
            pair.round().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(pair.stage(), Some(&VerifyStage::Confirmed), "{owner}");
        assert_eq!(
            pair.dummy_nudges(),
            nudges_before_mac,
            "{owner}: no-op catch_up ticks must not spam m.dummy"
        );
        for request in confirmation {
            pair.sends_this(request).await;
        }
        pair.until("the end", |pair| {
            pair.stage().is_some_and(VerifyStage::is_final)
        })
        .await;
        assert_eq!(pair.ended(), (verifies, "Done".to_owned()));
        pair.until("catch_up hurried queued outgoing work", |pair| {
            pair.dummy_nudges() > nudges_before_mac
        })
        .await;
        pair.verifier.abandon().await;
    }
}

/// The other one said that they match, too, and went away before it had signed this one:
/// nobody else counts this device as verified, so it does not call itself that, until the
/// signature is there.
#[tokio::test(flavor = "multi_thread")]
async fn this_device_is_not_called_verified_before_the_other_one_has_signed_it() {
    let mut pair = Pair::new(OTHER).await;
    pair.home.lock().unwrap().held = Some(Vec::new());
    let sas = pair.we_ask(VerifyCmd::Request).await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Unsigned".to_owned()));
    let done = |update: &VerifyUpdate| update.stage == VerifyStage::Done;
    assert!(!pair.stages.iter().any(done), "{:?}", pair.stages);
    assert!(!pair.was_verified(), "{:?}", pair.status);
    pair.until("the other device uploads its signature into held", |pair| {
        !pair.home.lock().unwrap().held.as_ref().unwrap().is_empty()
    })
    .await;
    assert!(!pair.stages.iter().any(done), "{:?}", pair.stages);
    assert!(!pair.was_verified(), "{:?}", pair.status);
    pair.home.lock().unwrap().other_is_back();
    pair.until("the signature", |pair| pair.stages.iter().any(done))
        .await;
    assert_eq!(pair.ended(), (THIS, "Done".to_owned()));
    assert_eq!(pair.in_the_end().await, DeviceTrust::Verified);
    pair.verifier.abandon().await;
}

/// The account's identity is replaced while this device waits for that signature, and the new
/// one signs it: that is not the one that was confirmed here.
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_took_the_place_of_the_confirmed_one_does_not_verify_this_device() {
    for waits in [VerifyStage::Saving, VerifyStage::Unsigned] {
        let mut pair = Pair::new(OTHER).await;
        pair.home.lock().unwrap().held = Some(Vec::new());
        let sas = pair.we_ask(VerifyCmd::Request).await;
        pair.answers(Answer::Match).await;
        pair.they_confirm(&sas).await;
        pair.until("it waits", |pair| pair.stage() == Some(&waits))
            .await;
        // (This device sees both at once.)
        pair.home.lock().unwrap().down = true;
        makes_the_identity(&pair.third, &pair.home).await;
        pair.the_third_signs(OURS).await;
        pair.home.lock().unwrap().down = false;
        pair.until("the end", |pair| !pair.is_busy()).await;
        pair.take_events();
        assert_eq!(pair.ended(), (THIS, "Unconfirmed".to_owned()), "{waits:?}");
        assert_eq!(pair.in_the_end().await, DeviceTrust::Unverified);
        let done = |update: &VerifyUpdate| update.stage == VerifyStage::Done;
        assert!(!pair.stages.iter().any(done), "{:?}", pair.stages);
        assert!(!pair.was_verified(), "{:?}", pair.status);
        let own = pair.client.encryption().get_own_device().await;
        assert!(own.unwrap().unwrap().is_cross_signed_by_owner());
        pair.verifier.abandon().await;
    }
}

/// A device that nobody has signed yet is sent no signing keys: a request of another person is
/// for the devices that have them, while the signature is waited for and after that. It is
/// waited for so long, and no longer; then the status says that it came.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_waits_for_its_signature_expects_no_keys() {
    let refused = crate::verify::asked_without_keys(room_with().1.as_str());
    let mut pair = Pair::new(OTHER).await;
    pair.knows_them(them().await.published()).await;
    pair.home.lock().unwrap().held = Some(Vec::new());
    let sas = pair.we_ask(VerifyCmd::Request).await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Unsigned".to_owned()));
    assert_eq!(pair.is_asked_by_them("$first:localhost").await, refused);
    assert!(pair.is_busy());
    pair.until("it has waited long enough", |pair| !pair.is_busy())
        .await;
    assert_eq!(pair.is_asked_by_them("$second:localhost").await, refused);
    assert_eq!(pair.ended(), (THIS, "Unsigned".to_owned()));
    let told = pair.stages.len();
    pair.home.lock().unwrap().other_is_back();
    pair.until("the signature", |pair| pair.was_verified())
        .await;
    assert_eq!(pair.stages.len(), told, "{:?}", pair.stages);
    pair.verifier.abandon().await;
}

/// Nor does one whose request did not get out, while it takes that back.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_takes_its_request_back_expects_no_keys() {
    let refused = crate::verify::asked_without_keys(room_with().1.as_str());
    let mut pair = Pair::new(OTHER).await;
    pair.knows_them(them().await.published()).await;
    pair.knows_our_own().await;
    pair.home.lock().unwrap().refuses = [Reply::Status(500, "{}".to_owned()), Reply::Never].into();
    pair.verifier.handle(VerifyCmd::Request).await;
    pair.until("the end", |pair| {
        pair.stage().is_some_and(VerifyStage::is_final)
    })
    .await;
    assert_eq!(pair.is_asked_by_them("$asked:localhost").await, refused);
    assert!(pair.is_busy());
    assert_eq!(pair.ended(), (THIS, "Cancelled".to_owned()));
    // All of them were asked, not one in particular.
    assert!(pair.stages.iter().all(|update| !update.one_device));
    pair.verifier.abandon().await;
}

/// Both say at the same moment that the emoji match: the other one gets our confirmation while
/// its own is on the way, and the word that it is done overtakes that. Nobody has to verify
/// again for it, whichever of the two is the verified one.
#[tokio::test(flavor = "multi_thread")]
async fn a_done_that_overtakes_the_confirmation_of_another_device_still_verifies() {
    for (owner, command, verifies) in [
        (OTHER, VerifyCmd::Request, THIS),
        (OURS, the_other(), THE_OTHER),
    ] {
        let mut pair = Pair::new(owner).await;
        let theirs = pair.we_ask(command).await;
        let ours = pair.client.encryption();
        let ours = ours.get_verification_request(me(), theirs.flow_id().as_str());
        let ours = ours.await.unwrap();
        let (confirmation, signature) = theirs.confirm().await.unwrap();
        assert!(signature.is_none());
        pair.answers(Answer::Match).await;
        pair.until("the word that it is done", |_| ours.is_done())
            .await;
        // As long as the confirmation is on its way nobody is verified.
        for _ in 0..30 {
            pair.round().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(pair.stage(), Some(&VerifyStage::Confirmed), "{owner}");
        assert_eq!(pair.was_verified(), owner == OURS);
        for request in confirmation {
            pair.sends_this(request).await;
        }
        pair.until("the end", |pair| {
            pair.stage().is_some_and(VerifyStage::is_final)
        })
        .await;
        assert_eq!(pair.ended(), (verifies, "Done".to_owned()));
        assert_eq!(pair.in_the_end().await, DeviceTrust::Verified);
        let encryption = pair.client.encryption();
        let other = encryption.get_device(me(), OTHER.into()).await;
        assert!(other.unwrap().unwrap().is_verified());
        pair.verifier.abandon().await;
    }
}

/// A device asked for by itself is named from the first word on, and so is which of the two
/// gets verified.
#[tokio::test(flavor = "multi_thread")]
async fn asking_one_device_says_from_the_start_whom_it_verifies() {
    for (owner, verifies) in [(OTHER, THIS), (OURS, THE_OTHER)] {
        let mut pair = Pair::new(owner).await;
        pair.we_ask(the_other()).await;
        let first = pair.stages.first().unwrap();
        assert_eq!(first.stage, VerifyStage::Waiting);
        assert_eq!((first.own, first.this_device), (true, verifies), "{owner}");
        assert_eq!(first.peer, pair.stages.last().unwrap().peer);
        assert!(pair.stages.iter().all(|update| update.one_device));
        pair.verifier.abandon().await;
    }
}

/// The same when the other one asks.
#[tokio::test(flavor = "multi_thread")]
async fn a_verified_device_that_asks_verifies_this_one() {
    let mut pair = Pair::new(OTHER).await;
    let sas = pair.they_ask().await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Done".to_owned()));
    assert_eq!(pair.in_the_end().await, DeviceTrust::Verified);
    assert!(!pair.was_replaced(), "{:?}", pair.status);
    pair.verifier.abandon().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn this_verified_device_verifies_another() {
    let mut pair = Pair::new(OURS).await;
    let sas = pair.we_ask(the_other()).await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THE_OTHER, "Done".to_owned()));
    assert_eq!(pair.in_the_end().await, DeviceTrust::Verified);
    pair.verifier.abandon().await;
}

/// The other side begins the comparison, too, as ours does or together with its yes.
#[derive(Clone, Copy, Debug)]
enum Begins {
    AtTheSameTime,
    WithTheYes,
}

/// Of two beginnings the one of the smaller device id counts: the other one's, or ours.
#[tokio::test(flavor = "multi_thread")]
async fn two_devices_that_both_begin_compare() {
    for (other, begins) in [
        (OTHER, Begins::AtTheSameTime),
        (OTHER, Begins::WithTheYes),
        ("YONDER", Begins::AtTheSameTime),
        ("YONDER", Begins::WithTheYes),
    ] {
        let case = format!("{other} {begins:?}");
        let mut pair = Pair::with(other, other).await;
        let request = pair.is_accepted(other).await;
        if matches!(begins, Begins::AtTheSameTime) {
            // Only our device syncs, so the other one has not heard of its beginning.
            let began = std::time::Instant::now();
            while pair.beginnings() == 0 {
                assert!(began.elapsed() < Duration::from_secs(40), "{case}");
                pair.only_ours_syncs().await;
            }
        }
        let (sas, start) = request.start_sas().await.unwrap().unwrap();
        pair.sends_this(start).await;
        let sas = match begins {
            Begins::AtTheSameTime if other > OURS => {
                let begun = |sas: &Sas| {
                    matches!(
                        sas.state(),
                        matrix_sdk_base::crypto::SasState::Started { .. }
                    )
                };
                pair.until("ours counts", |pair| {
                    pair.their_sas().is_some_and(|sas| begun(&sas))
                })
                .await;
                let sas = pair.their_sas().unwrap();
                pair.sends_this(sas.accept().unwrap()).await;
                sas
            }
            Begins::AtTheSameTime | Begins::WithTheYes => sas,
        };
        let sas = pair.up_to_the_emoji(sas).await;
        // And no second time, once the other side has begun.
        let ours = pair.client.encryption();
        let ours = ours
            .get_verification_request(me(), request.flow_id().as_str())
            .await;
        super::begin(&ours.unwrap()).await.unwrap();
        let expected = usize::from(matches!(begins, Begins::AtTheSameTime));
        assert_eq!(pair.beginnings(), expected, "{case}");
        pair.both_confirm(&sas).await;
        assert_eq!(pair.ended(), (THIS, "Done".to_owned()), "{case}");
        assert!(pair.failed.is_empty(), "{case}: {:?}", pair.failed);
        pair.verifier.abandon().await;
    }
}

/// The user, or the other one, ends it in the moment between the yes and the beginning.
#[tokio::test(flavor = "multi_thread")]
async fn a_comparison_does_not_begin_after_the_end() {
    for ours in [true, false] {
        let mut pair = Pair::new(OTHER).await;
        let request = pair.is_accepted(OTHER).await;
        pair.until("the yes arrives", |pair| {
            pair.stage() == Some(&VerifyStage::Starting)
        })
        .await;
        if ours {
            pair.answers(Answer::Cancel).await;
        } else {
            pair.sends_this(request.cancel().unwrap()).await;
        }
        pair.until("the end", |pair| {
            matches!(pair.stage(), Some(VerifyStage::Cancelled { .. }))
        })
        .await;
        assert!(!pair.is_busy());
        pair.until("both know", |_| request.is_cancelled()).await;
        tokio::time::sleep(super::BEGIN_AFTER * 2).await;
        assert_eq!(pair.beginnings(), 0, "ours: {ours}");
        assert!(pair.failed.is_empty(), "{:?}", pair.failed);
        pair.verifier.abandon().await;
    }
}

/// The same with another person, in the chat with them: there the smaller user id counts.
#[tokio::test(flavor = "multi_thread")]
async fn two_people_who_both_begin_compare() {
    for (them, begins) in [
        (user_id!("@ann:localhost"), Begins::AtTheSameTime),
        (user_id!("@ann:localhost"), Begins::WithTheYes),
        (user_id!("@them:localhost"), Begins::AtTheSameTime),
        (user_id!("@them:localhost"), Begins::WithTheYes),
    ] {
        let case = format!("{them} {begins:?}");
        let theirs = person(them).await;
        let (client, handle, ours, _home, server) =
            known_to_the_server(&theirs, fake::joined(false, Vec::new())).await;
        // We ask, and they say yes.
        let (_request, asked) = ours.asks_for_real(&theirs).await;
        let (kind, yes) = theirs.accepts(&ours, &asked).await;
        let yes = event(them, &kind, "$yes:localhost", yes);
        let (tx, mut events) = crate::matrix::matrix_event_channel();
        let mut verifier = Verifier::start(&client, &handle, tx, Door::default());
        let request = client
            .encryption()
            .get_verification_request(them, FLOW)
            .await;
        verifier.launch(Some(request.unwrap()), Target::User(them.to_owned()));
        ours.gets(&yes).await;

        let mut their_beginning = None;
        if matches!(begins, Begins::WithTheYes) {
            ours.gets(&theirs.begins(&ours).await).await;
            their_beginning = Some(());
        }
        let (mut heard, mut stage) = (0, None);
        let compared = async {
            loop {
                let sent = sent_to_the_chat(&server);
                if their_beginning.is_none() && !sent.is_empty() {
                    ours.gets(&theirs.begins(&ours).await).await;
                    their_beginning = Some(());
                }
                for (kind, content) in &sent[heard..] {
                    theirs
                        .gets(&event(ours.user, kind, "$ours:localhost", content.clone()))
                        .await;
                    if let Some(agreed) = theirs.agrees(&ours).await {
                        ours.gets(&agreed).await;
                    }
                }
                heard = sent.len();
                for theirs in theirs.sends_what_waits().await.0 {
                    ours.gets(&theirs).await;
                }
                // What waits to be sent goes with a sync.
                let synced = client.sync_once(SyncSettings::default()).await;
                synced.unwrap();
                while let Ok(event) = events.try_recv() {
                    if let MatrixEvent::Verification(update) = event {
                        stage = Some(update.stage);
                    }
                }
                if matches!(stage, Some(VerifyStage::Compare { .. })) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let compared = tokio::time::timeout(Duration::from_secs(20), compared).await;
        let sent = sent_to_the_chat(&server);
        if compared.is_err() {
            let kinds: Vec<_> = sent.iter().map(|(kind, _)| kind).collect();
            panic!("no comparison: {case} {stage:?} {kinds:?}");
        }
        let beginnings = sent.iter().filter(|(kind, _)| kind.ends_with(".start"));
        let expected = usize::from(matches!(begins, Begins::AtTheSameTime));
        assert_eq!(beginnings.count(), expected, "{case}");
        verifier.abandon().await;
    }
}

/// What our side has sent to the chat so far: the kind and the content of each.
fn sent_to_the_chat(server: &fake::Server) -> Vec<(String, Value)> {
    let sent = server.requests().into_iter().filter_map(|request| {
        let (_, rest) = request.path.split_once("/send/")?;
        let kind = rest.split('/').next()?.to_owned();
        Some((kind, serde_json::from_str(&request.body).unwrap()))
    });
    sent.collect()
}

/// A request that could not be sent, or whose sending was not confirmed, is over at once, and
/// the next one is not taken for a second one at the same time.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_request_that_was_not_sent_the_next_one_counts() {
    for arrived in [false, true] {
        let mut pair = Pair::new(OTHER).await;
        {
            let mut home = pair.home.lock().unwrap();
            (home.down, home.loses_answers) = (!arrived, arrived);
        }
        pair.verifier.handle(VerifyCmd::Request).await;
        let over = async {
            while !pair.stage().is_some_and(VerifyStage::is_final) {
                tokio::time::sleep(Duration::from_millis(5)).await;
                pair.take_events();
            }
        };
        tokio::time::timeout(Duration::from_secs(30), over)
            .await
            .expect("it is never over");
        assert_eq!(pair.ended(), (THIS, "Cancelled".to_owned()));
        {
            let mut home = pair.home.lock().unwrap();
            (home.down, home.loses_answers) = (false, false);
        }
        let sas = pair.we_ask(VerifyCmd::Request).await;
        pair.both_confirm(&sas).await;
        assert_eq!(pair.ended(), (THIS, "Done".to_owned()), "{arrived}");
        pair.verifier.abandon().await;
    }
}

/// If a request arrived without its answer and the user asks again while `not_sent` is still
/// withdrawing the first request over a slow connection, the new flow waits for the cancel
/// to finish instead of aborting it and letting the other device see two requests at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_request_waits_for_the_cancelled_one_to_be_withdrawn() {
    let mut pair = Pair::new(OTHER).await;
    {
        let mut home = pair.home.lock().unwrap();
        home.loses_answers = true;
        home.cancel_late = true;
    }
    pair.verifier.handle(VerifyCmd::Request).await;
    let over = async {
        while !pair.stage().is_some_and(VerifyStage::is_final) {
            tokio::time::sleep(Duration::from_millis(5)).await;
            pair.take_events();
        }
    };
    tokio::time::timeout(Duration::from_secs(30), over)
        .await
        .expect("first request is never over");
    assert_eq!(pair.ended(), (THIS, "Cancelled".to_owned()));
    // Note flow #1's transaction id (it arrived on the server despite the lost 500 answer).
    let first_flow = pair
        .home
        .lock()
        .unwrap()
        .from_us
        .iter()
        .find(|ev| ev["type"] == "m.key.verification.request")
        .and_then(|ev| ev["content"]["transaction_id"].as_str())
        .expect("request #1 arrived at server")
        .to_owned();
    pair.home.lock().unwrap().loses_answers = false;

    // Ask again right away while `not_sent` is still sending the cancel for request #1.
    // The other device receives request #1 first, then cancel #1, then request #2 cleanly.
    pair.verifier.handle(VerifyCmd::Request).await;
    pair.until("request #2 arrives uncancelled at other", |pair| {
        pair.asked()
            .is_some_and(|r| r.flow_id().as_str() != first_flow)
    })
    .await;
    let request = pair.asked().unwrap();
    let ready = request
        .accept_with_methods(vec![VerificationMethod::SasV1])
        .unwrap();
    pair.sends_this(ready).await;
    pair.until("our device begins", |pair| pair.their_sas().is_some())
        .await;
    let sas = pair.their_sas().unwrap();
    pair.sends_this(sas.accept().unwrap()).await;
    let sas = pair.up_to_the_emoji(sas).await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Done".to_owned()));

    // The withdrawal of request #1 must have been sent before request #2 went out.
    let sent: Vec<String> = pair
        .server
        .requests()
        .into_iter()
        .filter_map(|r| {
            let (_, rest) = r.path.split_once("/sendToDevice/")?;
            Some(rest.split('/').next()?.to_owned())
        })
        .collect();
    let reqs: Vec<usize> = sent
        .iter()
        .enumerate()
        .filter_map(|(i, k)| (k == "m.key.verification.request").then_some(i))
        .collect();
    let cancel = sent
        .iter()
        .position(|k| k == "m.key.verification.cancel")
        .expect("cancel of failed request was sent");
    assert_eq!(reqs.len(), 2, "sent={sent:?}");
    assert!(
        reqs[0] < cancel && cancel < reqs[1],
        "expected request1 < cancel < request2, got {sent:?}"
    );
    pair.verifier.abandon().await;
}

/// Cancelling a second verification while it waits for the first one's withdrawal does not
/// abort that withdrawal: the first cancel still reaches the server, and a third request
/// right after waits for it too and succeeds.
#[tokio::test(flavor = "multi_thread")]
async fn cancelling_a_waiting_request_still_finishes_the_first_withdrawal() {
    let mut pair = Pair::new(OTHER).await;
    {
        let mut home = pair.home.lock().unwrap();
        home.loses_answers = true;
        home.cancel_late = true;
    }
    pair.verifier.handle(VerifyCmd::Request).await;
    let began = std::time::Instant::now();
    while !pair.stage().is_some_and(VerifyStage::is_final) {
        assert!(began.elapsed() < Duration::from_secs(20), "flow 1 hung");
        tokio::time::sleep(Duration::from_millis(5)).await;
        pair.take_events();
    }
    assert_eq!(pair.ended(), (THIS, "Cancelled".to_owned()));
    let first_flow = pair
        .home
        .lock()
        .unwrap()
        .from_us
        .iter()
        .find(|ev| ev["type"] == "m.key.verification.request")
        .and_then(|ev| ev["content"]["transaction_id"].as_str())
        .expect("request #1 arrived at server")
        .to_owned();
    pair.home.lock().unwrap().loses_answers = false;

    // Flow 2 begins waiting for flow 1's slow cancel, and the user cancels flow 2 immediately.
    pair.verifier.handle(VerifyCmd::Request).await;
    let began = std::time::Instant::now();
    while !pair
        .stages
        .last()
        .is_some_and(|u| u.flow == 2 && u.stage == VerifyStage::Waiting)
    {
        assert!(began.elapsed() < Duration::from_secs(20), "flow 2 waiting");
        tokio::time::sleep(Duration::from_millis(5)).await;
        pair.take_events();
    }
    pair.answers(Answer::Cancel).await;
    let began = std::time::Instant::now();
    while !pair
        .stages
        .last()
        .is_some_and(|u| u.flow == 2 && matches!(u.stage, VerifyStage::Cancelled { .. }))
    {
        assert!(began.elapsed() < Duration::from_secs(20), "flow 2 cancel");
        tokio::time::sleep(Duration::from_millis(5)).await;
        pair.take_events();
    }

    // Flow 3 starts right away: it must still wait for flow 1's cancel and succeed.
    pair.verifier.handle(VerifyCmd::Request).await;
    pair.until("request #3 arrives uncancelled at other", |pair| {
        pair.asked()
            .is_some_and(|r| r.flow_id().as_str() != first_flow)
    })
    .await;
    let request = pair.asked().unwrap();
    let ready = request
        .accept_with_methods(vec![VerificationMethod::SasV1])
        .unwrap();
    pair.sends_this(ready).await;
    pair.until("our device begins", |pair| pair.their_sas().is_some())
        .await;
    let sas = pair.their_sas().unwrap();
    pair.sends_this(sas.accept().unwrap()).await;
    let sas = pair.up_to_the_emoji(sas).await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Done".to_owned()));

    let sent: Vec<String> = pair
        .server
        .requests()
        .into_iter()
        .filter_map(|r| {
            let (_, rest) = r.path.split_once("/sendToDevice/")?;
            Some(rest.split('/').next()?.to_owned())
        })
        .collect();
    let reqs: Vec<usize> = sent
        .iter()
        .enumerate()
        .filter_map(|(i, k)| (k == "m.key.verification.request").then_some(i))
        .collect();
    let cancel = sent
        .iter()
        .position(|k| k == "m.key.verification.cancel")
        .expect("cancel of failed request #1 was sent");
    assert_eq!(reqs.len(), 2, "flow 2 should not have sent: sent={sent:?}");
    assert!(
        reqs[0] < cancel && cancel < reqs[1],
        "expected request1 < cancel < request3, got {sent:?}"
    );
    pair.verifier.abandon().await;
}

/// Both devices ask before they hear of each other: that ends both requests, and it was not the
/// user who did it.
#[tokio::test(flavor = "multi_thread")]
async fn two_requests_at_the_same_time_are_not_called_cancelled_by_the_user() {
    let ended = |pair: &Pair, reason: &str| {
        let reason = reason.to_owned();
        pair.stage() == Some(&VerifyStage::Cancelled { reason })
    };
    let mut pair = Pair::new(OTHER).await;
    pair.verifier.handle(VerifyCmd::Request).await;
    pair.other_asks().await;
    pair.until("the end", |pair| {
        pair.stage().is_some_and(VerifyStage::is_final)
    })
    .await;
    assert!(ended(&pair, TWO_AT_ONCE), "{:?}", pair.stages);

    // The button is the user's.
    pair.verifier.handle(VerifyCmd::Request).await;
    pair.until("the request is out", |pair| {
        pair.stage() == Some(&VerifyStage::Waiting) && pair.asked().is_some()
    })
    .await;
    pair.answers(Answer::Cancel).await;
    pair.until("the end", |pair| {
        pair.stage().is_some_and(VerifyStage::is_final)
    })
    .await;
    assert!(ended(&pair, "You cancelled the verification"));
    pair.verifier.abandon().await;
}

/// Two new devices compare emoji: neither knows the account's identity for sure.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_is_not_verified_does_not_verify_this_one() {
    let mut pair = Pair::new(THIRD).await;
    let sas = pair.they_ask().await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Unconfirmed".to_owned()));
    assert_eq!(pair.in_the_end().await, DeviceTrust::Unverified);
    assert!(!pair.was_replaced(), "{:?}", pair.status);
    pair.verifier.abandon().await;
}

/// The other one is signed, so it is asked, but never confirmed the identity itself.
#[tokio::test(flavor = "multi_thread")]
async fn nor_does_a_signed_device_that_has_not_confirmed_the_identity() {
    let mut pair = Pair::new(THIRD).await;
    pair.the_third_signs(OTHER).await;
    pair.round().await;
    let sas = pair.we_ask(VerifyCmd::Request).await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Unconfirmed".to_owned()));
    assert_eq!(pair.in_the_end().await, DeviceTrust::Unverified);
    assert!(!pair.was_replaced(), "{:?}", pair.status);
    pair.verifier.abandon().await;
}

/// The identity was made anew, and the other device does not know that yet.
#[tokio::test(flavor = "multi_thread")]
async fn nor_does_one_that_knows_an_earlier_identity() {
    let mut pair = Pair::new(OTHER).await;
    pair.behind = true;
    makes_the_identity(&pair.third, &pair.home).await;
    pair.round().await;
    let sas = pair.they_ask().await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Unconfirmed".to_owned()));
    assert_eq!(pair.in_the_end().await, DeviceTrust::Unverified);
    assert!(!pair.was_replaced(), "{:?}", pair.status);
    pair.verifier.abandon().await;
}

/// A signature by an identity that was not confirmed here says nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_signature_alone_does_not_make_this_device_verified() {
    let mut pair = Pair::new(THIRD).await;
    pair.the_third_signs(OURS).await;
    assert_eq!(pair.in_the_end().await, DeviceTrust::Unverified);
    let own = pair.client.encryption().get_own_device().await;
    assert!(own.unwrap().unwrap().is_cross_signed_by_owner());
    assert!(!pair.was_verified(), "{:?}", pair.status);
    assert!(!pair.was_replaced(), "{:?}", pair.status);
    pair.verifier.abandon().await;
}

/// The other device goes away while the emoji are compared: nothing is left to trust.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_is_gone_at_the_end_is_not_verified() {
    let mut pair = Pair::new(OURS).await;
    let sas = pair.we_ask(the_other()).await;
    pair.home.lock().unwrap().devices.remove(OTHER);
    pair.round().await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THE_OTHER, "Unconfirmed".to_owned()));
    pair.verifier.abandon().await;
}

/// The account's identity is replaced, by another device: this one says so, and that it is
/// not verified, until it is verified again.
#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_identity_is_said_until_this_device_is_verified_again() {
    let mut pair = Pair::new(OURS).await;
    assert_eq!(pair.in_the_end().await, DeviceTrust::Verified);
    assert!(!pair.was_replaced(), "{:?}", pair.status);
    makes_the_identity(&pair.other, &pair.home).await;
    pair.until("the news", |pair| {
        pair.status.last().is_some_and(|status| status.replaced)
    })
    .await;
    let status = *pair.status.last().unwrap();
    assert_eq!(status.device, DeviceTrust::Unverified);
    assert_eq!(status.identity, Identity::Present);
    let sas = pair.we_ask(VerifyCmd::Request).await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Done".to_owned()));
    assert_eq!(pair.in_the_end().await, DeviceTrust::Verified);
    assert!(!pair.status.last().unwrap().replaced);
    pair.verifier.abandon().await;
}

/// While it is replaced, the app is not told to ask for the recovery key, which this device
/// does lack: the key the user has may be the one of the identity before.
#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_identity_is_no_reason_to_ask_for_the_recovery_key() {
    let mut pair = Pair::new(OURS).await;
    assert_eq!(pair.in_the_end().await, DeviceTrust::Verified);
    {
        let kept = SecretStorageKey::new();
        let mut home = pair.home.lock().unwrap();
        let default = json!({ "key": kept.key_id() });
        home.data
            .insert("m.secret_storage.default_key".to_owned(), default);
        let about = serde_json::to_value(kept.event_content()).unwrap();
        home.data.insert(kept.event_type().to_string(), about);
    }
    makes_the_identity(&pair.other, &pair.home).await;
    pair.until("the news", |pair| {
        pair.status
            .last()
            .is_some_and(|status| status.replaced && status.recovery == RecoveryStatus::NeedsKey)
    })
    .await;
    assert_eq!(recovery_to_ask(&pair.client).await, RecoveryStatus::Unknown);
    // Known for sure again, and the keys still not here: now the key is what helps.
    let own = pair.client.encryption().get_user_identity(me()).await;
    own.unwrap().unwrap().verify().await.unwrap();
    pair.until_own(true).await;
    assert_eq!(
        recovery_to_ask(&pair.client).await,
        RecoveryStatus::NeedsKey
    );
    pair.verifier.abandon().await;
}

/// The room with the other person is the open one.
fn watch() -> IdentityCmd {
    IdentityCmd::Watch(Some(IdentityWatch {
        id: 1,
        room_id: room().to_string(),
    }))
}

/// Someone we had verified is not verified any more once our own identity is replaced. That
/// is not said to be a change of theirs, until theirs changes, too.
#[tokio::test(flavor = "multi_thread")]
async fn people_are_told_apart_from_our_own_replaced_identity() {
    let mut pair = Pair::new(OURS).await;
    let identity = pair.knows_them(them().await.published()).await;
    let client = pair.client.clone();
    let status = || lookup_verify_status(&client, room_with().1);
    identity.verify().await.unwrap();
    assert!(pair.they_are_looked_up().await.is_verified());
    assert_eq!(status().await, UserVerifyStatus::Verified);

    let (tx, mut warnings) = crate::matrix::matrix_event_channel();
    let mut people = Identities::new(pair.client.clone(), tx);
    people.handle(watch());
    pair.warned(&mut warnings, None).await;

    makes_the_identity(&pair.third, &pair.home).await;
    pair.until_own(false).await;
    assert_eq!(status().await, UserVerifyStatus::Lapsed);
    // The room is open all the time.
    pair.warned(&mut warnings, Some(Warning::Lapsed)).await;
    // To withdraw it would be for good, and says nothing about them.
    let refused = pair
        .decides(&mut people, &mut warnings, Warning::Lapsed)
        .await;
    assert_eq!(refused, Err(OWN_REPLACED.to_owned()));
    assert_eq!(status().await, UserVerifyStatus::Lapsed);

    // This device knows the new one for sure: it has not signed them yet.
    let own = pair.client.encryption().get_user_identity(me()).await;
    own.unwrap().unwrap().verify().await.unwrap();
    pair.until_own(true).await;
    assert_eq!(status().await, UserVerifyStatus::Lapsed);
    while let Ok(event) = warnings.try_recv() {
        if let MatrixEvent::Identity(IdentityEvent::Changed { people, .. }) = event {
            assert!(
                people
                    .iter()
                    .all(|person| person.warning == Warning::Lapsed)
            );
        }
    }

    // Now they have another identity themselves.
    pair.home.lock().unwrap().them = them().await.published();
    pair.they_are_looked_up().await;
    assert_eq!(status().await, UserVerifyStatus::Violation);
    pair.warned(&mut warnings, Some(Warning::VerifiedChanged))
        .await;
    // Whoever was told before that only the verification lapsed is told this first.
    let refused = pair
        .decides(&mut people, &mut warnings, Warning::Lapsed)
        .await;
    assert!(refused.is_err());
    assert_eq!(status().await, UserVerifyStatus::Violation);
    let withdrawn = pair
        .decides(&mut people, &mut warnings, Warning::VerifiedChanged)
        .await;
    assert_eq!(withdrawn, Ok(()));
    pair.warned(&mut warnings, None).await;
    people.stop();
    pair.verifier.abandon().await;
}

/// Their identity changes twice, before the user decides about the first change: the decision
/// does not count for the second, which is told of its own. As well when it is asked for from
/// their details.
#[tokio::test(flavor = "multi_thread")]
async fn a_decision_counts_only_for_the_identity_it_was_about() {
    for verified in [false, true] {
        let mut pair = Pair::new(OURS).await;
        let identity = pair.knows_them(them().await.published()).await;
        let mut warning = Warning::Changed;
        let mut status = UserVerifyStatus::Changed;
        if verified {
            identity.verify().await.unwrap();
            assert!(pair.they_are_looked_up().await.is_verified());
            (warning, status) = (Warning::VerifiedChanged, UserVerifyStatus::Violation);
        }
        let (tx, mut warnings) = crate::matrix::matrix_event_channel();
        let mut people = Identities::new(pair.client.clone(), tx);
        people.handle(watch());
        pair.warned(&mut warnings, None).await;
        let user = room_with().1;
        let mut told = Vec::new();
        for _ in 0..2 {
            pair.home.lock().unwrap().them = them().await.published();
            pair.they_are_looked_up().await;
            let now = people::lookup_verify_status(&pair.client, &Door::default(), user).await;
            assert_eq!(now.0, status);
            // The list says so, too, of the same identity.
            while pair.told != now.1 {
                pair.warned(&mut warnings, Some(warning)).await;
            }
            told.push(now.1.expect("their key"));
        }
        assert_ne!(told[0], told[1]);
        pair.told = Some(told[0]);
        let refused = pair.decides(&mut people, &mut warnings, warning).await;
        assert!(refused.unwrap_err().contains("changed again"));
        let now = people::lookup_verify_status(&pair.client, &Door::default(), user).await;
        assert_eq!(now, (status, Some(told[1])), "the warning stays");
        pair.told = Some(told[1]);
        let decided = pair.decides(&mut people, &mut warnings, warning).await;
        assert_eq!(decided, Ok(()));
        pair.warned(&mut warnings, None).await;
        // It is done already: said once more, there is nothing to refuse.
        if verified {
            pair.told = Some(told[0]);
            let again = pair.decides(&mut people, &mut warnings, warning).await;
            assert_eq!(again, Ok(()));
        }
        people.stop();
        pair.verifier.abandon().await;
    }
}

/// A device that is not verified does not ask other people, nor invite them to a chat for it.
/// And what else a verification of them needs.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_verified_device_with_the_keys_verifies_other_people() {
    let mut pair = Pair::new(OTHER).await;
    pair.knows_them(them().await.published()).await;
    let user = room_with().1;
    let missing = no_signature(&pair.client, user, true).await;
    assert_eq!(missing, Some(NoSignature::ThisDevice));
    let ask = VerifyCmd::RequestUser {
        user_id: user.to_string(),
    };
    pair.verifier.handle(ask).await;
    pair.until("the answer", |pair| {
        pair.stage().is_some_and(VerifyStage::is_final)
    })
    .await;
    let refused = VerifyStage::Cancelled {
        reason: THIS_DEVICE_FIRST.to_owned(),
    };
    assert_eq!(pair.stage(), Some(&refused));
    for request in pair.server.requests() {
        for to_them in ["/createRoom", "/invite", "/send/"] {
            assert!(!request.path.contains(to_them), "{}", request.path);
        }
    }
    // The device knows the identity for sure now, but was not given the keys.
    let own = pair.client.encryption().get_user_identity(me()).await;
    own.unwrap().unwrap().verify().await.unwrap();
    pair.until_own(true).await;
    let missing = no_signature(&pair.client, user, true).await;
    assert_eq!(missing, Some(NoSignature::Keys));
    pair.verifier.abandon().await;

    // With them, it takes somebody who has an identity.
    let mut pair = Pair::new(OURS).await;
    let missing = no_signature(&pair.client, user, true).await;
    assert_eq!(missing, Some(NoSignature::Theirs));
    pair.knows_them(them().await.published()).await;
    assert_eq!(no_signature(&pair.client, user, true).await, None);
    // And whose device vouches for it.
    let missing = no_signature(&pair.client, user, false).await;
    assert_eq!(missing, Some(NoSignature::TheirDevice));
    for why in [
        NoSignature::ThisDevice,
        NoSignature::Keys,
        NoSignature::Theirs,
        NoSignature::TheirDevice,
    ] {
        assert!(why.reason("Bob").starts_with("You both confirmed, but "));
    }
    pair.verifier.abandon().await;
}

/// Not every app keeps the account's main key in its recovery. Then the recovery key opens the
/// messages and brings the other keys, and this device still does not know the account's
/// identity for sure: that is told apart, for the user to be told.
#[tokio::test(flavor = "multi_thread")]
async fn a_recovery_key_without_the_main_key_does_not_verify_this_device() {
    for with_main_key in [false, true] {
        let pair = Pair::new(OTHER).await;
        let keys = pair.other.export_cross_signing_keys().await.unwrap();
        let mut keys = keys.expect("the other device has the keys");
        let kept = SecretStorageKey::new();
        {
            let mut home = pair.home.lock().unwrap();
            let secrets = [
                (
                    SecretName::CrossSigningMasterKey,
                    keys.master_key.take().filter(|_| with_main_key),
                ),
                (
                    SecretName::CrossSigningSelfSigningKey,
                    keys.self_signing_key.take(),
                ),
                (
                    SecretName::CrossSigningUserSigningKey,
                    keys.user_signing_key.take(),
                ),
            ];
            for (name, secret) in secrets {
                let Some(secret) = secret else {
                    continue;
                };
                let locked = kept.encrypt(secret.clone().into_bytes(), &name);
                let locked = json!({ "encrypted": { kept.key_id(): locked } });
                home.data.insert(name.to_string(), locked);
            }
            let default = json!({ "key": kept.key_id() });
            home.data
                .insert("m.secret_storage.default_key".to_owned(), default);
            let about = serde_json::to_value(kept.event_content()).unwrap();
            home.data.insert(kept.event_type().to_string(), about);
        }
        let keys = pair.client.encryption();
        keys.recovery().recover(&kept.to_base58()).await.unwrap();
        let status = keys.cross_signing_status().await.unwrap();
        assert!(status.has_self_signing && status.has_user_signing);
        let expected = if with_main_key {
            Recovered::All
        } else {
            Recovered::NotTheMainKey
        };
        assert_eq!(
            recovery::recovered(&pair.client, &Door::default()).await,
            expected
        );
        let now = security(
            &pair.client,
            &Door::default(),
            me(),
            &mut IdentityChecks::default(),
        )
        .await;
        assert_eq!(now.device == DeviceTrust::Verified, with_main_key);
        pair.verifier.abandon().await;
    }
}

/// A recovery key that does not do is answered with what is wrong with it, in the few words its
/// window has room for on a narrow screen.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_wrong_with_a_recovery_key_is_said_in_plain_words() {
    let pair = Pair::new(OTHER).await;
    let kept = SecretStorageKey::new();
    let keys = pair.other.export_cross_signing_keys().await.unwrap();
    let main = keys.unwrap().master_key.take().unwrap();
    let name = SecretName::CrossSigningMasterKey;
    let locked = kept.encrypt(main.into_bytes(), &name);
    let unlock = async |typed: &str| {
        let said = recovery::unlock(&pair.client, &recovery::RecoveryKey::typed(typed)).await;
        said.unwrap_err()
    };
    assert_eq!(
        unlock(&kept.to_base58()).await,
        "Your account has no recovery set up."
    );
    {
        let mut home = pair.home.lock().unwrap();
        let default = json!({ "key": kept.key_id() });
        home.data
            .insert("m.secret_storage.default_key".to_owned(), default);
        let about = serde_json::to_value(kept.event_content()).unwrap();
        home.data.insert(kept.event_type().to_string(), about);
        let locked = json!({ "encrypted": { kept.key_id(): locked } });
        home.data.insert(name.to_string(), locked);
    }
    let right = kept.to_base58();
    let mut mistyped = right.clone();
    let last = mistyped.pop().unwrap();
    mistyped.push(if last == 'a' { 'b' } else { 'a' });
    for no_key in ["EsTc 1234", "correct horse battery staple", "", &mistyped] {
        assert_eq!(unlock(no_key).await, recovery::NOT_A_KEY, "{no_key}");
    }
    let another = SecretStorageKey::new().to_base58();
    assert_eq!(unlock(&another).await, recovery::WRONG_KEY);
    // The account has another identity by now, and its recovery still keeps the old one.
    makes_the_identity(&pair.third, &pair.home).await;
    assert_eq!(unlock(&right).await, recovery::KEY_OF_OLD_IDENTITY);
    pair.home.lock().unwrap().down = true;
    assert_eq!(
        unlock(&right).await,
        "Could not unlock your history: the server has a problem; try again later"
    );
    for said in [
        recovery::NOT_A_KEY,
        recovery::WRONG_KEY,
        recovery::KEY_OF_OLD_IDENTITY,
    ] {
        assert!(crate::text::wrap_at_spaces(said, 30).len() <= 3, "{said}");
    }
    pair.verifier.abandon().await;
}

/// What was looked at once the other person was verified, before anything changed again.
#[derive(Debug, Clone, Copy)]
enum Looked {
    TheirDetails,
    /// The room was open as they were verified.
    RoomMeanwhile,
    /// It was opened after that.
    RoomLater,
}

/// This device saw them with the identity `first`, and then with another one, which was
/// verified, and looked at as `looked` says.
async fn verified_with_another_identity(
    looked: Looked,
) -> (Pair, Identities, MatrixEventRx, Value) {
    let mut pair = Pair::new(OURS).await;
    let (tx, mut warnings) = crate::matrix::matrix_event_channel();
    let mut people = Identities::new(pair.client.clone(), tx);
    let first = them().await.published();
    pair.knows_them(first.clone()).await;
    pair.home.lock().unwrap().them = them().await.published();
    let identity = pair.they_are_looked_up().await;
    if matches!(looked, Looked::RoomMeanwhile) {
        people.handle(watch());
        pair.warned(&mut warnings, Some(Warning::Changed)).await;
    }
    identity.verify().await.unwrap();
    assert!(pair.they_are_looked_up().await.is_verified());
    match looked {
        Looked::TheirDetails => {
            let status = lookup_verify_status(&pair.client, room_with().1).await;
            assert_eq!(status, UserVerifyStatus::Verified);
        }
        Looked::RoomMeanwhile => pair.warned(&mut warnings, None).await,
        Looked::RoomLater => {
            people.handle(watch());
            pair.warned(&mut warnings, None).await;
        }
    }
    pair.until_kept().await;
    (pair, people, warnings, first)
}

const LOOKS: [Looked; 3] = [
    Looked::TheirDetails,
    Looked::RoomMeanwhile,
    Looked::RoomLater,
];

/// What was verified is what a change is measured by, not what this device saw first: they are
/// back at that one, and it is a change.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_back_at_an_identity_from_before_the_verification_has_changed_it() {
    for looked in LOOKS {
        let (mut pair, mut people, mut warnings, first) =
            verified_with_another_identity(looked).await;
        pair.home.lock().unwrap().them = first;
        assert!(!pair.they_are_looked_up().await.is_verified());
        let status = lookup_verify_status(&pair.client, room_with().1).await;
        assert_eq!(status, UserVerifyStatus::Violation, "{looked:?}");
        people.handle(watch());
        pair.warned(&mut warnings, Some(Warning::VerifiedChanged))
            .await;
        people.stop();
        pair.verifier.abandon().await;
    }
}

/// Their identity is written as it was read, by the SDK, to be kept. If another one came from the
/// server in between, that one is gone from the store then, and comes back.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_is_written_over_while_an_identity_is_kept_comes_back() {
    let (mut pair, mut people, mut warnings, _) =
        verified_with_another_identity(Looked::RoomLater).await;
    let user = room_with().1;
    let read = seen(&pair.client, user).await.unwrap();
    pair.home.lock().unwrap().them = them().await.published();
    assert!(!pair.they_are_looked_up().await.is_verified());
    pair.warned(&mut warnings, Some(Warning::VerifiedChanged))
        .await;
    read.pin_current_master_key().await.unwrap();

    let began = std::time::Instant::now();
    while lookup_verify_status(&pair.client, user).await != UserVerifyStatus::Violation {
        assert!(began.elapsed() < Duration::from_secs(20), "it is lost");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    pair.warned(&mut warnings, Some(Warning::VerifiedChanged))
        .await;
    people.stop();
    pair.verifier.abandon().await;
}

/// And nothing is said of a change of theirs when only our own identity is replaced.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_verified_after_a_change_of_theirs_has_not_changed_with_our_own_identity() {
    for looked in LOOKS {
        let (mut pair, mut people, mut warnings, _) = verified_with_another_identity(looked).await;
        makes_the_identity(&pair.third, &pair.home).await;
        pair.until_own(false).await;
        let status = lookup_verify_status(&pair.client, room_with().1).await;
        assert_eq!(status, UserVerifyStatus::Lapsed, "{looked:?}");
        people.handle(watch());
        pair.warned(&mut warnings, Some(Warning::Lapsed)).await;
        people.stop();
        pair.verifier.abandon().await;
    }
}

/// `theirs` and our verified device, up to the emoji, with a server that has the keys of
/// both, after this device saw them with the keys `before`.
async fn meets_at_the_server(
    theirs: Side,
    before: Option<Side>,
) -> (Two, Arc<Mutex<Home>>, fake::Server) {
    let chat = fake::joined(false, vec![encryption()]);
    let (client, handle, ours, home, server) =
        known_to_the_server(before.as_ref().unwrap_or(&theirs), chat).await;
    if let Some(before) = before {
        ours.meets(&before).await;
        home.lock().unwrap().them = theirs.published();
    }
    let two = up_to_the_emoji_with((client, handle, ours), theirs).await;
    (two, home, server)
}

/// Our verified device, which is in the `chat` with them, and a server that has the keys of
/// both.
async fn known_to_the_server(
    theirs: &Side,
    chat: Value,
) -> (Client, CryptoHandle, Side, Arc<Mutex<Home>>, fake::Server) {
    let home = Arc::new(Mutex::new(Home::default()));
    let server = serving(&home).await;
    let (client, handle, ours) = ours_at(&server.url).await;
    {
        let mut home = home.lock().unwrap();
        let mut keys = ours.known_to_the_account();
        home.devices = serde_json::from_value(keys["device_keys"][me().as_str()].take()).unwrap();
        for kind in ["master_keys", "self_signing_keys", "user_signing_keys"] {
            home.identity
                .insert(kind.to_owned(), keys[kind][me().as_str()].take());
        }
        home.them = theirs.published();
        home.chat = Some(chat);
    }
    let joined = client.sync_once(SyncSettings::default()).await;
    joined.unwrap();
    (client, handle, ours, home, server)
}

/// How a verification of the other person ends here once both have said that the emoji match.
async fn ends_with_them(two: &Two) -> VerifyStage {
    let them = two.theirs.user;
    let encryption = two.client.encryption();
    let request = encryption.get_verification_request(them, FLOW).await;
    let (tx, mut events) = crate::matrix::matrix_event_channel();
    let mut verifier = Verifier::start(&two.client, &two.handle, tx, Door::default());
    verifier.launch(
        Some(request.expect("the request")),
        Target::User(them.to_owned()),
    );
    let their_mac = two.their_done_comes_first().await;
    two.ours.gets(&their_mac).await;
    let end = async {
        loop {
            // What waits to be sent goes with a sync.
            let synced = two.client.sync_once(SyncSettings::default()).await;
            synced.unwrap();
            while let Ok(event) = events.try_recv() {
                if let MatrixEvent::Verification(update) = event
                    && update.stage.is_final()
                {
                    return update.stage;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let end = tokio::time::timeout(Duration::from_secs(40), end).await;
    verifier.abandon().await;
    end.expect("no end")
}

/// The comparison itself settles what they are compared with from then on.
#[tokio::test(flavor = "multi_thread")]
async fn the_identity_that_was_compared_is_the_one_a_change_is_measured_by() {
    let before = them_on("EARLIER").await;
    let first = before.published();
    let (two, home, _server) = meets_at_the_server(them().await, Some(before)).await;
    assert_eq!(ends_with_them(&two).await, VerifyStage::Done);
    home.lock().unwrap().them = first;
    let them = two.theirs.user;
    let back = crate::matrix::direct::identity_now(&two.client, them)
        .await
        .unwrap()
        .unwrap();
    assert!(!back.is_verified());
    assert_eq!(
        lookup_verify_status(&two.client, them).await,
        UserVerifyStatus::Violation
    );
}

/// Their device does not know their identity for sure, so it says nothing about it: what is in
/// the way is over there, and verifying again changes nothing before that.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_on_a_device_that_is_not_verified_itself_is_not_verified_by_it() {
    let theirs = Side::unverified_them().await;
    let (two, _home, _server) = meets_at_the_server(theirs, None).await;
    let VerifyStage::Cancelled { reason } = ends_with_them(&two).await else {
        panic!("not said to have verified nobody");
    };
    assert_eq!(
        reason,
        "You both confirmed, but the device @them:localhost used is not verified itself, so \
         they do not count as verified. Once they have verified it, verify each other again."
    );
}

/// A folder that goes with the test.
struct Folder(std::path::PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = crate::matrix::test_folder(&format!("test-{name}"));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A round of a loop does not open its stores where those of the round before may still be
/// closing.
#[test]
fn a_folder_is_never_the_one_of_the_round_before() {
    let before = Folder::new("round").0.clone();
    assert_ne!(Folder::new("round").0, before);
}

/// A client whose stores are in `dir`: the next one there goes on with what this one had.
/// `known`: the server knows the device itself already, before anything is set up.
async fn kept_in(dir: &std::path::Path, server: &str, known: bool) -> Client {
    let client = Client::builder()
        .homeserver_url(server)
        .sqlite_store(dir, None)
        .request_config(matrix_sdk::config::RequestConfig::new().disable_retry())
        .build()
        .await
        .unwrap();
    client
        .restore_session(session(me(), device_id!("OURS")))
        .await
        .unwrap();
    if known {
        client.sync_once(SyncSettings::default()).await.unwrap();
    }
    client
}

/// How this device stands as it starts, the account's keys just fetched.
async fn stands(client: &Client) -> (Identity, DeviceTrust, bool) {
    crate::matrix::direct::identity_now(client, me())
        .await
        .unwrap();
    says(client, &mut IdentityChecks::default()).await
}

/// What is said of it now.
async fn says(client: &Client, checks: &mut IdentityChecks) -> (Identity, DeviceTrust, bool) {
    let now = security(client, &Door::default(), me(), checks).await;
    (now.identity, now.device, now.replaced)
}

/// Sets encryption up here, from the one place or the other: whether it stopped for the
/// password.
async fn sets_up(client: &Client, with_recovery: bool, password: Option<&str>) -> bool {
    if with_recovery {
        let password = password.map(|password| password.to_owned().into());
        let outcome = recovery::set_up(client, password).await;
        matches!(outcome, RecoveryOutcome::NeedsPassword { .. })
    } else {
        let password = password.map(|password| password.to_owned().into());
        let outcome = set_up_cross_signing(client, password).await;
        matches!(outcome, SetUpOutcome::NeedsPassword { .. })
    }
}

/// The same, for what the user is shown: what it wants, or nothing if it is done.
async fn wants(client: &Client, with_recovery: bool, password: Option<&str>) -> Option<Wants> {
    let password = password.map(|password| password.to_owned().into());
    if with_recovery {
        match recovery::set_up(client, password).await {
            // (What comes after the identity, this server does not have.)
            RecoveryOutcome::Done { .. } | RecoveryOutcome::Failed(_) => None,
            RecoveryOutcome::NeedsPassword { .. } => Some(Wants::Password),
            RecoveryOutcome::Web { url } => Some(Wants::Approval(url)),
            other => panic!("{other:?}"),
        }
    } else {
        match set_up_cross_signing(client, password).await {
            SetUpOutcome::Done => None,
            SetUpOutcome::NeedsPassword { .. } => Some(Wants::Password),
            SetUpOutcome::Web { url } => Some(Wants::Approval(url)),
            SetUpOutcome::Failed(why) => panic!("{why}"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Wants {
    Password,
    Approval(Option<String>),
}

/// A client signed in by the browser, at an account service.
async fn by_the_browser(dir: &std::path::Path, server: &str) -> Client {
    let client = Client::builder()
        .homeserver_url(server)
        .sqlite_store(dir, None)
        .request_config(matrix_sdk::config::RequestConfig::new().disable_retry())
        .build()
        .await
        .unwrap();
    let AuthSession::Matrix(MatrixSession { meta, tokens }) = session(me(), device_id!("OURS"))
    else {
        panic!("another kind of session");
    };
    let session = OAuthSession {
        client_id: ClientId::new("rat".to_owned()),
        user: UserSession { meta, tokens },
    };
    client.restore_session(session).await.unwrap();
    client
}

/// The password of an account that logged in at its account service is for that service alone:
/// it is not asked for, whatever the server offers, nor sent.
#[tokio::test(flavor = "multi_thread")]
async fn an_account_of_an_account_service_is_never_asked_for_its_password() {
    for with_recovery in [false, true] {
        let home = Arc::new(Mutex::new(Home::default()));
        home.lock().unwrap().wants_password = true;
        let server = serving(&home).await;
        let dir = Folder::new("by-the-browser");
        let client = by_the_browser(&dir.0, &server.url).await;
        for password in [None, Some(PASSWORD)] {
            let now = wants(&client, with_recovery, password).await;
            assert_eq!(now, Some(Wants::Approval(None)), "{with_recovery}");
        }
        for request in server.requests() {
            assert!(!request.body.contains(PASSWORD), "{}", request.path);
        }
        // One that logged in with a password is.
        let dir = Folder::new("with-a-password");
        let client = kept_in(&dir.0, &server.url, true).await;
        let now = wants(&client, with_recovery, None).await;
        assert_eq!(now, Some(Wants::Password), "{with_recovery}");
        assert_eq!(wants(&client, with_recovery, Some(PASSWORD)).await, None);
        assert!(!home.lock().unwrap().identity.is_empty());
    }
}

/// The server takes an approval on the account's web page and nothing else: the user is shown
/// that page, or that there is none, and not asked for a password that cannot do it. Once it is
/// approved, it goes on from there.
#[tokio::test(flavor = "multi_thread")]
async fn where_only_an_approval_counts_no_password_is_asked_for() {
    const PAGE: &str = "https://account.example.org/approve";
    let long = format!("{PAGE}?{}", "x".repeat(3000));
    let named = |url: &str| {
        json!({
            "flows": [{ "stages": ["m.oauth"] }],
            "params": { "m.oauth": { "url": url } },
            "session": "uia-session",
        })
    };
    let single_sign_on = json!({
        "flows": [{ "stages": ["m.login.sso"] }],
        "params": {},
        "session": "uia-session",
    });
    let cases = [
        (named(PAGE), Some(PAGE.to_owned())),
        (named("file:///etc/passwd"), None),
        (named(&long), None),
        (single_sign_on, None),
    ];
    for (ways, page) in cases {
        for with_recovery in [false, true] {
            let home = Arc::new(Mutex::new(Home::default()));
            home.lock().unwrap().wants_approval = Some(ways.clone());
            let server = serving(&home).await;
            let dir = Folder::new("approval");
            let client = kept_in(&dir.0, &server.url, true).await;
            for _ in 0..2 {
                let now = wants(&client, with_recovery, None).await;
                assert_eq!(now, Some(Wants::Approval(page.clone())));
            }
            home.lock().unwrap().wants_approval = None;
            assert_eq!(wants(&client, with_recovery, None).await, None);
            let (identity, ..) = stands(&client).await;
            assert_eq!(identity, Identity::Present);
        }
    }
}

/// What a server names that takes an approval on `page`, or on a page it does not say.
fn approval_at(page: Option<&str>) -> Value {
    let params = match page {
        Some(page) => json!({ "m.oauth": { "url": page } }),
        None => json!({}),
    };
    json!({ "flows": [{ "stages": ["m.oauth"] }], "params": params })
}

/// A client that logged in at the account service, or one with a password.
async fn logged_in(by_service: bool, dir: &std::path::Path, server: &str) -> Client {
    if by_service {
        by_the_browser(dir, server).await
    } else {
        kept_in(dir, server, true).await
    }
}

/// How the uploads of an identity were let through or not: the kind of each, and that they are
/// all of the same identity.
fn kinds(server: &fake::Server) -> Vec<Option<String>> {
    let sent = uploads(server);
    for upload in &sent {
        assert_eq!(upload["master_key"], sent[0]["master_key"]);
    }
    let kind = |upload: &Value| upload["auth"]["type"].as_str().map(str::to_owned);
    sent.iter().map(kind).collect()
}

/// An approval counts for the server when the upload says that there is one. So that is tried
/// whenever the server offers it: before the user approved anything it changes nothing, and
/// after that the identity gets out. The password is not sent, even if there is one.
#[tokio::test(flavor = "multi_thread")]
async fn an_approved_identity_is_uploaded_with_its_approval() {
    const PAGE: &str = "https://account.example.org/approve";
    let round = || [None, Some("m.oauth".to_owned())];
    for (with_recovery, by_service) in [(false, false), (false, true), (true, false), (true, true)]
    {
        let which = format!("with recovery: {with_recovery}, by the browser: {by_service}");
        let home = Arc::new(Mutex::new(Home::default()));
        home.lock().unwrap().wants_approval = Some(approval_at(Some(PAGE)));
        let server = serving(&home).await;
        let dir = Folder::new("with-its-approval");
        let client = logged_in(by_service, &dir.0, &server.url).await;
        for password in [None, Some(PASSWORD)] {
            let now = wants(&client, with_recovery, password).await;
            assert_eq!(now, Some(Wants::Approval(Some(PAGE.to_owned()))), "{which}");
            let not_there = (Identity::Missing, DeviceTrust::Unverified, false);
            assert_eq!(stands(&client).await, not_there, "{which}");
        }
        assert_eq!(kinds(&server), [round(), round()].concat(), "{which}");

        home.lock().unwrap().approved = true;
        let now = wants(&client, with_recovery, Some(PASSWORD)).await;
        assert_eq!(now, None, "{which}");
        assert_eq!(
            kinds(&server),
            [round(), round(), round()].concat(),
            "{which}"
        );
        assert!(!home.lock().unwrap().approved, "{which}");
        let verified = (Identity::Present, DeviceTrust::Verified, false);
        assert_eq!(stands(&client).await, verified, "{which}");
        let mark = client.state_store().get_custom_value(UNPUBLISHED).await;
        assert_eq!(mark.unwrap(), None, "{which}");
        for request in server.requests() {
            assert!(
                !request.body.contains(PASSWORD),
                "{which}: {}",
                request.path
            );
        }
    }
}

/// A server that does not offer to take an approval is not told of one: what it said stands.
#[tokio::test(flavor = "multi_thread")]
async fn no_approval_is_claimed_where_the_server_offers_none() {
    let password = "m.login.password".to_owned();
    let ways = [
        // (The last: whether the password is the way for a login that has one.)
        (json!([{ "stages": ["m.login.password"] }]), true),
        (json!([{ "stages": ["m.login.sso"] }]), false),
        (json!([]), false),
        // The approval alone does not do it.
        (
            json!([{ "stages": ["m.oauth", "m.login.email.identity"] }]),
            false,
        ),
    ];
    for (flows, takes_password) in ways {
        for with_recovery in [false, true] {
            for by_service in [false, true] {
                let which = format!("{flows}, {with_recovery}, {by_service}");
                let home = Arc::new(Mutex::new(Home::default()));
                home.lock().unwrap().wants_approval = Some(json!({ "flows": flows }));
                let server = serving(&home).await;
                let dir = Folder::new("offers-none");
                let client = logged_in(by_service, &dir.0, &server.url).await;
                let now = wants(&client, with_recovery, None).await;
                let asks = takes_password && !by_service;
                let wanted = if asks {
                    Wants::Password
                } else {
                    Wants::Approval(None)
                };
                assert_eq!(now, Some(wanted), "{which}");
                assert_eq!(kinds(&server), [None], "{which}");
                // With the password as well, where that is the way.
                let _ = wants(&client, with_recovery, Some(PASSWORD)).await;
                let with_it = [None, None, Some(password.clone())];
                let sent = if asks { &with_it[..] } else { &with_it[..2] };
                assert_eq!(kinds(&server), sent, "{which}");
            }
        }
    }
}

/// A server that takes the one or the other: whoever logged in with a password is asked for
/// that, and whoever logged in at the account service approves it there.
#[tokio::test(flavor = "multi_thread")]
async fn where_both_count_the_login_says_which() {
    let both = json!({
        "flows": [{ "stages": ["m.login.password"] }, { "stages": ["m.oauth"] }],
        "params": {},
    });
    let (password, approval) = ("m.login.password".to_owned(), "m.oauth".to_owned());
    for with_recovery in [false, true] {
        for by_service in [false, true] {
            let home = Arc::new(Mutex::new(Home::default()));
            home.lock().unwrap().wants_approval = Some(both.clone());
            let server = serving(&home).await;
            let dir = Folder::new("the-one-or-the-other");
            let client = logged_in(by_service, &dir.0, &server.url).await;
            let now = wants(&client, with_recovery, None).await;
            let again = wants(&client, with_recovery, Some(PASSWORD)).await;
            // (This server knows no right password.)
            if by_service {
                assert_eq!(now, Some(Wants::Approval(None)));
                assert_eq!(again, Some(Wants::Approval(None)));
                let sent = [None, Some(approval.clone()), None, Some(approval.clone())];
                assert_eq!(kinds(&server), sent);
            } else {
                assert_eq!(now, Some(Wants::Password));
                assert_eq!(again, Some(Wants::Password));
                assert_eq!(kinds(&server), [None, None, Some(password.clone())]);
            }
        }
    }
}

/// The identity was approved, and then something else went wrong: that is said, and no page
/// is shown. Whether it got out is not known until the server is asked the next time, which
/// goes on with the same identity.
#[tokio::test(flavor = "multi_thread")]
async fn an_error_after_the_approval_is_not_taken_for_a_refusal() {
    let approval = || Some("m.oauth".to_owned());
    for trip in [Trip::Before, Trip::After] {
        for with_recovery in [false, true] {
            let which = format!("{trip:?}, with recovery: {with_recovery}");
            let home = Arc::new(Mutex::new(Home::default()));
            {
                let mut home = home.lock().unwrap();
                home.wants_approval = Some(approval_at(None));
                (home.approved, home.trips) = (true, Some(trip));
            }
            let server = serving(&home).await;
            let dir = Folder::new("after-the-approval");
            let client = by_the_browser(&dir.0, &server.url).await;
            let failed = if with_recovery {
                matches!(
                    recovery::set_up(&client, None).await,
                    RecoveryOutcome::Failed(_)
                )
            } else {
                matches!(
                    set_up_cross_signing(&client, None).await,
                    SetUpOutcome::Failed(_)
                )
            };
            assert!(failed, "{which}");
            assert_eq!(kinds(&server), [None, approval()], "{which}");
            let mark = client.state_store().get_custom_value(UNPUBLISHED).await;
            assert!(mark.unwrap().is_some(), "{which}");

            assert_eq!(wants(&client, with_recovery, None).await, None, "{which}");
            let sent = match trip {
                Trip::Before => vec![None, approval(), None, approval()],
                // The server has it: found out by asking.
                Trip::After => vec![None, approval()],
            };
            assert_eq!(kinds(&server), sent, "{which}");
            let mark = client.state_store().get_custom_value(UNPUBLISHED).await;
            assert_eq!(mark.unwrap(), None, "{which}");
            let (identity, _, replaced) = stands(&client).await;
            assert_eq!((identity, replaced), (Identity::Present, false), "{which}");
        }
    }
}

/// An identity was made here, and the server did not take it; then another app made the
/// account's. That one replaces nothing: no device ever had the first. This also holds when
/// matrix-rat was closed in between.
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_never_got_out_was_not_replaced() {
    for (with_recovery, known) in [(false, true), (true, true), (false, false)] {
        let home = Arc::new(Mutex::new(Home::default()));
        home.lock().unwrap().wants_password = true;
        let server = serving(&home).await;
        let dir = Folder::new("never-out");
        let client = kept_in(&dir.0, &server.url, known).await;
        assert!(sets_up(&client, with_recovery, None).await);
        // Asked again, it is not said to be done.
        assert!(sets_up(&client, with_recovery, None).await);
        let not_there = (Identity::Missing, DeviceTrust::Unverified, false);
        assert_eq!(stands(&client).await, not_there, "device known: {known}");
        drop(client);

        let other = OlmMachine::new(me(), device_id!("OTHER")).await;
        makes_the_identity(&other, &home).await;
        let client = kept_in(&dir.0, &server.url, true).await;
        let not_verified = (Identity::Present, DeviceTrust::Unverified, false);
        assert_eq!(stands(&client).await, not_verified);
        assert_eq!(stands(&client).await, not_verified);

        // That is once: the one there is now is verified, and then replaced.
        let own = client.encryption().get_user_identity(me()).await;
        own.unwrap().unwrap().verify().await.unwrap();
        let third = OlmMachine::new(me(), device_id!("THIRD")).await;
        makes_the_identity(&third, &home).await;
        let (_, _, replaced) = stands(&client).await;
        assert!(replaced, "with recovery: {with_recovery}");
    }
}

/// The server took it in the end: from then on it is the account's, and its replacement is one.
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_got_out_with_the_password_counts() {
    for with_recovery in [false, true] {
        let home = Arc::new(Mutex::new(Home::default()));
        home.lock().unwrap().wants_password = true;
        let server = serving(&home).await;
        let dir = Folder::new("out-after-all");
        let client = kept_in(&dir.0, &server.url, true).await;
        assert!(sets_up(&client, with_recovery, None).await);
        assert!(!sets_up(&client, with_recovery, Some(PASSWORD)).await);
        drop(client);

        let other = OlmMachine::new(me(), device_id!("OTHER")).await;
        makes_the_identity(&other, &home).await;
        let client = kept_in(&dir.0, &server.url, true).await;
        let (_, _, replaced) = stands(&client).await;
        assert!(replaced, "with recovery: {with_recovery}");
    }
}

/// The state is asked for as matrix-rat starts, before a sync has brought anything: what the
/// server has is told apart by its key then, not by there being one.
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_of_another_app_is_not_taken_for_the_one_made_here() {
    for with_recovery in [false, true] {
        let home = Arc::new(Mutex::new(Home::default()));
        home.lock().unwrap().wants_password = true;
        let server = serving(&home).await;
        let dir = Folder::new("another-one");
        // Its keys go up with the signature of the identity then, and come back so: only that
        // the identity did not get out says that it is not verified.
        let client = kept_in(&dir.0, &server.url, false).await;
        assert!(sets_up(&client, with_recovery, None).await);
        let not_there = (Identity::Missing, DeviceTrust::Unverified, false);
        assert_eq!(stands(&client).await, not_there);
        let device = client.encryption().get_own_device().await.unwrap();
        assert!(device.unwrap().is_cross_signed_by_owner());
        drop(client);

        let other = OlmMachine::new(me(), device_id!("OTHER")).await;
        makes_the_identity(&other, &home).await;
        let client = kept_in(&dir.0, &server.url, false).await;
        let mut checks = IdentityChecks::default();
        let not_verified = (Identity::Present, DeviceTrust::Unverified, false);
        assert_eq!(says(&client, &mut checks).await, not_verified, "at first");
        client.sync_once(SyncSettings::default()).await.unwrap();
        assert_eq!(says(&client, &mut checks).await, not_verified, "synced");
    }
}

/// The server took the identity, and matrix-rat ended before that was noted: it is known by its
/// key at the next start.
#[tokio::test(flavor = "multi_thread")]
async fn the_identity_made_here_is_known_by_its_key() {
    let home = Arc::new(Mutex::new(Home::default()));
    let server = serving(&home).await;
    let dir = Folder::new("known-by-its-key");
    let client = kept_in(&dir.0, &server.url, true).await;
    assert!(!sets_up(&client, false, None).await);
    let store = client.state_store();
    store.set_custom_value(UNPUBLISHED, vec![1]).await.unwrap();
    drop(client);

    let client = kept_in(&dir.0, &server.url, false).await;
    let verified = (Identity::Present, DeviceTrust::Verified, false);
    let mut checks = IdentityChecks::default();
    assert_eq!(says(&client, &mut checks).await, verified);
    let mark = client.state_store().get_custom_value(UNPUBLISHED).await;
    assert_eq!(mark.unwrap(), None);
}

/// What the user hears of `client` while `home` is down at first, until `there`.
async fn hears(
    client: Client,
    home: &Mutex<Home>,
    there: impl Fn(&Security) -> bool,
) -> Vec<Security> {
    home.lock().unwrap().down = true;
    let (tx, mut events) = crate::matrix::matrix_event_channel();
    let watching = tokio::spawn(watch_security(
        client,
        Door::default(),
        tx,
        Arc::default(),
        Arc::default(),
        crate::matrix::own_keys::Found::new(Arc::default(), Arc::default()),
    ));
    let mut said: Vec<Security> = Vec::new();
    let end = async {
        while !said.last().is_some_and(&there) {
            if let Some(MatrixEvent::Security(now)) = events.recv().await {
                said.push(now);
                // (What wakes it at the start anyway is over by then.)
                tokio::time::sleep(Duration::from_millis(500)).await;
                home.lock().unwrap().down = false;
            }
        }
    };
    let end = tokio::time::timeout(Duration::from_secs(20), end).await;
    watching.abort();
    assert!(end.is_ok(), "{said:?}");
    said
}

/// The server cannot be asked at the start whether it has the identity: nothing is said of this
/// device until it can.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_is_not_called_verified_before_the_server_could_be_asked() {
    let home = Arc::new(Mutex::new(Home::default()));
    let server = serving(&home).await;
    let dir = Folder::new("asked-later");
    let client = kept_in(&dir.0, &server.url, true).await;
    assert!(!sets_up(&client, false, None).await);
    let store = client.state_store();
    store.set_custom_value(UNPUBLISHED, vec![1]).await.unwrap();
    let said = hears(client, &home, |now| now.device == DeviceTrust::Verified).await;
    let mut said: Vec<_> = said.iter().map(|now| (now.device, now.identity)).collect();
    said.dedup();
    let unknown = (DeviceTrust::Unknown, Identity::Unknown);
    assert_eq!(said, [unknown, (DeviceTrust::Verified, Identity::Present)]);
}

/// The same where nothing is known of an identity: it is asked for again, too.
#[tokio::test(flavor = "multi_thread")]
async fn whether_there_is_an_identity_is_asked_until_the_server_answers() {
    let home = Arc::new(Mutex::new(Home::default()));
    let other = OlmMachine::new(me(), device_id!("OTHER")).await;
    makes_the_identity(&other, &home).await;
    let server = serving(&home).await;
    let dir = Folder::new("asked-until");
    let client = kept_in(&dir.0, &server.url, false).await;
    let said = hears(client, &home, |now| now.identity != Identity::Unknown).await;
    assert_eq!(said.first().unwrap().identity, Identity::Unknown);
    assert_eq!(said.last().unwrap().identity, Identity::Present);
}

/// Another app made the account's identity while ours waited for the password: it stays the
/// account's, and it is said that there is one.
#[tokio::test(flavor = "multi_thread")]
async fn setting_up_goes_not_over_what_another_app_made() {
    for with_recovery in [false, true] {
        let home = Arc::new(Mutex::new(Home::default()));
        home.lock().unwrap().wants_password = true;
        let server = serving(&home).await;
        let dir = Folder::new("not-over-another");
        let client = kept_in(&dir.0, &server.url, true).await;
        assert!(sets_up(&client, with_recovery, None).await);
        let other = OlmMachine::new(me(), device_id!("OTHER")).await;
        makes_the_identity(&other, &home).await;
        let theirs = home.lock().unwrap().identity["master_keys"]["keys"].clone();
        let password = || Some(PASSWORD.to_owned().into());
        let said = if with_recovery {
            match recovery::set_up(&client, password()).await {
                RecoveryOutcome::Failed(said) => said,
                other => panic!("{other:?}"),
            }
        } else {
            match set_up_cross_signing(&client, password()).await {
                SetUpOutcome::Failed(said) => said,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(said, SET_UP_ELSEWHERE);
        {
            let home = home.lock().unwrap();
            assert_eq!(home.identity["master_keys"]["keys"], theirs);
            assert!(home.data.is_empty(), "nothing of ours is kept there");
        }
        let (identity, _, replaced) = stands(&client).await;
        assert_eq!((identity, replaced), (Identity::Present, false));
    }
}

/// How often `server` was asked for what `path` ends with.
fn asked(server: &fake::Server, path: &str) -> usize {
    let requests = server.requests();
    let same = requests
        .iter()
        .filter(|request| request.path.ends_with(path));
    same.count()
}

/// While the server does not say what it has, nothing is uploaded: another app may have made
/// the account's identity.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_set_up_while_the_server_does_not_say_what_it_has() {
    for (with_recovery, password) in [
        (false, None),
        (false, Some(PASSWORD)),
        (true, None),
        (true, Some(PASSWORD)),
    ] {
        let home = Arc::new(Mutex::new(Home::default()));
        home.lock().unwrap().wants_password = true;
        let server = serving(&home).await;
        let dir = Folder::new("not-asked");
        let client = kept_in(&dir.0, &server.url, true).await;
        assert!(sets_up(&client, with_recovery, None).await);
        let other = OlmMachine::new(me(), device_id!("OTHER")).await;
        makes_the_identity(&other, &home).await;
        let theirs = home.lock().unwrap().identity["master_keys"]["keys"].clone();
        home.lock().unwrap().keeps_quiet = true;
        let before = asked(&server, "/keys/device_signing/upload");
        let password = password.map(|password| password.to_owned().into());
        let failed = if with_recovery {
            let outcome = recovery::set_up(&client, password).await;
            matches!(outcome, RecoveryOutcome::Failed(_))
        } else {
            let outcome = set_up_cross_signing(&client, password).await;
            matches!(outcome, SetUpOutcome::Failed(_))
        };
        assert!(failed, "with recovery: {with_recovery}");
        assert_eq!(asked(&server, "/keys/device_signing/upload"), before);
        let there = home.lock().unwrap().identity["master_keys"]["keys"].clone();
        assert_eq!(there, theirs);
    }
}

/// The identity made here got out, and the answer was lost: with the password it is not
/// uploaded once more.
#[tokio::test(flavor = "multi_thread")]
async fn what_got_out_is_not_uploaded_again() {
    let home = Arc::new(Mutex::new(Home::default()));
    let server = serving(&home).await;
    let dir = Folder::new("not-again");
    let client = kept_in(&dir.0, &server.url, true).await;
    assert!(!sets_up(&client, false, None).await);
    for marked in [true, false] {
        if marked {
            let store = client.state_store();
            store.set_custom_value(UNPUBLISHED, vec![1]).await.unwrap();
        }
        let before = asked(&server, "/keys/device_signing/upload");
        let password = Some(PASSWORD.to_owned().into());
        let outcome = set_up_cross_signing(&client, password).await;
        assert!(matches!(outcome, SetUpOutcome::Done), "{outcome:?}");
        assert_eq!(asked(&server, "/keys/device_signing/upload"), before);
        let mark = client.state_store().get_custom_value(UNPUBLISHED).await;
        assert_eq!(mark.unwrap(), None);
    }
}

/// While the password was awaited, another app made the account's identity, and a sync brought
/// it: ours is forgotten by then, and the password still does not put one over it.
#[tokio::test(flavor = "multi_thread")]
async fn the_password_comes_after_another_app_was_noticed() {
    for with_recovery in [false, true] {
        let home = Arc::new(Mutex::new(Home::default()));
        home.lock().unwrap().wants_password = true;
        let server = serving(&home).await;
        let dir = Folder::new("noticed");
        let client = kept_in(&dir.0, &server.url, true).await;
        assert!(sets_up(&client, with_recovery, None).await);
        let other = OlmMachine::new(me(), device_id!("OTHER")).await;
        makes_the_identity(&other, &home).await;
        let theirs = home.lock().unwrap().identity["master_keys"]["keys"].clone();
        let not_verified = (Identity::Present, DeviceTrust::Unverified, false);
        assert_eq!(stands(&client).await, not_verified);
        let mark = client.state_store().get_custom_value(UNPUBLISHED).await;
        assert_eq!(mark.unwrap(), None);

        let password = Some(PASSWORD.to_owned().into());
        let said = if with_recovery {
            match recovery::set_up(&client, password).await {
                RecoveryOutcome::Failed(said) => said,
                other => panic!("{other:?}"),
            }
        } else {
            match set_up_cross_signing(&client, password).await {
                SetUpOutcome::Failed(said) => said,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(said, SET_UP_ELSEWHERE);
        let there = home.lock().unwrap().identity["master_keys"]["keys"].clone();
        assert_eq!(there, theirs);
    }
}

/// The first time on a new account, nothing is asked before the upload that could fail.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_time_is_not_asked_about() {
    let home = Arc::new(Mutex::new(Home::default()));
    let server = serving(&home).await;
    let dir = Folder::new("first-time");
    let client = kept_in(&dir.0, &server.url, true).await;
    let before = server.requests().len();
    assert!(!sets_up(&client, false, None).await);
    let requests = server.requests().split_off(before);
    let upload = requests
        .iter()
        .position(|request| request.path.ends_with("/keys/device_signing/upload"))
        .expect("the upload");
    let queries = |request: &&fake::Request| request.path.ends_with("/keys/query");
    // The SDK's own look at who there is.
    assert_eq!(requests[..upload].iter().filter(queries).count(), 1);
}

/// What the server has of the identity made here is asked once for one status, and that answer
/// is what both the device and the identity go by.
#[tokio::test(flavor = "multi_thread")]
async fn one_answer_says_how_the_device_and_the_identity_stand() {
    use DeviceTrust as D;
    use Identity as I;
    // Whether the server knew the device before counts for whether it is signed.
    for known in [false, true] {
        let home = Arc::new(Mutex::new(Home::default()));
        home.lock().unwrap().wants_password = true;
        let server = serving(&home).await;
        let dir = Folder::new("one-answer");
        let client = kept_in(&dir.0, &server.url, known).await;
        assert!(sets_up(&client, false, None).await);
        // (The device comes back as it is there.)
        stands(&client).await;

        let once = async |checks: &mut IdentityChecks| {
            let before = asked(&server, "/keys/query");
            let now = security(&client, &Door::default(), me(), checks).await;
            let asked = asked(&server, "/keys/query") - before;
            (now, asked)
        };
        home.lock().unwrap().down = true;
        let mut checks = IdentityChecks::default();
        let (now, times) = once(&mut checks).await;
        let device = if known { D::Unverified } else { D::Unknown };
        assert_eq!((now.device, now.identity), (device, I::Unknown));
        assert_eq!(times, 1, "not answered; device known: {known}");
        home.lock().unwrap().down = false;
        let (now, times) = once(&mut checks).await;
        assert_eq!((now.device, now.identity), (D::Unverified, I::Missing));
        assert_eq!(times, 1, "none there; device known: {known}");

        // Another app's: what this device holds signs nothing for that one.
        let other = OlmMachine::new(me(), device_id!("OTHER")).await;
        makes_the_identity(&other, &home).await;
        let (now, times) = once(&mut checks).await;
        assert_eq!((now.device, now.identity), (D::Unverified, I::Present));
        assert!(!now.signing_keys && !now.master_key && !now.replaced);
        assert_eq!(times, 2, "it is fetched, too; device known: {known}");
        let (again, times) = once(&mut checks).await;
        assert_eq!((again.device, again.identity), (now.device, now.identity));
        assert!(!again.signing_keys && !again.replaced);
        assert_eq!(times, 0, "that is settled; device known: {known}");
    }
}

/// No identity was made at all, since the server could not be asked first: then there is none
/// that waits to get out.
#[tokio::test(flavor = "multi_thread")]
async fn an_attempt_that_made_nothing_leaves_no_note() {
    let home = Arc::new(Mutex::new(Home::default()));
    let server = serving(&home).await;
    let dir = Folder::new("made-nothing");
    let client = kept_in(&dir.0, &server.url, true).await;
    home.lock().unwrap().down = true;
    let outcome = set_up_cross_signing(&client, None).await;
    assert!(matches!(outcome, SetUpOutcome::Failed(_)), "{outcome:?}");
    let made = client.encryption().get_user_identity(me()).await.unwrap();
    assert!(made.is_none());
    let mark = client.state_store().get_custom_value(UNPUBLISHED).await;
    assert_eq!(mark.unwrap(), None);
}

/// Opening a room looks at each of its members once, and again when our own identity is another
/// one: but at nobody while this device does not know that one for sure.
#[tokio::test(flavor = "multi_thread")]
async fn the_members_of_a_room_are_looked_at_once() {
    let mut pair = Pair::new(OTHER).await;
    pair.knows_them(them().await.published()).await;
    let chat = pair.client.get_room(room_with().0).unwrap();
    let (tx, mut warnings) = crate::matrix::matrix_event_channel();
    let mut people = Identities::new(pair.client.clone(), tx);
    assert_eq!(people.still_to_look_at(&chat).await, 0, "not verified");
    pair.knows_our_own().await;
    // Its signature of our own identity goes to the server and comes back from there: later
    // than this device looks at anybody, everybody would count anew once more.
    let began = std::time::Instant::now();
    while !people.own_is_signed_by(&chat, "OURS").await {
        assert!(began.elapsed() < Duration::from_secs(20), "not signed");
        pair.round().await;
    }
    let everybody = people.still_to_look_at(&chat).await;
    assert!(everybody > 0);

    people.handle(watch());
    pair.warned(&mut warnings, None).await;
    pair.looks_at(&people, 0).await;
    people.handle(IdentityCmd::Watch(None));
    for _ in 0..5 {
        pair.round().await;
        assert_eq!(people.still_to_look_at(&chat).await, 0, "once is enough");
    }

    // Our own is replaced while no room is open.
    makes_the_identity(&pair.third, &pair.home).await;
    pair.until_own(false).await;
    assert_eq!(
        people.still_to_look_at(&chat).await,
        0,
        "not verified again"
    );
    pair.knows_our_own().await;
    pair.looks_at(&people, everybody).await;
    people.stop();
    pair.verifier.abandon().await;
}

/// Our own identity is another one for a while, and then the one from before again. Somebody
/// changed theirs meanwhile, and another device of ours had verified the new one, too: that is
/// what counts from then on. So when our own is replaced once more, theirs is not said to have
/// changed. `open`: a room with them is, all the time.
async fn changes_while_our_own_identity_is_another(open: bool) {
    let mut pair = Pair::new(OTHER).await;
    let first = pair.the_other_signs(them().await.published()).await;
    let second = pair.the_other_signs(them().await.published()).await;
    pair.behind = true;
    pair.knows_them(first).await;
    pair.knows_our_own().await;
    assert!(pair.they_are_looked_up().await.is_verified());
    let (tx, mut warnings) = crate::matrix::matrix_event_channel();
    let mut people = Identities::new(pair.client.clone(), tx);
    people.handle(watch());
    pair.warned(&mut warnings, None).await;
    pair.looks_at(&people, 0).await;
    if !open {
        people.handle(IdentityCmd::Watch(None));
    }

    let ours = pair.home.lock().unwrap().identity.clone();
    makes_the_identity(&pair.third, &pair.home).await;
    let another = pair.home.lock().unwrap().identity.clone();
    pair.until_own(false).await;
    pair.until("nobody counts as looked at", |_| people.looked_at() == 0)
        .await;
    pair.home.lock().unwrap().them = second;
    assert!(!pair.they_are_looked_up().await.is_verified());
    if open {
        pair.warned(&mut warnings, Some(Warning::VerifiedChanged))
            .await;
    }

    pair.home.lock().unwrap().identity = ours;
    crate::matrix::direct::identity_now(&pair.client, me())
        .await
        .unwrap();
    pair.knows_our_own().await;
    assert!(pair.they_are_looked_up().await.is_verified());
    if !open {
        people.handle(watch());
    }
    pair.warned(&mut warnings, None).await;
    pair.until_kept().await;

    pair.home.lock().unwrap().identity = another;
    pair.until_own(false).await;
    pair.warned(&mut warnings, Some(Warning::Lapsed)).await;
    people.stop();
    pair.verifier.abandon().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_who_changed_while_our_own_was_another_is_looked_at_again_in_an_open_room() {
    changes_while_our_own_identity_is_another(true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_who_changed_while_our_own_was_another_is_looked_at_again_when_a_room_opens() {
    changes_while_our_own_identity_is_another(false).await;
}

/// Our own identity is known for sure and becomes another one, over and over, while the chat with
/// the other person is watched; `meanwhile` comes before each time. Nothing may wait for good for
/// what the watch has begun and does not go on with, neither the sync nor the watch itself.
async fn goes_on_while_our_own_changes(mut pair: Pair, meanwhile: impl Fn(&Pair)) {
    pair.knows_them(them().await.published()).await;
    let (tx, mut warnings) = crate::matrix::matrix_event_channel();
    let mut people = Identities::new(pair.client.clone(), tx);
    people.handle(watch());
    pair.warned(&mut warnings, None).await;
    let goes_on = async {
        for _ in 0..3 {
            meanwhile(&pair);
            pair.knows_our_own().await;
            meanwhile(&pair);
            makes_the_identity(&pair.third, &pair.home).await;
            pair.until_own(false).await;
        }
        // And the list is still kept.
        pair.home.lock().unwrap().them = them().await.published();
        pair.they_are_looked_up().await;
        pair.warned(&mut warnings, Some(Warning::Changed)).await;
    };
    let went_on = tokio::time::timeout(Duration::from_secs(60), goes_on).await;
    assert!(went_on.is_ok(), "all of them wait");
    people.stop();
    pair.verifier.abandon().await;
}

/// A store has one connection to read.
#[tokio::test(flavor = "multi_thread")]
async fn a_watched_room_keeps_no_connection_that_the_others_wait_for() {
    let dir = Folder::new("one-connection");
    let pair = Pair::on_one_connection(&dir.0, OTHER).await;
    goes_on_while_our_own_changes(pair, |_| {}).await;
}

/// The SDK asks for the members of the room, once for all who want them, and the answer takes a
/// moment. In that time more people come than any channel between the SDK and the watch holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_watched_room_waits_for_no_list_of_members_that_it_asked_for_itself() {
    let pair = Pair::new(OTHER).await;
    pair.home.lock().unwrap().members_late = true;
    let chat = |pair: &Pair| {
        let chat = pair.client.get_room(room_with().0).unwrap();
        chat.mark_members_missing();
        let crowd = (0..100).map(|n| {
            let user = format!("@crowd{n}:localhost");
            let mut joined = fake::state("m.room.member", &user, json!({ "membership": "join" }));
            joined["sender"] = json!(user);
            joined
        });
        pair.home.lock().unwrap().chat = Some(fake::joined(false, crowd.collect()));
    };
    goes_on_while_our_own_changes(pair, chat).await;
}

/// They are verified while no room is watched, after they were looked at in one: what was
/// verified counts all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_verified_while_no_room_is_watched_is_known_by_that_identity() {
    let mut pair = Pair::new(OURS).await;
    let (tx, mut warnings) = crate::matrix::matrix_event_channel();
    let mut people = Identities::new(pair.client.clone(), tx);
    let first = them().await.published();
    pair.knows_them(first.clone()).await;
    pair.home.lock().unwrap().them = them().await.published();
    let identity = pair.they_are_looked_up().await;
    people.handle(watch());
    pair.warned(&mut warnings, Some(Warning::Changed)).await;
    people.handle(IdentityCmd::Watch(None));
    identity.verify().await.unwrap();
    assert!(pair.they_are_looked_up().await.is_verified());
    for _ in 0..5 {
        pair.round().await;
    }
    people.handle(watch());
    pair.warned(&mut warnings, None).await;
    // And the identity that comes after it is noticed, with the graver words.
    pair.home.lock().unwrap().them = first;
    assert!(!pair.they_are_looked_up().await.is_verified());
    pair.warned(&mut warnings, Some(Warning::VerifiedChanged))
        .await;
    people.stop();
    pair.verifier.abandon().await;
}
