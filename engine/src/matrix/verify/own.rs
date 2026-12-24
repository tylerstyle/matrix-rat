//! Verifications between two devices of one account, with a small server in between that
//! keeps the account's keys. Ours is a client as this app builds it, with the
//! [`Verifier`]; the other device is moved by hand.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::api::client::keys::get_keys::v3::Response as KeysQueryResponse;
use matrix_sdk::ruma::api::client::keys::upload_keys::v3::Response as KeysUploadResponse;
use matrix_sdk::ruma::api::client::keys::upload_signatures::v3::Response as SignaturesResponse;
use matrix_sdk::ruma::api::client::sync::sync_events::DeviceLists;
use matrix_sdk::ruma::api::client::to_device::send_event_to_device::v3::Response as ToDeviceResponse;
use matrix_sdk::ruma::events::key::verification::VerificationMethod;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{TransactionId, UserId, device_id, user_id};
use matrix_sdk_base::crypto::types::requests::{
    AnyIncomingResponse, AnyOutgoingRequest, OutgoingVerificationRequest, ToDeviceRequest,
};
use matrix_sdk_base::crypto::{
    DecryptionSettings, EncryptionSyncChanges, OlmMachine, Sas, TrustRequirement, Verification,
};
use serde_json::{Value, json};

use super::{Answer, DeviceTrust, Security, Verifier, VerifyCmd, VerifyStage, VerifyUpdate};
use crate::matrix::crypto_handle::tests::client_at;
use crate::matrix::spaces::fake::{self, Reply};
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
    for_us: Vec<Value>,
    from_us: VecDeque<Value>,
}

