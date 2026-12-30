//! What the tests of inviting are played on: a server with Alice, who is signed in to it, and a
//! room of hers, and Bob, whom she invites. It keeps every request, and Bob can get another
//! identity at any moment. Other tests of the worker use it too.

mod goes_out;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
use matrix_sdk::ruma::{DeviceId, RoomId, UserId};
use matrix_sdk::{Client, Room};
use matrix_sdk_base::crypto::OlmMachine;
use matrix_sdk_base::crypto::store::types::DehydratedDeviceKey;
use matrix_sdk_base::crypto::types::requests::AnyOutgoingRequest;
use serde_json::{Value, json};

use super::doubts::{Doubt, doubt};
use super::failures::{Asked, InviteFailed};
use super::past::past_messages;
use super::{PastMessages, PastShared};
use crate::matrix::direct::Door;
use crate::matrix::spaces::fake::{self, Reply, Request};

pub(in crate::matrix) const ROOM: &str = "!rats:localhost";
pub(in crate::matrix) const BOB: &str = "@bob:localhost";
pub(super) const BUDGET: Duration = Duration::from_secs(20);

/// What a server hands out of someone's: their identity with a device it has signed
/// (`/keys/query`), and a key to start talking to that device (`/keys/claim`).
pub(in crate::matrix) struct Keys {
    pub(super) query: Value,
    claim: Value,
}

pub(in crate::matrix) async fn keys_of(user: &str, device: &str) -> Keys {
    let user_id = <&UserId>::try_from(user).unwrap();
    let machine = OlmMachine::new(user_id, <&DeviceId>::from(device)).await;
    identity_made_by(&machine).await
}

/// The identity that this device makes for its owner: a new one each time.
async fn identity_made_by(machine: &OlmMachine) -> Keys {
    let (user, device) = (machine.user_id().as_str(), machine.device_id().as_str());
    let made = machine.bootstrap_cross_signing(true).await.unwrap();
    let upload = made.upload_keys_req.as_ref().unwrap();
    let AnyOutgoingRequest::KeysUpload(keys) = upload.request() else {
        panic!("no upload of the device's keys");
    };
    let mut device_keys = serde_json::to_value(keys.device_keys.as_ref().unwrap()).unwrap();
    // The identity's signature of the device goes up by itself; a server adds it.
    let signed = serde_json::to_value(&made.upload_signatures_req.signed_keys).unwrap();
    let signatures = signed[user][device]["signatures"][user]
        .as_object()
        .unwrap();
    for (key, signature) in signatures {
        device_keys["signatures"][user][key] = signature.clone();
    }
    let one_time = serde_json::to_value(&keys.one_time_keys).unwrap();
    let (key_id, key) = one_time.as_object().unwrap().iter().next().unwrap();
    let identity = &made.upload_signing_keys_req;
    let mut query = json!({
        "device_keys": { user: { device: device_keys } },
        "master_keys": { user: identity.master_key },
        "self_signing_keys": { user: identity.self_signing_key },
    });
    // Shown to its owner only, whose identity is incomplete without it.
    if user == fake::ME {
        query["user_signing_keys"] = json!({ user: identity.user_signing_key });
    }
    Keys {
        query,
        claim: json!({ "one_time_keys": { user: { device: { key_id: key } } } }),
    }
}

/// The same for someone who is logged in nowhere: what the server has is a stored
/// device (MSC3814) of theirs.
async fn stored_keys_of(user: &str) -> Keys {
    let user_id = <&UserId>::try_from(user).unwrap();
    let machine = OlmMachine::new(user_id, <&DeviceId>::from("GONE")).await;
    let made = machine.bootstrap_cross_signing(false).await.unwrap();
    let stored = machine.dehydrated_devices().create().await.unwrap();
    let key = DehydratedDeviceKey::new();
    let upload = stored
        .keys_for_upload("Stored".to_owned(), &key)
        .await
        .unwrap();
    let device = upload.device_id.as_str();
    let one_time = serde_json::to_value(&upload.one_time_keys).unwrap();
    let (key_id, key) = one_time.as_object().unwrap().iter().next().unwrap();
    let identity = &made.upload_signing_keys_req;
    Keys {
        query: json!({
            "device_keys": { user: { device: upload.device_keys } },
            "master_keys": { user: identity.master_key },
            "self_signing_keys": { user: identity.self_signing_key },
        }),
        claim: json!({ "one_time_keys": { user: { device: { key_id: key } } } }),
    }
}

pub(in crate::matrix) fn encryption() -> Value {
    fake::state(
        "m.room.encryption",
        "",
        json!({ "algorithm": "m.megolm.v1.aes-sha2" }),
    )
}

