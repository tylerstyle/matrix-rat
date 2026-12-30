//! A way to the crypto store of the running client, and to its verifications.
//!
//! matrix-sdk keeps its crypto store to itself. We open that store anyway, before the
//! client is built, and hand it over; this keeps a weak hold of it. Two things need it:
//! the key of the device that catches messages while the account is logged out
//! (`dehydrated`) has its own slot there, which the SDK encrypts and offers no way to
//! read; and message keys taken from that device are compared with ours before they are
//! saved.
//!
//! In the same way the client is built on an inner client that we made
//! ([`CryptoHandle::build`]), because a verification can need a message again that the SDK
//! has used too early ([`CryptoHandle::done_again`]).
//!
//! The hold is weak on purpose. The client is the owner: a logout, a login or a restart
//! waits until the store's files are closed (`session::close`, `ActiveClientSlot`), and
//! nothing here may keep them open past it. [`CryptoHandle::open`] therefore borrows the
//! client for as long as the store is used.

use std::collections::{BTreeMap, HashSet};
use std::marker::PhantomData;
use std::ops::Deref;
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use matrix_sdk::config::StoreConfig;
use matrix_sdk::encryption::verification::VerificationRequest;
use matrix_sdk::ruma::api::client::keys::get_keys;
use matrix_sdk::ruma::api::client::sync::sync_events::DeviceLists;
use matrix_sdk::ruma::events::key::verification::done::ToDeviceKeyVerificationDoneEvent;
use matrix_sdk::ruma::events::room::encrypted::OriginalSyncRoomEncryptedEvent;
use matrix_sdk::ruma::events::secret::request::SecretName;
use matrix_sdk::ruma::events::{AnyMessageLikeEvent, AnyTimelineEvent, AnyToDeviceEvent};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{
    MilliSecondsSinceUnixEpoch, OneTimeKeyAlgorithm, OwnedUserId, RoomId, TransactionId, UInt,
    UserId, assign,
};
use matrix_sdk::{Client, ClientBuildError, ClientBuilder};
use matrix_sdk_base::cross_process_lock::CrossProcessLockConfig;
use matrix_sdk_base::crypto::store::types::{Changes, DEHYDRATION_KEY_SECRET_NAME};
use matrix_sdk_base::crypto::store::{DynCryptoStore, IntoCryptoStore};
use matrix_sdk_base::crypto::{
    EncryptionSyncChanges, GossipRequest, OlmMachine, RoomEventDecryptionResult, SecretInfo,
};
use matrix_sdk_base::{BaseClient, DmRoomDefinition};

use super::fence::WentUp;
use crate::time::Instant;
use crate::{logsafe, rt};

/// How many people one request asks for the devices of, as the SDK does.
pub(super) const PEOPLE_AT_ONCE: usize = 250;
/// How long the server is to wait for the servers of others there, so that one that is gone
/// does not cost the answer of all.
const OTHER_SERVERS: Duration = Duration::from_secs(2);

#[derive(Clone, Default)]
pub struct CryptoHandle {
    store: Option<Weak<DynCryptoStore>>,
    inner: Option<Weak<BaseClient>>,
}

/// Says nothing of what is in the store.
impl std::fmt::Debug for CryptoHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CryptoHandle(open: {})", self.is_open())
    }
}

impl CryptoHandle {
    /// The store as the client takes it, and the way back to it.
    pub(super) fn share(store: impl IntoCryptoStore) -> (Arc<DynCryptoStore>, Self) {
        let store = store.into_crypto_store();
        let handle = Self {
            store: Some(Arc::downgrade(&store)),
            inner: None,
        };
        (store, handle)
    }

