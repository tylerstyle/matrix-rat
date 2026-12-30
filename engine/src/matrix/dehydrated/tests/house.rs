//! A homeserver for one account that remembers: its devices and signing keys, its account
//! data, its key backup and the stored device, as far as the feature asks for them. And
//! the two sides that talk through it: devices of the account, and someone who writes to
//! it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use matrix_sdk::Client;
use matrix_sdk::config::{StoreConfig, SyncSettings};
use matrix_sdk::ruma::api::client::keys::{claim_keys, get_keys};
use matrix_sdk::ruma::events::{AnyGlobalAccountDataEvent, AnyMessageLikeEventContent};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedDeviceId, RoomId, TransactionId, UserId, device_id};
use matrix_sdk_base::cross_process_lock::CrossProcessLockConfig;
use matrix_sdk_base::crypto::store::{DynCryptoStore, MemoryStore};
use matrix_sdk_base::crypto::types::SecretsBundle;
use matrix_sdk_base::crypto::{
    DecryptionSettings, EncryptionSettings, OlmMachine, OlmMachineBuilder, TrustRequirement,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;

use super::super::*;
use crate::matrix::recovery::{self, RecoveryOutcome};
use crate::matrix::spaces::fake::{self, Reply};
use crate::matrix::{MatrixEventRx, matrix_event_channel};

pub const BOB: &str = "@bob:localhost";
pub const SECRET: &str = DEHYDRATION_KEY_SECRET_NAME;
/// The device that a login gets.
pub const APP: &str = "APP";
const DEVICE: &str = "/org.matrix.msc3814.v1/dehydrated_device";

/// What goes wrong at the server.
#[derive(Clone, Copy, Default)]
pub struct Trouble {
    /// It has no stored devices.
    pub unsupported: bool,
    /// Asked for what the stored device holds, it answers this many times and then fails.
    pub events_left: Option<usize>,
    /// It gives out the same place to go on from each time.
    pub same_place: bool,
    /// It never gets to an end: it goes on giving out what it gave already.
    pub round_and_round: bool,
    /// It answers that question with nothing at all.
    pub silent: bool,
    /// It takes no new stored device: the one that is there stays.
    pub no_create: bool,
    /// Asked to delete the stored device, it answers nothing at all.
    pub silent_delete: bool,
    /// Asked for the feature's secret, it answers nothing at all.
    pub silent_secret: bool,
    /// The same when the secret is to be written.
    pub silent_secret_writes: bool,
    /// The secret is a moment on its way: what is answered may be of yesterday.
    pub slow_secret: bool,
    /// It takes no secrets.
    pub no_secrets: bool,
    /// Right after a copy of the secret was written, another device turns the feature off.
    pub turned_off_after: bool,
    /// It does not delete the stored device.
    pub no_delete: bool,
    /// Once all that the stored device holds was given out, another device deletes it.
    pub taken_away: bool,
    /// While it is asked what the stored device holds, another app turns the feature off.
    pub turned_off_meanwhile: bool,
    /// With its last page it does not say where to go on from.
    pub no_place: bool,
    /// A new device's own keys are a moment on their way: they are there once this many
    /// signatures came in, which it had nothing to put on.
    pub late_keys: usize,
    /// So many times more it gives out the devices' keys as they were before the last
    /// signature.
    pub old_keys: usize,
    /// It takes no signatures.
    pub no_signatures: bool,
    /// To a device's own keys it says no with this status.
    pub refuses_device_keys: Option<u16>,
    /// It says that it takes them, and does not have them.
    pub drops_device_keys: bool,
    /// Whatever it does with them, it answers that it is in trouble.
    pub unsure_of_device_keys: bool,
    /// Whatever it does with them, it answers nothing at all.
    pub silent_device_keys: bool,
    /// It gives them out only once a device has asked for its own so many times.
    pub slow_device_keys: usize,
    /// Once they came, it does not say any more which keys the account has.
    pub no_keys_after: bool,
    /// Asked for the account's keys, it answers nothing at all.
    pub silent_keys: bool,
    /// Asked for them, it answers that it could not reach the account's server, and names no
    /// keys.
    pub unreached_keys: bool,
    /// It does not say which keys the account has.
    pub no_keys: bool,
    /// It takes no identity.
    pub no_identity: bool,
    /// The session of the device that asks has ended.
    pub expired: bool,
}

#[derive(Default)]
pub struct State {
    pub account: BTreeMap<String, Value>,
    /// The keys of the account's devices, with the signatures they got.
    pub devices: BTreeMap<String, Value>,
    /// Those that are still on their way ([`Trouble::late_keys`]).
    coming: BTreeMap<String, Value>,
    /// What it gives out while it is behind ([`Trouble::old_keys`]).
    before: Option<Value>,
    /// How often signatures came in, and how often it was asked for keys.
    signatures: usize,
    queries: usize,
    /// How often a device asked for its own keys, which the SDK never does, and got what there
    /// was to say.
    pub own_looks: usize,
    /// The devices' own keys, each time that they were sent.
    pub sent_keys: Vec<Value>,
    /// How often one-time keys were sent.
    pub one_time_keys: usize,
    /// How many syncs of a whole app it answered.
    syncs: usize,
    /// `master_key`, `self_signing_key` and `user_signing_key`.
    identity: BTreeMap<String, Value>,
    backup: Option<Value>,
    /// The ids of the message keys in the backup.
    pub backed_up: Vec<String>,
    /// The stored device, as it was put there.
    pub stored: Option<Value>,
    /// What was sent to it.
    pub waiting: Vec<Value>,
    /// What is sent to it once everything before was given out.
    pub late: Vec<Value>,
    /// How many of these it gives out at a time.
    pub page: usize,
    pub trouble: Trouble,
    /// What was done to the stored device and its secret, in order.
    pub log: Vec<&'static str>,
}

pub struct House {
    server: fake::Server,
    state: Arc<Mutex<State>>,
}

fn not_found() -> Reply {
    Reply::Status(404, r#"{"errcode":"M_NOT_FOUND","error":"-"}"#.to_owned())
}

fn refused() -> Reply {
    Reply::Status(403, r#"{"errcode":"M_FORBIDDEN","error":"-"}"#.to_owned())
}

/// Adds the signatures of `new` to those of `old`.
fn sign(old: &mut Value, new: &Value) {
    let Some(users) = new["signatures"].as_object() else {
        return;
    };
    for (user, signatures) in users {
        for (key, signature) in signatures.as_object().into_iter().flatten() {
            old["signatures"][user][key] = signature.clone();
        }
    }
}

impl State {
    fn answer(&mut self, request: &fake::Request) -> Option<Reply> {
        let path = request.path.as_str();
        let method = request.method.as_str();
        let body = serde_json::from_str::<Value>(&request.body).unwrap_or(Value::Null);
        let json = |value: Value| Some(Reply::Json(value.to_string()));
        if let Some((_, rest)) = path.split_once(DEVICE) {
            return self.stored_device(method, rest, &body);
        }
        if self.trouble.expired && !path.ends_with("/versions") {
            return Some(Reply::Status(
                401,
                r#"{"errcode":"M_UNKNOWN_TOKEN","error":"-","soft_logout":false}"#.to_owned(),
            ));
        }
        if path == "/_matrix/client/versions" {
            return json(json!({
                "versions": ["v1.11"],
                "unstable_features": { "org.matrix.simplified_msc3575": true },
            }));
        }
        if path.ends_with("/login") {
            if method == "GET" {
                return json(json!({ "flows": [{ "type": "m.login.password" }] }));
            }
            return json(json!({
                "user_id": fake::ME,
                "device_id": APP,
                "access_token": "token",
            }));
        }
        if path.contains("msc3575") {
            return Some(self.app_syncs(request, &body));
        }
        if let Some((_, kind)) = path.rsplit_once("/account_data/") {
            let silent = self.trouble.silent_secret
                || (method == "PUT" && self.trouble.silent_secret_writes);
            if kind == SECRET && silent {
                return Some(Reply::Never);
            }
            if method == "GET" {
                return match self.account.get(kind) {
                    Some(content) if kind == SECRET && self.trouble.slow_secret => {
                        Some(Reply::Late(content.to_string()))
                    }
                    Some(content) => json(content.clone()),
                    None => Some(not_found()),
                };
            }
            if kind == SECRET {
                if self.trouble.no_secrets {
                    return Some(refused());
                }
                let empty = body["encrypted"]
                    .as_object()
                    .is_none_or(|all| all.is_empty());
                self.log.push(if empty { "secret off" } else { "secret" });
                if !empty && self.trouble.turned_off_after {
                    self.account
                        .insert(kind.to_owned(), json!({ "encrypted": {} }));
                    return json(json!({}));
                }
            }
            self.account.insert(kind.to_owned(), body);
            return json(json!({}));
        }
        if path.ends_with("/sync") {
            let events: Vec<Value> = self
                .account
                .iter()
                .map(|(kind, content)| json!({ "type": kind, "content": content }))
                .collect();
            // (Another name each time: the SDK takes no answer in twice.)
            return json(json!({
                "next_batch": TransactionId::new(),
                "account_data": { "events": events },
                "device_one_time_keys_count": { "signed_curve25519": 50 },
            }));
        }
        if path.ends_with("/keys/upload") {
            let one_time = body["one_time_keys"].as_object();
            self.one_time_keys += usize::from(one_time.is_some_and(|keys| !keys.is_empty()));
            if let Some(id) = body["device_keys"]["device_id"].as_str() {
                self.sent_keys.push(body["device_keys"].clone());
                if let Some(status) = self.trouble.refuses_device_keys {
                    let why = match status {
                        401 => "M_UNKNOWN_TOKEN",
                        429 => "M_LIMIT_EXCEEDED",
                        _ => "M_FORBIDDEN",
                    };
                    let why = json!({ "errcode": why, "error": "-" });
                    return Some(Reply::Status(status, why.to_string()));
                }
                let there = if self.trouble.late_keys > 0 || self.trouble.slow_device_keys > 0 {
                    &mut self.coming
                } else {
                    &mut self.devices
                };
                if !self.trouble.drops_device_keys {
                    there.insert(id.to_owned(), body["device_keys"].clone());
                }
                if self.trouble.unsure_of_device_keys {
                    return Some(Reply::Status(502, String::new()));
                }
                if self.trouble.silent_device_keys {
                    return Some(Reply::Never);
                }
            }
            return json(json!({ "one_time_key_counts": { "signed_curve25519": 50 } }));
        }
        if path.ends_with("/keys/device_signing/upload") && self.trouble.no_identity {
            return Some(refused());
        }
        if path.ends_with("/keys/device_signing/upload") {
            for name in ["master_key", "self_signing_key", "user_signing_key"] {
                if body[name].is_object() {
                    self.identity.insert(name.to_owned(), body[name].clone());
                }
            }
            return json(json!({}));
        }
        if path.ends_with("/keys/signatures/upload") {
            self.signatures += 1;
            if self.trouble.old_keys > 0 {
                self.before = Some(self.keys());
            }
            if self.trouble.late_keys > 0 {
                self.trouble.late_keys -= 1;
                if self.trouble.late_keys == 0 {
                    self.devices.append(&mut self.coming);
                }
                return json(json!({ "failures": {} }));
            }
            if self.trouble.no_signatures {
                return json(json!({ "failures": {} }));
            }
            for (id, signed) in body[fake::ME].as_object().into_iter().flatten() {
                if let Some(device) = self.devices.get_mut(id) {
                    sign(device, signed);
                } else if let Some(master) = self.identity.get_mut("master_key") {
                    sign(master, signed);
                }
            }
            return json(json!({ "failures": {} }));
        }
        if path.ends_with("/devices") {
            let stored = self.stored.as_ref().map(|stored| &stored["device_id"]);
            let ids = self.devices.keys().map(|id| json!(id));
            let devices: Vec<Value> = ids
                .chain(stored.cloned())
                .map(|id| json!({ "device_id": id }))
                .collect();
            return json(json!({ "devices": devices }));
        }
        if path.ends_with("/keys/query") {
            self.queries += 1;
            let one = body["device_keys"][fake::ME].as_array();
            if one.is_some_and(|ids| !ids.is_empty()) {
                self.own_looks += 1;
                if self.trouble.slow_device_keys > 0 && !self.coming.is_empty() {
                    self.trouble.slow_device_keys -= 1;
                    if self.trouble.slow_device_keys == 0 {
                        self.devices.append(&mut self.coming);
                    }
                }
            }
            if self.trouble.silent_keys {
                return Some(Reply::Never);
            }
            if self.trouble.no_keys || self.trouble.no_keys_after && !self.sent_keys.is_empty() {
                return Some(refused());
            }
            if self.trouble.unreached_keys {
                return json(json!({ "device_keys": {}, "failures": { "localhost": {} } }));
            }
            if let Some(before) = &self.before
                && self.trouble.old_keys > 0
            {
                self.trouble.old_keys -= 1;
                return json(before.clone());
            }
            return json(self.keys());
        }
        if path.ends_with("/keys/claim") {
            return json(json!({ "one_time_keys": {} }));
        }
        if path.ends_with("/room_keys/version") {
            if method == "POST" {
                let mut backup = body;
                backup["version"] = json!("1");
                backup["count"] = json!(0);
                backup["etag"] = json!("0");
                self.backup = Some(backup);
                return json(json!({ "version": "1" }));
            }
            return match &self.backup {
                Some(backup) => json(backup.clone()),
                None => Some(not_found()),
            };
        }
        if path.ends_with("/room_keys/keys") && method == "PUT" {
            for room in body["rooms"].as_object().into_iter().flatten() {
                let sessions = room.1["sessions"].as_object().into_iter().flatten();
                self.backed_up.extend(sessions.map(|(id, _)| id.clone()));
            }
            return json(json!({ "count": self.backed_up.len(), "etag": "1" }));
        }
        None
    }

    /// The sync of a whole app: its encryption is told each time to look at the account's
    /// keys again.
    fn app_syncs(&mut self, request: &fake::Request, body: &Value) -> Reply {
        self.syncs += 1;
        let mut answer = json!({ "pos": self.syncs.to_string(), "lists": {}, "rooms": {} });
        if body["conn_id"] == "encryption" {
            answer["extensions"] = json!({
                "to_device": { "next_batch": self.syncs.to_string(), "events": [] },
                "e2ee": {
                    "device_lists": { "changed": [fake::ME] },
                    "device_one_time_keys_count": { "signed_curve25519": 50 },
                },
            });
        } else {
            let events = self.account.iter();
            let events: Vec<Value> = events
                .map(|(kind, content)| json!({ "type": kind, "content": content }))
                .collect();
            answer["extensions"] = json!({ "account_data": { "global": events } });
        }
        if request.query.contains("pos=") {
            Reply::Late(answer.to_string())
        } else {
            Reply::Json(answer.to_string())
        }
    }

    fn stored_device(&mut self, method: &str, rest: &str, body: &Value) -> Option<Reply> {
        let json = |value: Value| Some(Reply::Json(value.to_string()));
        if self.trouble.unsupported {
            return Some(Reply::Status(
                404,
                r#"{"errcode":"M_UNRECOGNIZED","error":"-"}"#.to_owned(),
            ));
        }
        if rest.ends_with("/events") {
            return self.events(rest, body);
        }
        match method {
            "GET" => {
                if self.log.last() == Some(&"read") {
                    self.waiting.append(&mut self.late);
                }
                match &self.stored {
                    Some(stored) => json(json!({
                        "device_id": stored["device_id"],
                        "device_data": stored["device_data"],
                    })),
                    None => Some(not_found()),
                }
            }
            // As the servers do it: a new one takes the place of the one that is there.
            "PUT" => {
                if self.trouble.no_create {
                    return Some(refused());
                }
                self.log.push("create");
                self.waiting.clear();
                self.stored = Some(body.clone());
                json(json!({ "device_id": body["device_id"] }))
            }
            "DELETE" if self.trouble.silent_delete => Some(Reply::Never),
            "DELETE" if self.trouble.no_delete => Some(refused()),
            "DELETE" => match self.stored.take() {
                Some(stored) => {
                    self.log.push("delete");
                    self.waiting.clear();
                    json(json!({ "device_id": stored["device_id"] }))
                }
                None => Some(not_found()),
            },
            other => panic!("{other} on a stored device"),
        }
    }

    fn events(&mut self, rest: &str, body: &Value) -> Option<Reply> {
        let there = self
            .stored
            .as_ref()
            .and_then(|stored| stored["device_id"].as_str())
            .is_some_and(|id| rest == format!("/{id}/events"));
        if !there {
            return Some(not_found());
        }
        self.log.push("read");
        if self.trouble.silent {
            return Some(Reply::Never);
        }
        if let Some(left) = &mut self.trouble.events_left {
            if *left == 0 {
                return Some(refused());
            }
            *left -= 1;
        }
        if self.trouble.turned_off_meanwhile {
            self.account
                .insert(SECRET.to_owned(), json!({ "encrypted": {} }));
        }
        let mut at = body["next_batch"]
            .as_str()
            .and_then(|at| at.parse::<usize>().ok())
            .unwrap_or(0);
        if self.trouble.round_and_round && at >= self.waiting.len() {
            // Another place each time, and the same things there.
            at = 0;
        }
        let events: Vec<Value> = self
            .waiting
            .iter()
            .skip(at)
            .take(self.page.max(1))
            .cloned()
            .collect();
        let mut answer = if self.trouble.same_place {
            json!({ "next_batch": "here" })
        } else if self.trouble.no_place && at + events.len() >= self.waiting.len() {
            json!({})
        } else {
            json!({ "next_batch": (at + events.len()).to_string() })
        };
        if self.trouble.taken_away && events.is_empty() {
            self.stored = None;
            self.waiting.clear();
        }
        answer["events"] = json!(events);
        Some(Reply::Json(answer.to_string()))
    }

    /// The account's keys, the stored device's among them, as everybody sees them.
    fn keys(&self) -> Value {
        let mut devices: serde_json::Map<String, Value> = self
            .devices
            .iter()
            .map(|(id, keys)| (id.clone(), keys.clone()))
            .collect();
        if let Some(stored) = &self.stored
            && let Some(id) = stored["device_id"].as_str()
        {
            devices.insert(id.to_owned(), stored["device_keys"].clone());
        }
        let mut keys = json!({ "device_keys": { fake::ME: devices }, "failures": {} });
        for (name, group) in [
            ("master_key", "master_keys"),
            ("self_signing_key", "self_signing_keys"),
            ("user_signing_key", "user_signing_keys"),
        ] {
            if let Some(key) = self.identity.get(name) {
                keys[group] = json!({ fake::ME: key });
            }
        }
        keys
    }
}

impl House {
    pub async fn open() -> Self {
        let state = Arc::new(Mutex::new(State {
            page: 1,
            ..State::default()
        }));
        let answering = state.clone();
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| answering.lock().unwrap().answer(request)),
        )
        .await;
        Self { server, state }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn trouble(&self, trouble: Trouble) {
        self.state().trouble = trouble;
    }

    pub fn url(&self) -> &str {
        &self.server.url
    }

    /// What was done to the stored device and its secret since the last call.
    pub fn log(&self) -> Vec<&'static str> {
        std::mem::take(&mut self.state().log)
    }

    pub fn stored_id(&self) -> Option<String> {
        self.state().stored.as_ref()?["device_id"]
            .as_str()
            .map(str::to_owned)
    }

    /// Whether the server has a signature on the keys of the device `id`, next to the one it
    /// made itself.
    pub fn has_signed(&self, id: &str) -> bool {
        let signatures = &self.state().devices[id]["signatures"][fake::ME];
        signatures.as_object().is_some_and(|all| all.len() > 1)
    }

    /// The server loses what others signed on the keys of the device `id`.
    pub fn unsign(&self, id: &str) {
        let mut state = self.state();
        let keys = state.devices.get_mut(id).unwrap();
        if let Some(all) = keys["signatures"][fake::ME].as_object_mut() {
            all.retain(|key, _| *key == format!("ed25519:{id}"));
        }
    }

    /// How often the server was asked for anything about the stored device or its secret.
    pub fn asked(&self) -> usize {
        self.server
            .requests()
            .iter()
            .filter(|request| request.path.contains(DEVICE) || request.path.ends_with(SECRET))
            .count()
    }

    /// How many syncs of a whole app it answered.
    pub fn syncs(&self) -> usize {
        self.state().syncs
    }

    /// Every request there was.
    pub fn requests(&self) -> usize {
        self.server.requests().len()
    }

    /// How often it was given signatures, and how often it was asked for the account's keys.
    pub fn asked_about_keys(&self) -> (usize, usize) {
        let state = self.state();
        (state.signatures, state.queries)
    }

    /// Whether the feature's secret opens with `recovery_key`, and what it is.
    pub fn secret_with(&self, recovery_key: &RecoveryKey) -> Option<DehydratedDeviceKey> {
        let state = self.state();
        let id = state.account["m.secret_storage.default_key"]["key"]
            .as_str()?
            .to_owned();
        // An old recovery key is asked for its own copy too.
        let ids: Vec<String> = state.account[SECRET]["encrypted"]
            .as_object()?
            .keys()
            .cloned()
            .chain([id])
            .collect();
        let copies: SecretEventContent =
            serde_json::from_value(state.account[SECRET].clone()).ok()?;
        let secret = Secret {
            default_key: None,
            copies: copies.encrypted,
        };
        ids.iter().find_map(|id| {
            let about = state.account.get(&format!("m.secret_storage.key.{id}"))?;
            let event = json!({ "type": format!("m.secret_storage.key.{id}"), "content": about });
            let Ok(AnyGlobalAccountDataEvent::SecretStorageKey(about)) =
                serde_json::from_value(event)
            else {
                return None;
            };
            let storage =
                SecretStorageKey::from_account_data(recovery_key.as_str(), about.content).ok()?;
            secret.open(id, &storage)
        })
    }

    /// Another app makes the account's identity anew, with a recovery of its own.
    pub async fn identity_made_anew(&self) {
        let me = <&UserId>::try_from(fake::ME).unwrap();
        let elsewhere = OlmMachine::new(me, device_id!("ELSEWHERE")).await;
        let made = elsewhere.bootstrap_cross_signing(true).await.unwrap();
        let identity = &made.upload_signing_keys_req;
        let mut state = self.state();
        for (name, key) in [
            ("master_key", &identity.master_key),
            ("self_signing_key", &identity.self_signing_key),
            ("user_signing_key", &identity.user_signing_key),
        ] {
            state
                .identity
                .insert(name.to_owned(), serde_json::to_value(key).unwrap());
        }
        state.account.insert(
            "m.secret_storage.default_key".to_owned(),
            json!({ "key": "anew" }),
        );
    }

    /// The copies there are of the feature's secret.
    pub fn copies(&self) -> usize {
        self.state().account[SECRET]["encrypted"]
            .as_object()
            .map_or(0, serde_json::Map::len)
    }

    /// The first device of an account with recovery set up, and the recovery key.
    pub async fn first(&self) -> (Phone, RecoveryKey) {
        let phone = Phone::log_in(self, "FIRST").await;
        let RecoveryOutcome::Done { key, .. } = recovery::set_up(&phone.client, None).await else {
            panic!("recovery was not set up");
        };
        phone.look_around().await;
        (phone, key)
    }

    /// Another device, which took everything with the recovery key.
    pub async fn another(&self, id: &str, recovery_key: &RecoveryKey) -> Phone {
        let phone = Phone::log_in(self, id).await;
        phone.recovers(recovery_key).await;
        phone.look_around().await;
        phone
    }
}

/// A device of the account.
pub struct Phone {
    pub client: Client,
    pub catcher: Catcher,
    pub crypto: CryptoHandle,
    pub store: Arc<DynCryptoStore>,
    pub events: MatrixEventRx,
    pub imported: UnboundedReceiver<()>,
    id: OwnedDeviceId,
}

impl Phone {
    pub async fn log_in(house: &House, id: &str) -> Self {
        Self::log_in_with(house, id, None).await
    }

    /// `keys`: from the device whose QR code it scanned, or that scanned its own. They come
    /// before the first sync, so the device is signed from the start.
    pub async fn log_in_with(house: &House, id: &str, keys: Option<SecretsBundle>) -> Self {
        use matrix_sdk::authentication::SessionTokens;
        use matrix_sdk::authentication::matrix::MatrixSession;
        let (store, crypto) = CryptoHandle::share(MemoryStore::new());
        let stores = StoreConfig::new(CrossProcessLockConfig::SingleProcess);
        let stores = stores.crypto_store(store.clone());
        let builder = Client::builder().homeserver_url(house.url());
        let (client, crypto) = crypto.build(builder, stores).await.unwrap();
        let session = matrix_sdk::AuthSession::Matrix(MatrixSession {
            meta: matrix_sdk::SessionMeta {
                user_id: fake::ME.try_into().unwrap(),
                device_id: id.into(),
            },
            tokens: SessionTokens {
                access_token: "token".into(),
                refresh_token: None,
            },
        });
        client.restore_session(session).await.unwrap();
        if let Some(keys) = keys {
            let encryption = client.encryption();
            encryption.import_secrets_bundle(&keys).await.unwrap();
        }
        client.sync_once(SyncSettings::default()).await.unwrap();
        let (events, seen) = matrix_event_channel();
        let (imported, came) = tokio::sync::mpsc::unbounded_channel();
        let mut catcher = Catcher::new(
            client.clone(),
            Door::default(),
            crypto.clone(),
            events,
            Arc::default(),
            imported,
        );
        catcher.limits.request = Duration::from_secs(5);
        catcher.times.start = Duration::ZERO;
        catcher.times.spread = Duration::ZERO;
        Self {
            client,
            catcher,
            crypto,
            store,
            events: seen,
            imported: came,
            id: id.into(),
        }
    }

    /// The recovery key is entered.
    pub async fn recovers(&self, recovery_key: &RecoveryKey) {
        self.client
            .encryption()
            .recovery()
            .recover(recovery_key.as_str())
            .await
            .expect("the recovery key opens everything");
    }

    /// Whether it knows itself to be signed by the account's identity.
    pub async fn is_signed(&self) -> bool {
        let own = self.client.encryption().get_own_device().await;
        own.unwrap().unwrap().is_cross_signed_by_owner()
    }

    /// Hears what is new on the server: its account data, and the account's own devices.
    pub async fn look_around(&self) {
        self.client
            .sync_once(SyncSettings::default())
            .await
            .unwrap();
        let me = <&UserId>::try_from(fake::ME).unwrap();
        crate::matrix::direct::identity_now(&self.client, me)
            .await
            .unwrap();
    }

    pub async fn turns_on(&self, recovery_key: &RecoveryKey) {
        let outcome = self
            .catcher
            .handle(CatchCmd::On {
                key: recovery_key.clone(),
                may_lose: false,
            })
            .await;
        if let CatchOutcome::Failed(why) = &outcome {
            panic!("not turned on: {why}");
        }
        assert!(matches!(outcome, CatchOutcome::On), "{outcome:?}");
    }

    /// The keys this device hands to one that it logs in with a QR code. (Read from where
    /// recovery keeps them: the store of these tests shares its signing keys with nobody.)
    pub async fn keys_for_another(&self, recovery_key: &RecoveryKey) -> SecretsBundle {
        let storage = self.client.encryption().secret_storage();
        let store = storage
            .open_secret_store(recovery_key.as_str())
            .await
            .unwrap();
        let secret = async |name| store.get_secret(name).await.unwrap().expect("the secret");
        serde_json::from_value(json!({
            "cross_signing": {
                "master_key": secret(SecretName::CrossSigningMasterKey).await,
                "self_signing_key": secret(SecretName::CrossSigningSelfSigningKey).await,
                "user_signing_key": secret(SecretName::CrossSigningUserSigningKey).await,
            },
            "backup": {
                "algorithm": "m.megolm_backup.v1.curve25519-aes-sha2",
                "key": secret(SecretName::RecoveryKey).await,
                "backup_version": "1",
            },
        }))
        .unwrap()
    }

    /// Whether this device can read `message`.
    pub async fn reads(&self, message: &Value) -> bool {
        const SETTINGS: DecryptionSettings = DecryptionSettings {
            sender_device_trust_requirement: TrustRequirement::Untrusted,
        };
        let room = message["room_id"].as_str().unwrap();
        OlmMachineBuilder::new(<&UserId>::try_from(fake::ME).unwrap(), &self.id)
            .with_crypto_store(self.store.clone())
            .build()
            .await
            .unwrap()
            .decrypt_room_event(
                &Raw::from_json_string(message.to_string()).unwrap(),
                <&RoomId>::try_from(room).unwrap(),
                &SETTINGS,
            )
            .await
            .is_ok()
    }

    /// The news of fetching so far.
    pub fn news(&mut self) -> Vec<Fetching> {
        let mut news = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            if let MatrixEvent::Devices(DevicesEvent::Fetching(fetching)) = event {
                news.push(fetching);
            }
        }
        news
    }
}