pub(super) fn visibility(shown: &str) -> Value {
    fake::state(
        "m.room.history_visibility",
        "",
        json!({ "history_visibility": shown }),
    )
}

/// [`super::invite`] while no write fence goes up.
pub(in crate::matrix) async fn invite(
    client: &Client,
    room_id: &str,
    user_id: &str,
    asked: Asked,
    share: bool,
    despite: Option<&Doubt>,
    budget: Duration,
) -> Result<PastShared, InviteFailed> {
    let door = Door::default();
    super::invite(
        client, &door, room_id, user_id, asked, share, despite, budget,
    )
    .await
}

pub(super) fn is_invitation(request: &Request) -> bool {
    request.method == "POST" && request.path.ends_with(&format!("/rooms/{ROOM}/invite"))
}

/// The question whether Bob is in the room, or invited.
pub(super) fn is_membership(request: &Request) -> bool {
    request
        .path
        .ends_with(&format!("/rooms/{ROOM}/state/m.room.member/{BOB}"))
}

pub(super) fn is_upload(request: &Request) -> bool {
    request.method == "POST" && request.path.ends_with("/upload") && is_media(request)
}

pub(super) fn is_media(request: &Request) -> bool {
    request.path.contains("/media/")
}

pub(in crate::matrix) fn is_to_device(request: &Request) -> bool {
    request.path.contains("/sendToDevice/")
}

/// The answer to `/members` of [`ROOM`]: these people, with their membership.
pub(in crate::matrix) fn member_list(people: &[(&str, &str)]) -> Value {
    let events: Vec<Value> = people
        .iter()
        .map(|(user, membership)| {
            let content = json!({ "membership": membership });
            let mut event = fake::state("m.room.member", user, content);
            event["room_id"] = json!(ROOM);
            event
        })
        .collect();
    json!({ "chunk": events })
}

pub(in crate::matrix) fn is_members(request: &Request) -> bool {
    request.path.ends_with("/members")
}

pub(in crate::matrix) fn count(server: &fake::Server, which: impl Fn(&Request) -> bool) -> usize {
    server.requests().iter().filter(|r| which(r)).count()
}

pub(super) fn error(status: u16, errcode: &str) -> Reply {
    let body = json!({ "errcode": errcode, "error": "words of the server" });
    Reply::Status(status, body.to_string())
}

/// Alice, signed in to a server where she is in [`ROOM`] with `state`, and where Bob
/// has `bob`'s keys. `first` has the first say on every request.
pub(in crate::matrix) async fn alice_in(
    state: Vec<Value>,
    bob: Option<Keys>,
    first: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static,
) -> (fake::Server, Client, Room) {
    let server = server_of_alice(state, bob, first).await;
    let client = fake::client(&server).await;
    let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
    (server, client, room)
}

pub(super) async fn server_of_alice(
    state: Vec<Value>,
    bob: Option<Keys>,
    first: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static,
) -> fake::Server {
    let invited = Arc::new(AtomicBool::new(false));
    fake::Server::answering(
        json!({ "join": { ROOM: fake::joined(false, state) } }),
        Box::new(move |request| {
            if let Some(reply) = first(request) {
                return Some(reply);
            }
            let path = request.path.as_str();
            let answer = if is_invitation(request) {
                invited.store(true, Ordering::SeqCst);
                json!({})
            } else if is_members(request) {
                let mut members = vec![(fake::ME, "join")];
                if invited.load(Ordering::SeqCst) {
                    members.push((BOB, "invite"));
                }
                member_list(&members)
            } else if is_membership(request) {
                if !invited.load(Ordering::SeqCst) {
                    return Some(error(404, "M_NOT_FOUND"));
                }
                json!({ "membership": "invite" })
            } else if path.ends_with("/keys/query") && request.body.contains(BOB) {
                match &bob {
                    Some(bob) => bob.query.clone(),
                    None => json!({ "device_keys": {} }),
                }
            } else if path.ends_with("/keys/claim") {
                match &bob {
                    Some(bob) => bob.claim.clone(),
                    None => json!({ "one_time_keys": {} }),
                }
            } else if is_upload(request) {
                json!({ "content_uri": "mxc://localhost/keys" })
            } else if path.ends_with("/media/config") {
                json!({ "m.upload.size": 1_000_000 })
            } else if request.method == "PUT" && path.contains("/send/") {
                json!({ "event_id": "$sent" })
            } else if request.method == "GET"
                && (path.contains("/account_data/")
                    || path.ends_with("/room_keys/version")
                    || path.contains("/state/m.room.encryption"))
            {
                return Some(error(404, "M_NOT_FOUND"));
            } else {
                return None;
            };
            Some(Reply::Json(answer.to_string()))
        }),
    )
    .await
}