impl Home {
    /// The answer to who asks for the account's keys.
    fn keys(&self) -> Value {
        let mut answer = json!({ "device_keys": { me(): self.devices } });
        for (kind, key) in &self.identity {
            answer[kind] = json!({ me(): key });
        }
        answer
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

    fn answer(&mut self, request: &fake::Request) -> Option<Value> {
        let body = || serde_json::from_str::<Value>(&request.body).unwrap();
        let path = request.path.as_str();
        Some(if path.ends_with("/sync") {
            // (Another name each time: the SDK takes no answer in twice.)
            json!({
                "next_batch": TransactionId::new(),
                "to_device": { "events": std::mem::take(&mut self.for_us) },
                "device_lists": { "changed": [me()] },
                "device_one_time_keys_count": { "signed_curve25519": 50 },
            })
        } else if path.ends_with("/keys/query") {
            self.keys()
        } else if path.ends_with("/keys/upload") {
            let keys = &body()["device_keys"];
            if keys.is_object() {
                self.devices.insert(OURS.to_owned(), keys.clone());
            }
            json!({ "one_time_key_counts": { "signed_curve25519": 50 } })
        } else if path.ends_with("/signatures/upload") {
            self.sign(&body());
            json!({ "failures": {} })
        } else if let Some((_, rest)) = path.split_once("/sendToDevice/") {
            let kind = rest.split('/').next().unwrap();
            let to = &body()["messages"][me().as_str()];
            for device in [OTHER, "*"] {
                if to[device].is_object() {
                    self.from_us
                        .push_back(json!({ "type": kind, "sender": me(), "content": to[device] }));
                }
            }
            json!({})
        } else {
            return None;
        })
    }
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
    verifier: Verifier,
    events: MatrixEventRx,
    /// Everything the app was told, in order.
    stages: Vec<VerifyUpdate>,
    status: Vec<Security>,
    failed: Vec<String>,
    _server: fake::Server,
}

impl Pair {
    /// The account's identity is that of the device `owner`.
    async fn new(owner: &str) -> Self {
        let home = Arc::new(Mutex::new(Home::default()));
        let at_home = home.clone();
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                let answer = at_home.lock().unwrap().answer(request)?;
                Some(Reply::Json(answer.to_string()))
            }),
        )
        .await;
        let (client, crypto, ours) = client_at(&server.url, me(), device_id!("OURS")).await;
        let other = OlmMachine::new(me(), device_id!("OTHER")).await;
        let third = OlmMachine::new(me(), device_id!("THIRD")).await;
        let owner = [&ours, &other, &third]
            .into_iter()
            .find(|machine| machine.device_id() == owner)
            .unwrap();
        makes_the_identity(owner, &home).await;
        let (tx, events) = crate::matrix::matrix_event_channel();
        let verifier = Verifier::start(&client, &crypto, tx);
        let mut pair = Self {
            client,
            home,
            other,
            third,
            behind: false,
            verifier,
            events,
            stages: Vec::new(),
            status: Vec::new(),
            failed: Vec::new(),
            _server: server,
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

    /// The other device's `request` goes to ours, with the next sync.
    async fn sends(&self, request: &ToDeviceRequest) {
        for devices in request.messages.values() {
            for (device, content) in devices {
                if [OURS, "*"].contains(&device.to_string().as_str()) {
                    self.home.lock().unwrap().for_us.push(json!({
                        "type": request.event_type, "sender": me(), "content": content,
                    }));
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
                        home.devices.insert(OTHER.to_owned(), keys);
                    }
                    let counts = json!({ "signed_curve25519": 50 });
                    let answer = KeysUploadResponse::new(serde_json::from_value(counts).unwrap());
                    self.other
                        .mark_request_as_sent(id, AnyIncomingResponse::KeysUpload(&answer))
                        .await
                        .unwrap();
                }
                AnyOutgoingRequest::SignatureUpload(request) => {
                    let signed = serde_json::to_value(&request.signed_keys).unwrap();
                    self.home.lock().unwrap().sign(&signed);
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

    fn stage(&self) -> Option<&VerifyStage> {
        self.stages.last().map(|update| &update.stage)
    }

    async fn answers(&mut self, answer: Answer) {
        let flow = self.stages.last().unwrap().flow;
        self.verifier
            .handle(VerifyCmd::Answer { flow, answer })
            .await;
    }

    fn their_sas(&self) -> Option<Sas> {
        let request = self
            .other
            .get_verification_requests(me())
            .into_iter()
            .find(|request| !request.is_cancelled())?;
        match self
            .other
            .get_verification(me(), request.flow_id().as_str())
        {
            Some(Verification::SasV1(sas)) => Some(*sas),
            Some(_) | None => None,
        }
    }

    /// Our device asks as `command` says, the other one accepts, and both get as far as
    /// the emoji.
    async fn we_ask(&mut self, command: VerifyCmd) -> Sas {
        self.verifier.handle(command).await;
        self.until("the request arrives", |pair| {
            !pair.other.get_verification_requests(me()).is_empty()
        })
        .await;
        let request = self.other.get_verification_requests(me()).remove(0);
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

    /// The other device asks ours, which accepts.
    async fn they_ask(&mut self) -> Sas {
        let ours = self.other.get_device(me(), device_id!("OURS"), None).await;
        let (request, asked) = ours
            .unwrap()
            .unwrap()
            .request_verification_with_methods(vec![VerificationMethod::SasV1]);
        self.sends_this(asked).await;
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
            self.home.lock().unwrap().sign(&signed);
        }
    }

    /// Both say that they match, and it goes on until the end.
    async fn both_confirm(&mut self, sas: &Sas) {
        self.answers(Answer::Match).await;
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

    /// Whether this device was ever shown as verified.
    fn was_verified(&self) -> bool {
        self.status
            .iter()
            .any(|status| status.device == DeviceTrust::Verified)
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
    pair.verifier.abandon().await;
}

/// The same when the other one asks.
#[tokio::test(flavor = "multi_thread")]
async fn a_verified_device_that_asks_verifies_this_one() {
    let mut pair = Pair::new(OTHER).await;
    let sas = pair.they_ask().await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Done".to_owned()));
    assert_eq!(pair.in_the_end().await, DeviceTrust::Verified);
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

/// Two new devices compare emoji: neither knows the account's identity for sure.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_is_not_verified_does_not_verify_this_one() {
    let mut pair = Pair::new(THIRD).await;
    let sas = pair.they_ask().await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Unconfirmed".to_owned()));
    assert_eq!(pair.in_the_end().await, DeviceTrust::Unverified);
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
