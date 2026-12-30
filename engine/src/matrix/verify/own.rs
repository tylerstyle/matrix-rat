//! Tests of verifications between two devices of one account, with a small server in between that
//! keeps the account's keys. Ours is a client as this app builds it, with the
//! [`Verifier`]; the other device is moved by hand. And what becomes of the people the
//! account had verified when its identity is replaced.
//!
//! | File | Tests |
//! |---|---|
//! | `asking.rs` | from the question to the emoji: who asks, who begins, what is taken back |
//! | `verified.rs` | what counts as verified at the end, and what does not |
//! | `secrets.rs` | the account's keys, which a verified device asks the other one for |
//! | `others.rs` | other people, whose identity changes, or who were verified with our old one |
//! | `recovery_key.rs` | what the recovery key brings, and what is said of a wrong one |
//! | `setting_up.rs` | making the account's identity, with a password or an approval |
//!
//! In here is the stage they all play on: the server ([`Home`]) and the two devices ([`Pair`]).

mod asking;
mod others;
mod recovery_key;
mod secrets;
mod setting_up;
mod verified;

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::config::{StoreConfig, SyncSettings};
use matrix_sdk::encryption::identities::UserIdentity;
use matrix_sdk::ruma::api::client::keys::claim_keys::v3::Response as KeysClaimResponse;
use matrix_sdk::ruma::api::client::keys::get_keys::v3::Response as KeysQueryResponse;
use matrix_sdk::ruma::api::client::keys::upload_keys::v3::Response as KeysUploadResponse;
use matrix_sdk::ruma::api::client::keys::upload_signatures::v3::Response as SignaturesResponse;
use matrix_sdk::ruma::api::client::sync::sync_events::DeviceLists;
use matrix_sdk::ruma::api::client::to_device::send_event_to_device::v3::Response as ToDeviceResponse;
use matrix_sdk::ruma::events::key::verification::VerificationMethod;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{RoomId, TransactionId, UserId, device_id, user_id};
use matrix_sdk_base::cross_process_lock::CrossProcessLockConfig;
use matrix_sdk_base::crypto::types::requests::{
    AnyIncomingResponse, AnyOutgoingRequest, OutgoingVerificationRequest, ToDeviceRequest,
};
use matrix_sdk_base::crypto::{
    DecryptionSettings, EncryptionSyncChanges, OlmMachine, Sas, TrustRequirement, Verification,
    VerificationRequest,
};
use serde_json::{Value, json};

use super::{
    Answer, DeviceTrust, Security, Verifier, VerifyCmd, VerifyStage, VerifyUpdate,
    own_identity_verified,
};
use crate::identity::{IdentityKey, Warning};
use crate::matrix::crypto_handle::CryptoHandle;
use crate::matrix::crypto_handle::tests::{Side, client_at, client_on, ours_at, room};
use crate::matrix::direct::Door;
use crate::matrix::identity::{Identities, IdentityCmd, IdentityEvent, kept};
use crate::matrix::invite::tests::encryption;
use crate::matrix::spaces::fake::{self, Reply};
use crate::matrix::verify::late::tests::said;
use crate::matrix::{MatrixEvent, MatrixEventRx};

fn me() -> &'static UserId {
    user_id!("@me:localhost")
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