/// Alice as [`alice_in`], her device verified, in an encrypted room with an open history
/// that has a message in it.
pub(super) async fn alice_with_a_past(
    bob: Option<Keys>,
    first: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static,
) -> (fake::Server, Client, Room) {
    let state = vec![encryption(), visibility("shared")];
    let (server, client, room) = alice_in(state, bob, first).await;
    have_a_past(&client, &room).await;
    assert_eq!(count(&server, is_to_device), 0);
    (server, client, room)
}

pub(super) async fn have_a_past(client: &Client, room: &Room) {
    let encryption = client.encryption();
    encryption.bootstrap_cross_signing(None).await.unwrap();
    say(room, "before").await;
    assert_eq!(
        past_messages(room, &Door::default()).await,
        PastMessages::Shareable
    );
}

pub(in crate::matrix) async fn say(room: &Room, text: &str) {
    room.send(RoomMessageEventContent::text_plain(text))
        .await
        .unwrap();
}

/// Bob's side of a server that hands out one identity of his after the other: `at` says
/// which of `keys`. `quiet`: how many more questions about him it does not answer.
pub(in crate::matrix) struct Bobs {
    pub(super) keys: Vec<Keys>,
    pub(super) at: AtomicUsize,
    pub(super) quiet: AtomicUsize,
    /// He gets the next one as soon as the file with the keys is uploaded, which is
    /// after he was looked at.
    pub(super) next_on_upload: AtomicBool,
}

impl Bobs {
    pub(in crate::matrix) async fn new(count: usize) -> Arc<Self> {
        let mut keys = Vec::new();
        for n in 0..count {
            keys.push(keys_of(BOB, &format!("BOBDEVICE{n}")).await);
        }
        Self::with(keys)
    }

    /// He resets his identity on the one device he has, which stays the same.
    pub(super) async fn on_one_device(count: usize) -> Arc<Self> {
        let bob = <&UserId>::try_from(BOB).unwrap();
        let machine = OlmMachine::new(bob, <&DeviceId>::from("BOBDEVICE")).await;
        let mut keys = Vec::new();
        for _ in 0..count {
            keys.push(identity_made_by(&machine).await);
        }
        Self::with(keys)
    }

    fn with(keys: Vec<Keys>) -> Arc<Self> {
        Arc::new(Self {
            keys,
            at: AtomicUsize::new(0),
            quiet: AtomicUsize::new(0),
            next_on_upload: AtomicBool::new(false),
        })
    }

    pub(in crate::matrix) fn now_has(&self, n: usize) {
        self.at.store(n, Ordering::SeqCst);
    }

    pub(in crate::matrix) fn answer(&self, request: &Request) -> Option<Reply> {
        if is_upload(request) && self.next_on_upload.swap(false, Ordering::SeqCst) {
            self.at.fetch_add(1, Ordering::SeqCst);
        }
        let keys = &self.keys[self.at.load(Ordering::SeqCst)];
        if is_asking_for_bob(request) {
            let one_less = |quiet: usize| quiet.checked_sub(1);
            let quiet = self
                .quiet
                .try_update(Ordering::SeqCst, Ordering::SeqCst, one_less);
            return Some(if quiet.is_ok() {
                Reply::Never
            } else {
                Reply::Json(keys.query.to_string())
            });
        }
        request
            .path
            .ends_with("/keys/claim")
            .then(|| Reply::Json(keys.claim.to_string()))
    }
}

pub(super) fn is_asking_for_bob(request: &Request) -> bool {
    request.path.ends_with("/keys/query") && request.body.contains(BOB)
}

pub(in crate::matrix) async fn meet_bob(client: &Client) {
    let bob = <&UserId>::try_from(BOB).unwrap();
    let met = crate::matrix::direct::identity_now(client, bob).await;
    assert!(met.unwrap().is_some());
}

/// Alice in a room with a past she can share, and Bob, whom she has met with the first
/// of his `count` identities.
pub(super) async fn alice_who_met_bob(count: usize) -> (fake::Server, Client, Room, Arc<Bobs>) {
    let bobs = Bobs::new(count).await;
    let answering = bobs.clone();
    let (server, client, room) =
        alice_with_a_past(None, move |request| answering.answer(request)).await;
    meet_bob(&client).await;
    assert_eq!(doubt(&room, &Door::default(), BOB).await, None);
    (server, client, room, bobs)
}