    /// Builds the client on `stores`, among them the one this handle came with.
    ///
    /// `builder` makes the inner client itself otherwise, with the same settings: of
    /// those that belong to it, only the kind of threads is not the SDK's default. One
    /// process holds the stores, so no lease is needed between several.
    pub(super) async fn build(
        mut self,
        builder: ClientBuilder,
        stores: StoreConfig,
    ) -> Result<(Client, Self), ClientBuildError> {
        let threads = super::threads::SUPPORT;
        let inner = BaseClient::new(stores, threads, DmRoomDefinition::default());
        #[cfg_attr(
            target_family = "wasm",
            expect(
                clippy::arc_with_non_send_sync,
                reason = "the browser runs on one thread; BaseClient holds JS handles that are not Send, while natively the Arc is shared between tasks"
            )
        )]
        let ours = Arc::new(inner.clone());
        self.inner = Some(Arc::downgrade(&ours));
        let client = builder
            .base_client(inner)
            .cross_process_store_config(CrossProcessLockConfig::SingleProcess)
            .build()
            .await?;
        // The client owns this copy, too: it goes with the client's handlers, so the end
        // of the client is the end of it. (The handler has nothing else to do.)
        client.add_event_handler(move |_: ToDeviceKeyVerificationDoneEvent| {
            let _owned = &ours;
            std::future::ready(())
        });
        Ok((client, self))
    }

    /// Has the SDK take note once more that the other side is done with the verification
    /// `request`, which it did when that was said. For a `done` that came before the
    /// confirmation it belongs after: both are sent at the same moment by a device that
    /// gets our confirmation while its own is on the way, and may arrive in either order.
    /// The SDK (0.21) then calls the request done and lets the comparison wait for a `done`
    /// for good, and nobody is signed.
    ///
    /// It is the SDK that decides what follows: this does nothing before the other side's
    /// confirmation has come and fits the keys that were compared. `false` where there is
    /// nothing to say again, or no way to.
    pub(super) async fn done_again(&self, request: &VerificationRequest) -> bool {
        if !request.is_done() {
            return false;
        }
        let (user, flow) = (request.other_user_id(), request.flow_id());
        match request.room_id() {
            Some(room) => self.say_done(room, user, flow).await,
            None => self.device_says_done(user, flow).await,
        }
    }

    /// The same between two devices of one account, whose messages go from device to device
    /// and not through a room. The SDK takes those in only as part of a sync's answer, so it
    /// gets one with nothing else in it, by its way for a sync that tells changes only (MSC4186,
    /// as ours is): that no one-time keys are counted there means that nothing is new of them,
    /// and not that they are used up.
    async fn device_says_done(&self, user: &UserId, flow: &str) -> bool {
        let Some(inner) = self.inner.as_ref().and_then(Weak::upgrade) else {
            return false;
        };
        let machine = inner.olm_machine().await;
        let (Some(machine), Some(done)) = (machine.as_ref(), device_done(user, flow)) else {
            return false;
        };
        let changes = EncryptionSyncChanges {
            to_device_events: vec![done],
            changed_devices: &DeviceLists::new(),
            one_time_keys_counts: &BTreeMap::new(),
            unused_fallback_keys: None,
            next_batch_token: None,
        };
        let taken = machine.receive_sync_changes_msc4186(changes, &inner.decryption_settings);
        if let Err(err) = taken.await {
            tracing::warn!(why = %crate::logsafe::kind_any(&err.into()), "could not take in a step of a verification");
        }
        true
    }

    /// Tells the SDK that the server has no one-time keys of this device: it keeps that in its
    /// store, makes new ones, and sends them with the encryption sync's next request. It
    /// believes the last number it heard, and a server that forgot the device need not say by
    /// itself that there are none.
    pub(super) async fn no_one_time_keys_left(&self) {
        let Some(inner) = self.inner.as_ref().and_then(Weak::upgrade) else {
            return;
        };
        let machine = inner.olm_machine().await;
        let Some(machine) = machine.as_ref() else {
            return;
        };
        // (Named: a kind that is not is no news to the SDK.)
        let none = BTreeMap::from([(OneTimeKeyAlgorithm::SignedCurve25519, UInt::from(0u32))]);
        let changes = EncryptionSyncChanges {
            to_device_events: Vec::new(),
            changed_devices: &DeviceLists::new(),
            one_time_keys_counts: &none,
            unused_fallback_keys: None,
            next_batch_token: None,
        };
        let taken = machine.receive_sync_changes_msc4186(changes, &inner.decryption_settings);
        if let Err(err) = taken.await {
            tracing::warn!(why = %crate::logsafe::kind_any(&err.into()), "could not count this device's one-time keys");
        }
    }

    async fn say_done(&self, room: &RoomId, user: &UserId, flow: &str) -> bool {
        match done(room, user, flow) {
            Some(event) => self.take_in(&event).await,
            None => false,
        }
    }

    /// Has the SDK take in a message of a verification in a room, which it does by itself
    /// only when the sync brings one it can read, from a device it knows. `false` where
    /// there is no way to.
    pub(super) async fn take_in(&self, event: &AnyMessageLikeEvent) -> bool {
        let Some(inner) = self.inner.as_ref().and_then(Weak::upgrade) else {
            return false;
        };
        let machine = inner.olm_machine().await;
        let Some(machine) = machine.as_ref() else {
            return false;
        };
        if let Err(err) = machine.receive_verification_event(event).await {
            tracing::warn!(why = %crate::logsafe::kind_any(&err.into()), "could not take in a step of a verification");
        }
        true
    }

    /// Ends the verification `flow` with `user` on this device alone, and tells nobody: another
    /// device of ours is in the middle of it, or may still answer. As long as it is open here,
    /// the SDK (0.21) ends it for everybody: together with the next request of theirs, and when
    /// its time is up.
    pub(super) async fn leave(&self, user: &UserId, flow: &str) {
        let Some(inner) = self.inner.as_ref().and_then(Weak::upgrade) else {
            return;
        };
        let machine = inner.olm_machine().await;
        let request = machine
            .as_ref()
            .and_then(|machine| machine.get_verification_request(user, flow));
        if let Some(request) =
            request.filter(|request| !request.is_done() && !request.is_cancelled())
        {
            // What it hands back is the message that would tell them.
            drop(request.cancel());
        }
    }

    /// Has the SDK take note that the user is out of `room`: the room counts as left from then
    /// on, before the sync says so. (`Room::leave` of the SDK does it with this, too.)
    pub(super) async fn room_left(&self, room: &RoomId) {
        let Some(inner) = self.inner.as_ref().and_then(Weak::upgrade) else {
            return;
        };
        if let Err(err) = inner.room_left(room).await {
            tracing::warn!(why = %crate::logsafe::kind(&err), "could not note that a room was left");
        }
    }

    /// The requests of this device to `user` that are still open, by their ids.
    pub(super) async fn asked(&self, user: &UserId) -> Vec<String> {
        let Some(inner) = self.inner.as_ref().and_then(Weak::upgrade) else {
            return Vec::new();
        };
        let machine = inner.olm_machine().await;
        let requests = machine
            .as_ref()
            .map(|machine| machine.get_verification_requests(user));
        requests
            .into_iter()
            .flatten()
            .filter(|request| request.we_started() && !request.is_done() && !request.is_cancelled())
            .map(|request| request.flow_id().as_str().to_owned())
            .collect()
    }

    /// Whether a verification with `user` is going on. The SDK ends it when it is told of
    /// another request of theirs, and that one with it.
    pub(super) async fn verifies(&self, user: &UserId) -> bool {
        let Some(inner) = self.inner.as_ref().and_then(Weak::upgrade) else {
            return false;
        };
        let machine = inner.olm_machine().await;
        machine.as_ref().is_some_and(|machine| {
            machine
                .get_verification_requests(user)
                .iter()
                .any(|request| {
                    // (One nobody answered counts as open in the SDK until its next sync.)
                    !(request.is_done()
                        || request.is_cancelled()
                        || request.is_passive()
                        || request.timed_out())
                })
        })
    }

    /// Decrypts a message of `room` that the sync brought; `None` while its key is missing.
    /// By the rules the sync goes by, and without anything being asked of the server.
    pub(super) async fn read(
        &self,
        room: &RoomId,
        event: &Raw<OriginalSyncRoomEncryptedEvent>,
    ) -> Option<AnyMessageLikeEvent> {
        let inner = self.inner.as_ref().and_then(Weak::upgrade)?;
        let machine = inner.olm_machine().await;
        let read = machine
            .as_ref()?
            .try_decrypt_room_event(event.cast_ref(), room, &inner.decryption_settings)
            .await;
        match read {
            Ok(RoomEventDecryptionResult::Decrypted(read)) => match read.event.deserialize() {
                Ok(AnyTimelineEvent::MessageLike(event)) => Some(event),
                Ok(AnyTimelineEvent::State(_)) | Err(_) => None,
            },
            Ok(RoomEventDecryptionResult::UnableToDecrypt(_)) | Err(_) => None,
        }
    }

    /// Queues fresh `m.secret.request` to-device events for the secrets this device still
    /// lacks (cross-signing private keys, backup decryption key, and the dehydrated-device
    /// pickle key), replacing any already-sent request for the same secret.
    ///
    /// Returns `true` when at least one unsent secret request is waiting in the store after
    /// this call (newly queued or already unsent), so the caller should wake the encryption
    /// sync to send it promptly.
    pub(super) async fn ask_for_missing_secrets(&self, client: &Client) -> bool {
        let Some(inner) = self.inner.as_ref().and_then(Weak::upgrade) else {
            return false;
        };
        let machine = inner.olm_machine().await.clone();
        let Some(machine) = machine else {
            return false;
        };
        let mut queued = match machine.query_missing_secrets_from_other_sessions().await {
            Ok(queued) => queued,
            Err(err) => {
                tracing::warn!(
                    why = %crate::logsafe::kind_any(&err.into()),
                    "could not ask other devices for missing keys"
                );
                false
            }
        };
        // `query_missing_secrets_from_other_sessions` omits the dehydrated-device pickle key
        // that `IdentitiesBeingVerified::request_missing_secrets` asks for at verification.
        if let Some(store) = self.open(client) {
            let unsent = match store.get_unsent_secret_requests().await {
                Ok(unsent) => unsent,
                Err(err) => {
                    tracing::warn!(
                        why = %crate::logsafe::kind_any(&err.into()),
                        "could not read pending key requests"
                    );
                    return queued;
                }
            };
            if unsent
                .iter()
                .any(|req| matches!(req.info, SecretInfo::SecretRequest(_)))
            {
                queued = true;
            }
            let dehydration = SecretName::from(DEHYDRATION_KEY_SECRET_NAME);
            let dehydration_info = SecretInfo::SecretRequest(dehydration);
            let already_unsent = unsent.iter().any(|req| req.info == dehydration_info);
            if !already_unsent
                && matches!(store.load_dehydrated_device_pickle_key().await, Ok(None))
                && let Some(user_id) = client.user_id()
            {
                let request = GossipRequest {
                    request_recipient: user_id.to_owned(),
                    request_id: TransactionId::new(),
                    info: dehydration_info,
                    sent_out: false,
                };
                let changes = Changes {
                    key_requests: vec![request],
                    ..Changes::default()
                };
                match store.save_changes(changes).await {
                    Ok(()) => queued = true,
                    Err(err) => tracing::warn!(
                        why = %crate::logsafe::kind_any(&err.into()),
                        "could not save key request for the stored device"
                    ),
                }
            }
        }
        queued
    }

    /// The SDK's keeper of the keys. (A copy: whoever closes it is not to wait for what is done
    /// with it.)
    async fn machine(&self) -> Option<OlmMachine> {
        let inner = self.inner.as_ref().and_then(Weak::upgrade)?;
        inner.olm_machine().await.clone()
    }

    /// Those whose devices the SDK follows.
    pub(super) async fn followed(&self) -> HashSet<OwnedUserId> {
        match self.machine().await {
            Some(machine) => machine.tracked_users().await.unwrap_or_default(),
            None => HashSet::new(),
        }
    }

    /// Asks the server for the devices of `people`, in requests that are all on their way at
    /// once, and saves each answer that comes by then. `Err`: why one is missing.
    ///
    /// Once the write `fence` has gone up this ends, and saves no answer any more. That is not said
    /// here: whoever asks looks at the fence. It is only given up while an answer is waited for. The
    /// SDK has none in its hands then, and what it has begun to save is saved to the end.
    pub(super) async fn ask_for_devices(
        &self,
        client: &Client,
        people: &[OwnedUserId],
        until: Instant,
        fence: &WentUp,
    ) -> Result<(), logsafe::Why> {
        let Some(machine) = self.machine().await else {
            return Ok(());
        };
        let questions = people.chunks(PEOPLE_AT_ONCE).map(|people| {
            let (id, query) = machine.query_keys_for_users(people.iter().map(|person| &**person));
            let request = assign!(get_keys::v3::Request::new(), {
                device_keys: query.device_keys,
                timeout: Some(OTHER_SERVERS),
            });
            async move { (id, client.send(request).await) }
        });
        let mut answers: FuturesUnordered<_> = questions.collect();
        let mut missing = Ok(());
        loop {
            let answer = tokio::select! {
                // The fence first: an answer that is there at the same time is an old one.
                biased;
                () = fence.until_so() => break,
                answer = rt::timeout_at(until, answers.next()) => answer,
            };
            match answer {
                // (Or it went up on another thread since then.)
                Ok(Some((id, Ok(answer)))) if !fence.is_so() => {
                    if let Err(err) = machine.mark_request_as_sent(&id, &answer).await {
                        missing = Err(logsafe::kind(&err));
                    }
                }
                Ok(Some((_, Err(err)))) => missing = Err(logsafe::kind(&err)),
                Ok(_) => break,
                Err(_) => return Err(logsafe::TIMED_OUT),
            }
        }
        missing
    }

    /// Whether anything still holds the store.
    pub(super) fn is_open(&self) -> bool {
        self.store
            .as_ref()
            .is_some_and(|weak| weak.strong_count() > 0)
    }

    /// The store, for as long as `_client` is borrowed: whoever uses it holds the client
    /// too, so the waits for the client's end see them. `None` where this session has
    /// none of ours (a client built in memory).
    pub(super) fn open<'a>(&self, _client: &'a Client) -> Option<OpenCrypto<'a>> {
        Some(OpenCrypto {
            store: self.store.as_ref()?.upgrade()?,
            client: PhantomData,
        })
    }
}