/// Someone who writes to the account.
pub struct Sender(OlmMachine);

impl Sender {
    pub async fn new() -> Self {
        Self(OlmMachine::new(<&UserId>::try_from(BOB).unwrap(), device_id!("BOBS")).await)
    }

    /// Writes into the encrypted room `room`: the key goes to the account's stored device,
    /// the message comes back. A room's messages all have one key.
    pub async fn writes(&self, house: &House, room: &str) -> Value {
        let me = <&UserId>::try_from(fake::ME).unwrap();
        let room_id = <&RoomId>::try_from(room).unwrap();
        let (id, keys, one_time, identity) = {
            let mut state = house.state();
            let identity = state.identity.clone();
            let stored = state.stored.as_mut().expect("a stored device");
            let one_time = stored["one_time_keys"].as_object_mut().and_then(|keys| {
                let id = keys.keys().next()?.clone();
                keys.remove_entry(&id)
            });
            let id: OwnedDeviceId = stored["device_id"].as_str().unwrap().into();
            (id, stored["device_keys"].clone(), one_time, identity)
        };
        let raw = |value: &Value| value.to_string();
        let mut devices = get_keys::v3::Response::new();
        devices.device_keys = BTreeMap::from([(
            me.to_owned(),
            BTreeMap::from([(id.clone(), Raw::from_json_string(raw(&keys)).unwrap())]),
        )]);
        // A stored device that its owner did not sign is given nothing.
        let public = |name: &str| {
            let key = Raw::from_json_string(raw(&identity[name])).unwrap();
            BTreeMap::from([(me.to_owned(), key)])
        };
        devices.master_keys = public("master_key");
        devices.self_signing_keys = public("self_signing_key");
        self.0
            .mark_request_as_sent(&TransactionId::new(), &devices)
            .await
            .unwrap();
        if let Some((claim, _)) = self
            .0
            .get_missing_sessions(std::iter::once(me))
            .await
            .unwrap()
        {
            let (key_id, key) = one_time.expect("a one-time key of the stored device");
            let claimed = claim_keys::v3::Response::new(BTreeMap::from([(
                me.to_owned(),
                BTreeMap::from([(
                    id.clone(),
                    BTreeMap::from([(
                        key_id.try_into().unwrap(),
                        Raw::from_json_string(raw(&key)).unwrap(),
                    )]),
                )]),
            )]));
            self.0.mark_request_as_sent(&claim, &claimed).await.unwrap();
        }
        let sent = self
            .0
            .share_room_key(room_id, std::iter::once(me), EncryptionSettings::default())
            .await
            .unwrap();
        for request in sent {
            assert_eq!(request.event_type.to_string(), "m.room.encrypted");
            for content in request
                .messages
                .values()
                .flat_map(|devices| devices.values())
            {
                house.state().waiting.push(json!({
                    "type": "m.room.encrypted",
                    "sender": BOB,
                    "content": serde_json::from_str::<Value>(content.json().get()).unwrap(),
                }));
            }
            let sent =
                matrix_sdk::ruma::api::client::to_device::send_event_to_device::v3::Response::new();
            self.0
                .mark_request_as_sent(&request.txn_id, &sent)
                .await
                .unwrap();
        }
        let plain = Raw::<AnyMessageLikeEventContent>::from_json_string(
            json!({ "msgtype": "m.text", "body": "while you were away" }).to_string(),
        )
        .unwrap();
        let encrypted = self
            .0
            .encrypt_room_event_raw(room_id, "m.room.message", &plain)
            .await
            .unwrap();
        json!({
            "type": "m.room.encrypted", "event_id": "$message", "sender": BOB,
            "origin_server_ts": 1_795_000_000_000u64, "room_id": room,
            "content": serde_json::from_str::<Value>(encrypted.content.json().get()).unwrap(),
        })
    }

    /// One message each into `count` rooms, each with a key of its own.
    pub async fn writes_into(&self, house: &House, count: usize) -> Vec<Value> {
        let mut messages = Vec::new();
        for n in 0..count {
            messages.push(self.writes(house, &format!("!room{n}:localhost")).await);
        }
        messages
    }
}