/// The message in which `user` says that they are done with the verification that the
/// event `flow` in `room` asked for.
fn done(room: &RoomId, user: &UserId, flow: &str) -> Option<AnyMessageLikeEvent> {
    serde_json::from_value(serde_json::json!({
        "type": "m.key.verification.done",
        // Which event it was does not matter here: only what it refers to does.
        "event_id": flow,
        "room_id": room,
        "sender": user,
        "origin_server_ts": MilliSecondsSinceUnixEpoch::now(),
        "content": { "m.relates_to": { "rel_type": "m.reference", "event_id": flow } },
    }))
    .ok()
}

/// The same from device to device, for the verification `flow`.
fn device_done(user: &UserId, flow: &str) -> Option<Raw<AnyToDeviceEvent>> {
    let done = serde_json::json!({
        "type": "m.key.verification.done",
        "sender": user,
        "content": { "transaction_id": flow },
    });
    Raw::from_json_string(done.to_string()).ok()
}

/// The crypto store while it is in use.
pub(super) struct OpenCrypto<'a> {
    store: Arc<DynCryptoStore>,
    client: PhantomData<&'a Client>,
}

impl Deref for OpenCrypto<'_> {
    type Target = DynCryptoStore;

    fn deref(&self) -> &Self::Target {
        self.store.as_ref()
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
pub(super) mod tests {
    use matrix_sdk::authentication::SessionTokens;
    use matrix_sdk::authentication::matrix::MatrixSession;
    use matrix_sdk::config::RequestConfig;
    use matrix_sdk::ruma::api::client::keys::claim_keys::v3::Response as KeysClaimResponse;
    use matrix_sdk::ruma::api::client::keys::get_keys::v3::Response as KeysQueryResponse;
    use matrix_sdk::ruma::api::client::message::send_message_event::v3::Response as Sent;
    use matrix_sdk::ruma::api::client::to_device::send_event_to_device::v3::Response as ToDeviceResponse;
    use matrix_sdk::ruma::events::MessageLikeEventContent;
    use matrix_sdk::ruma::events::key::verification::VerificationMethod;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    use matrix_sdk::ruma::{DeviceId, EventId, device_id, room_id, user_id};
    use matrix_sdk_base::crypto::types::requests::{
        AnyIncomingResponse, AnyOutgoingRequest, OutgoingVerificationRequest, RoomMessageRequest,
    };
    use matrix_sdk_base::crypto::{
        EncryptionSettings, OlmMachine, Sas, SasState, Verification, VerificationRequest as Request,
    };
    use serde_json::{Value, json};

    use super::*;

    pub(in crate::matrix) const FLOW: &str = "$asked:localhost";

    pub(in crate::matrix) fn room() -> &'static RoomId {
        room_id!("!two:localhost")
    }

    /// Someone's device, with what a server has of its keys.
    pub(in crate::matrix) struct Side {
        pub user: &'static UserId,
        machine: OlmMachine,
        published: Value,
        one_time: Value,
    }

    impl Side {
        async fn new(user: &'static UserId, machine: OlmMachine) -> Self {
            let made = machine.bootstrap_cross_signing(false).await.unwrap();
            let upload = made.upload_keys_req.as_ref().unwrap();
            let AnyOutgoingRequest::KeysUpload(keys) = upload.request() else {
                panic!("no upload of the device's keys");
            };
            let device = machine.device_id().as_str();
            let identity = &made.upload_signing_keys_req;
            let published = json!({
                "device_keys": { user: { device: keys.device_keys } },
                "master_keys": { user: identity.master_key },
                "self_signing_keys": { user: identity.self_signing_key },
                "user_signing_keys": { user: identity.user_signing_key },
            });
            Self {
                user,
                one_time: serde_json::to_value(&keys.one_time_keys).unwrap(),
                machine,
                published,
            }
        }

        /// The account's identity was made on another device, and `machine` has not confirmed
        /// it: it only saw it on the server.
        async fn unverified(user: &'static UserId, machine: OlmMachine) -> Self {
            let other = OlmMachine::new(user, device_id!("OTHER")).await;
            let mut published = Self::new(user, other).await.published;
            let waiting = machine.outgoing_requests().await.unwrap();
            let keys = waiting
                .iter()
                .find_map(|waiting| match waiting.request() {
                    AnyOutgoingRequest::KeysUpload(keys) => Some(keys),
                    _ => None,
                })
                .expect("an upload of the device's keys");
            let device = machine.device_id().as_str();
            published["device_keys"][user.as_str()][device] =
                serde_json::to_value(&keys.device_keys).unwrap();
            let side = Self {
                user,
                one_time: serde_json::to_value(&keys.one_time_keys).unwrap(),
                machine,
                published,
            };
            side.meets(&side).await;
            side
        }

        /// The other person, on a device they have not verified.
        pub async fn unverified_them() -> Self {
            let them = user_id!("@them:localhost");
            Self::unverified(them, OlmMachine::new(them, device_id!("THEIRS")).await).await
        }

        /// Asks the server for the keys of `other`.
        pub async fn meets(&self, other: &Side) {
            let (id, _) = self.machine.query_keys_for_users([other.user]);
            let mut answer = KeysQueryResponse::new();
            let keys = |kind: &str| other.published[kind].clone();
            answer.device_keys = serde_json::from_value(keys("device_keys")).unwrap();
            answer.master_keys = serde_json::from_value(keys("master_keys")).unwrap();
            answer.self_signing_keys = serde_json::from_value(keys("self_signing_keys")).unwrap();
            if other.user == self.user {
                answer.user_signing_keys =
                    serde_json::from_value(keys("user_signing_keys")).unwrap();
            }
            self.machine
                .mark_request_as_sent(&id, AnyIncomingResponse::KeysQuery(&answer))
                .await
                .unwrap();
        }

        /// Sends `message` to the room: what the other side gets.
        async fn sends(&self, message: &RoomMessageRequest) -> AnyMessageLikeEvent {
            let sent = Sent::new(EventId::parse("$sent:localhost").unwrap());
            self.machine
                .mark_request_as_sent(&message.txn_id, AnyIncomingResponse::RoomMessage(&sent))
                .await
                .unwrap();
            event(
                self.user,
                &message.content.event_type().to_string(),
                "$sent:localhost",
                serde_json::to_value(&*message.content).unwrap(),
            )
        }

        async fn sends_this(&self, request: OutgoingVerificationRequest) -> AnyMessageLikeEvent {
            match request {
                OutgoingVerificationRequest::InRoom(message) => self.sends(&message).await,
                OutgoingVerificationRequest::ToDevice(_) => panic!("not to the room"),
            }
        }

        /// What the SDK has queued for the room; and whether a signature waits there.
        pub async fn sends_what_waits(&self) -> (Vec<AnyMessageLikeEvent>, bool) {
            let (mut events, mut signature) = (Vec::new(), false);
            for waiting in self.machine.outgoing_requests().await.unwrap() {
                #[expect(clippy::wildcard_enum_match_arm, reason = "the rest is not looked at")]
                match waiting.request() {
                    AnyOutgoingRequest::RoomMessage(message) => {
                        events.push(self.sends(message).await);
                    }
                    AnyOutgoingRequest::SignatureUpload(_) => signature = true,
                    _ => {}
                }
            }
            (events, signature)
        }

        pub async fn gets(&self, event: &AnyMessageLikeEvent) {
            self.machine
                .receive_verification_event(event)
                .await
                .unwrap();
        }

        /// What a server has of this side, for the devices of its own account.
        pub fn known_to_the_account(&self) -> Value {
            self.published.clone()
        }

        /// What a server answers somebody else who asks for the keys of this side.
        pub fn published(&self) -> Value {
            let mut published = self.published.clone();
            published
                .as_object_mut()
                .unwrap()
                .remove("user_signing_keys");
            published
        }

        /// The request to verify each other, for `other`, whom this side meets for it.
        pub async fn asks(&self, other: &Side) -> Value {
            self.meets(other).await;
            let identity = self.machine.get_identity(other.user, None).await.unwrap();
            let identity = identity.and_then(|identity| identity.other()).unwrap();
            let asked =
                identity.verification_request_content(Some(vec![VerificationMethod::SasV1]));
            serde_json::to_value(RoomMessageEventContent::new(asked)).unwrap()
        }

        /// The same, and this side waits for the answer.
        pub async fn asks_for_real(&self, other: &Side) -> (Request, AnyMessageLikeEvent) {
            let asked = self.asks(other).await;
            let identity = self.machine.get_identity(other.user, None).await.unwrap();
            let identity = identity.and_then(|identity| identity.other()).unwrap();
            let methods = Some(vec![VerificationMethod::SasV1]);
            let request =
                identity.request_verification(room(), <&EventId>::try_from(FLOW).unwrap(), methods);
            (request, event(self.user, "m.room.message", FLOW, asked))
        }

        /// Gets the request `asked` of `other` and accepts it: the kind and content of the
        /// answer.
        pub async fn accepts(&self, other: &Side, asked: &AnyMessageLikeEvent) -> (String, Value) {
            self.meets(other).await;
            self.gets(asked).await;
            let request = self
                .machine
                .get_verification_request(other.user, FLOW)
                .unwrap();
            let ready = request
                .accept_with_methods(vec![VerificationMethod::SasV1])
                .unwrap();
            let OutgoingVerificationRequest::InRoom(ready) = ready else {
                panic!("not to the room");
            };
            let content = serde_json::to_value(&*ready.content).unwrap();
            (ready.content.event_type().to_string(), content)
        }

        /// Writes in the room for the first time, for `other`: the key, which goes from
        /// device to device, and the message, as the sync brings them.
        pub async fn writes_first(
            &self,
            other: &Side,
            id: &str,
            kind: &str,
            content: Value,
        ) -> (Value, Value) {
            self.meets(other).await;
            let users = || std::iter::once(other.user);
            let (claim, _) = self
                .machine
                .get_missing_sessions(users())
                .await
                .unwrap()
                .unwrap();
            let (key_id, key) = other.one_time.as_object().unwrap().iter().next().unwrap();
            let device = other.machine.device_id().as_str();
            let keys = json!({ other.user: { device: { key_id: key } } });
            let claimed = KeysClaimResponse::new(serde_json::from_value(keys).unwrap());
            self.machine
                .mark_request_as_sent(&claim, AnyIncomingResponse::KeysClaim(&claimed))
                .await
                .unwrap();
            let shared = self
                .machine
                .share_room_key(room(), users(), EncryptionSettings::default())
                .await
                .unwrap();
            let shared = shared.first().expect("a key for them");
            let sent = ToDeviceResponse::new();
            self.machine
                .mark_request_as_sent(&shared.txn_id, AnyIncomingResponse::ToDevice(&sent))
                .await
                .unwrap();
            let key = json!({
                "type": shared.event_type,
                "sender": self.user,
                "content": shared.messages[other.user].values().next().unwrap(),
            });
            let content = Raw::from_json_string(content.to_string()).unwrap();
            let message = self
                .machine
                .encrypt_room_event_raw(room(), kind, &content)
                .await
                .unwrap();
            let message = json!({
                "type": "m.room.encrypted",
                "event_id": id,
                "sender": self.user,
                "origin_server_ts": MilliSecondsSinceUnixEpoch::now(),
                "content": message.content,
            });
            (key, message)
        }

        /// Begins the comparison that this side said yes to: what `other` gets.
        pub async fn begins(&self, other: &Side) -> AnyMessageLikeEvent {
            let request = self.machine.get_verification_request(other.user, FLOW);
            let (_, start) = request.unwrap().start_sas().await.unwrap().unwrap();
            self.sends_this(start).await
        }

        /// Agrees to the comparison that `other` began, if it is that one which counts here:
        /// what `other` gets.
        pub async fn agrees(&self, other: &Side) -> Option<AnyMessageLikeEvent> {
            let accepted = self.sas_with(other).accept()?;
            Some(self.sends_this(accepted).await)
        }

        fn sas_with(&self, other: &Side) -> Sas {
            match self.machine.get_verification(other.user, FLOW) {
                Some(Verification::SasV1(sas)) => *sas,
                Some(_) | None => panic!("no comparison"),
            }
        }

        /// Whether this side trusts the device of `other`: what the SDK notes at once when
        /// a verification is over. (That it trusts the person as well, it takes from the
        /// server, once that shows the signature.)
        pub async fn trusts(&self, other: &Side) -> bool {
            let device = other.machine.device_id();
            let device = self.machine.get_device(other.user, device, None).await;
            device.unwrap().unwrap().is_locally_trusted()
        }
    }

    pub(in crate::matrix) fn event(
        sender: &UserId,
        kind: &str,
        id: &str,
        content: Value,
    ) -> AnyMessageLikeEvent {
        serde_json::from_value(json!({
            "type": kind,
            "event_id": id,
            "room_id": room(),
            "sender": sender,
            "origin_server_ts": MilliSecondsSinceUnixEpoch::now(),
            "content": content,
        }))
        .unwrap()
    }

    /// The only one there is.
    fn only(mut events: Vec<AnyMessageLikeEvent>) -> AnyMessageLikeEvent {
        assert_eq!(events.len(), 1, "{events:?}");
        events.remove(0)
    }

    /// Two people whose devices have got as far as the emoji, with the messages carried
    /// from one to the other by hand. Ours is a client as this app builds it.
    pub(in crate::matrix) struct Two {
        pub client: Client,
        pub handle: CryptoHandle,
        pub ours: Side,
        pub theirs: Side,
        their_sas: Sas,
    }

    /// There is no server.
    pub(in crate::matrix) async fn up_to_the_emoji() -> Two {
        up_to_the_emoji_at("http://127.0.0.1:1").await
    }

    /// Our side at `server`: a client as this app builds it, which knows nobody yet.
    pub(in crate::matrix) async fn ours_at(server: &str) -> (Client, CryptoHandle, Side) {
        let me = user_id!("@me:localhost");
        let (client, handle, machine) = client_at(server, me, device_id!("OURS")).await;
        let ours = Side::new(me, machine).await;
        (client, handle, ours)
    }

    /// The same, but this device is not verified.
    pub(in crate::matrix) async fn ours_unverified() -> (Client, CryptoHandle, Side) {
        let me = user_id!("@me:localhost");
        let (client, handle, machine) =
            client_at("http://127.0.0.1:1", me, device_id!("OURS")).await;
        let ours = Side::unverified(me, machine).await;
        (client, handle, ours)
    }

    /// A client as this app builds it, just logged in as `user`: its account may have an
    /// identity, this device has no keys of it. With the machine inside.
    pub(in crate::matrix) async fn client_at(
        server: &str,
        user: &UserId,
        device: &DeviceId,
    ) -> (Client, CryptoHandle, OlmMachine) {
        let (store, handle) =
            CryptoHandle::share(matrix_sdk_base::crypto::store::MemoryStore::new());
        let stores = StoreConfig::new(CrossProcessLockConfig::SingleProcess).crypto_store(store);
        client_on(stores, handle, server, user, device).await
    }

    /// The same, on `stores`, among them the crypto store `handle` came with.
    pub(in crate::matrix) async fn client_on(
        stores: StoreConfig,
        handle: CryptoHandle,
        server: &str,
        user: &UserId,
        device: &DeviceId,
    ) -> (Client, CryptoHandle, OlmMachine) {
        let builder = Client::builder()
            .homeserver_url(server)
            .request_config(RequestConfig::new().disable_retry());
        let (client, handle) = handle.build(builder, stores).await.unwrap();
        client.restore_session(session(user, device)).await.unwrap();
        let inner = handle.inner.as_ref().and_then(Weak::upgrade).unwrap();
        let machine = inner.olm_machine().await.clone().unwrap();
        (client, handle, machine)
    }

    /// The login of `user` on `device`.
    pub(in crate::matrix) fn session(user: &UserId, device: &DeviceId) -> matrix_sdk::AuthSession {
        matrix_sdk::AuthSession::Matrix(MatrixSession {
            meta: matrix_sdk::SessionMeta {
                user_id: user.to_owned(),
                device_id: device.to_owned(),
            },
            tokens: SessionTokens {
                access_token: "token".into(),
                refresh_token: None,
            },
        })
    }

    /// The other person.
    pub(in crate::matrix) async fn them() -> Side {
        them_on("THEIRS").await
    }

    /// The same, on the device `device`, and with an identity made there.
    pub(in crate::matrix) async fn them_on(device: &str) -> Side {
        let them = user_id!("@them:localhost");
        Side::new(them, OlmMachine::new(them, device.into()).await).await
    }

    /// Somebody else, whose name is `user`.
    pub(in crate::matrix) async fn person(user: &'static UserId) -> Side {
        Side::new(user, OlmMachine::new(user, device_id!("THEIRS")).await).await
    }

    pub(in crate::matrix) async fn up_to_the_emoji_at(server: &str) -> Two {
        up_to_the_emoji_of(ours_at(server).await).await
    }

    pub(in crate::matrix) async fn up_to_the_emoji_of(ours: (Client, CryptoHandle, Side)) -> Two {
        up_to_the_emoji_with(ours, them().await).await
    }

    pub(in crate::matrix) async fn up_to_the_emoji_with(
        (client, handle, ours): (Client, CryptoHandle, Side),
        theirs: Side,
    ) -> Two {
        let (me, them) = (ours.user, theirs.user);
        ours.meets(&theirs).await;
        theirs.meets(&ours).await;

        // They ask, we accept, they begin, we agree, and both get the other's key.
        let sas = || vec![VerificationMethod::SasV1];
        let identity = theirs.machine.get_identity(me, None).await.unwrap();
        let identity = identity.and_then(|identity| identity.other()).unwrap();
        let asked = identity.verification_request_content(Some(sas()));
        let asked = serde_json::to_value(RoomMessageEventContent::new(asked)).unwrap();
        let their_request =
            identity.request_verification(room(), <&EventId>::try_from(FLOW).unwrap(), Some(sas()));
        ours.gets(&event(them, "m.room.message", FLOW, asked)).await;
        let request = ours.machine.get_verification_request(them, FLOW).unwrap();
        let ready = request.accept_with_methods(sas()).unwrap();
        theirs.gets(&ours.sends_this(ready).await).await;
        let (their_sas, start) = their_request.start_sas().await.unwrap().unwrap();
        ours.gets(&theirs.sends_this(start).await).await;
        let sas = ours.sas_with(&theirs);
        let accepted = sas.accept().unwrap();
        theirs.gets(&ours.sends_this(accepted).await).await;
        ours.gets(&only(theirs.sends_what_waits().await.0)).await;
        theirs.gets(&only(ours.sends_what_waits().await.0)).await;
        assert!(sas.emoji().is_some() && sas.emoji() == their_sas.emoji());
        Two {
            client,
            handle,
            ours,
            theirs,
            their_sas,
        }
    }

    impl Two {
        /// They say that they are done, out of turn.
        pub async fn they_are_done_already(&self) {
            let done = done(room(), self.theirs.user, FLOW).unwrap();
            self.ours.gets(&done).await;
        }

        /// Both people press "they match" at the same moment: the other device gets our
        /// confirmation while its own is on the way, and its `done` overtakes that. Their
        /// confirmation is still to come: it is handed back.
        pub async fn their_done_comes_first(&self) -> AnyMessageLikeEvent {
            let (ours, theirs) = (&self.ours, &self.theirs);
            let sas = ours.sas_with(theirs);
            let our_mac = sas.confirm().await.unwrap().0.remove(0);
            let their_mac = self.their_sas.confirm().await.unwrap().0.remove(0);
            theirs.gets(&ours.sends_this(our_mac).await).await;
            ours.gets(&only(theirs.sends_what_waits().await.0)).await;
            theirs.sends_this(their_mac).await
        }
    }

    /// Without [`CryptoHandle::say_done`] our side waits for a `done` for good (which is
    /// what the SDK does, see `still_stuck`), and nobody is signed.
    #[tokio::test]
    async fn a_done_that_overtook_the_confirmation_still_completes_the_verification() {
        let two = up_to_the_emoji().await;
        let their_mac = two.their_done_comes_first().await;
        let (ours, theirs, handle) = (&two.ours, &two.theirs, &two.handle);
        let them = theirs.user;
        let sas = ours.sas_with(theirs);
        let request = ours.machine.get_verification_request(them, FLOW).unwrap();
        assert!(request.is_done(), "the SDK calls the request done");
        assert!(matches!(sas.state(), SasState::Confirmed));

        // Too early to say it again: their confirmation is not here, so nothing is signed.
        assert!(handle.say_done(room(), them, FLOW).await);
        assert!(!sas.is_done() && !ours.trusts(theirs).await);

        ours.gets(&their_mac).await;
        let (our_done, signature) = ours.sends_what_waits().await;
        theirs.gets(&only(our_done)).await;
        let still_stuck = !sas.is_done() && !signature && !ours.trusts(theirs).await;
        assert!(
            still_stuck,
            "the SDK completes it by itself now: this can go"
        );

        assert!(handle.say_done(room(), them, FLOW).await);
        assert!(sas.is_done());
        assert!(ours.trusts(theirs).await);
        let signature = ours.sends_what_waits().await.1;
        assert!(signature, "no signature waits to be sent");
        // The other side was never in trouble; and once more changes nothing.
        assert!(two.their_sas.is_done() && theirs.trusts(ours).await);
        assert!(handle.say_done(room(), them, FLOW).await);
        assert!(sas.is_done() && !sas.is_cancelled());

        // The inner client goes with the client.
        let Two { client, handle, .. } = two;
        drop(client);
        let gone = async {
            while handle.say_done(room(), them, FLOW).await {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        let gone = tokio::time::timeout(std::time::Duration::from_secs(5), gone).await;
        assert!(gone.is_ok(), "something else holds the inner client");
    }

    #[test]
    fn the_message_is_one_the_sdk_takes() {
        let user = user_id!("@them:localhost");
        let event = done(room(), user, FLOW).expect("a message");
        let AnyMessageLikeEvent::KeyVerificationDone(event) = event else {
            panic!("{event:?}");
        };
        let event = event.as_original().expect("not redacted").clone();
        assert_eq!(event.content.relates_to.event_id, FLOW);
        assert_eq!((&*event.sender, &*event.room_id), (user, room()));
        // An id that is none makes no message.
        assert!(done(room(), user, "no event").is_none());
    }
}
