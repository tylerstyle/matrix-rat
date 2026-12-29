//! The stage for the tests of sending: a stand-in server with five rooms, and a client whose switch
//! for all rooms is off.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::attachment::{AttachmentConfig, Thumbnail};
use matrix_sdk::ruma::events::AnyMessageLikeEventContent;
use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
use matrix_sdk::ruma::{OwnedTransactionId, RoomId, uint};
use matrix_sdk::send_queue::{
    LocalEchoContent, RoomSendQueue, RoomSendQueueUpdate, SendHandle, SendQueueUpdate,
};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::sync::broadcast;

use crate::matrix::rooms::tests::fake_client_with_cache;
use crate::matrix::spaces::fake;

pub(super) const HERE: &str = "!here:localhost";
pub(super) const THERE: &str = "!there:localhost";
pub(super) const ELSEWHERE: &str = "!elsewhere:localhost";
pub(super) const ROOMS: [&str; 5] = [
    HERE,
    THERE,
    ELSEWHERE,
    "!fourth:localhost",
    "!fifth:localhost",
];
/// The user was in there once.
pub(super) const LEFT: &str = "!left:localhost";

/// Long enough for something that is not to happen: what goes is with the server in a few
/// milliseconds.
pub(super) const QUIET: Duration = Duration::from_millis(400);
/// Long enough for something that is to happen, also on a busy machine.
pub(super) const LONG: Duration = Duration::from_secs(20);

/// What the server does with something of ours that has a certain word in it.
#[derive(Clone)]
pub(super) enum Does {
    /// It has no time for it (503). The SDK takes that as passing.
    Busy,
    /// It does not want it (403).
    Refuses,
    /// It takes it, and answers when there is a permit.
    Holds(Arc<Semaphore>),
}

pub(super) type Planned = Arc<Mutex<BTreeMap<&'static str, Does>>>;

/// A server with five rooms, not encrypted. `events` are the latest ones in [`HERE`]. It can be asked
/// for these, and for what it took itself: the SDK does so before it sends an edit.
pub(super) async fn server(events: Vec<Value>, planned: Planned) -> fake::Server {
    let mut rooms = json!({});
    for room in ROOMS {
        rooms[room] = fake::joined(false, vec![]);
    }
    rooms[HERE]["timeline"]["events"] = json!(events);
    let sent = AtomicUsize::new(0);
    let took = Mutex::new(Vec::new());
    let answer = move |request: &fake::Request| {
        let path = request.path.as_str();
        if request.method == "GET" && path.contains("/state/m.room.encryption") {
            let none = json!({ "errcode": "M_NOT_FOUND", "error": "not found" });
            return Some(fake::Reply::Status(404, none.to_string()));
        }
        if fake::asks_for_the_limit(request) {
            return Some(fake::Reply::Json(fake::UPLOADS.to_owned()));
        }
        if let Some((_, id)) = path.split_once("/event/") {
            let took = took.lock().unwrap();
            let mut all = events.iter().chain(took.iter());
            let event = all.find(|event| event["event_id"] == id)?;
            return Some(fake::Reply::Json(event.to_string()));
        }
        if let Some((_, about)) = path.split_once("/relations/") {
            let (id, kind) = about.split_once('/').unwrap_or((about, "m.thread"));
            let relates = |event: &&Value| {
                let relation = &event["content"]["m.relates_to"];
                relation["event_id"] == id && relation["rel_type"] == kind
            };
            let chunk: Vec<&Value> = events.iter().filter(relates).collect();
            return Some(fake::Reply::Json(json!({ "chunk": chunk }).to_string()));
        }
        if !writes(request) && !path.ends_with("/upload") {
            return None;
        }
        let n = sent.fetch_add(1, Ordering::SeqCst);
        let id = format!("$sent{n}:localhost");
        if let Some((_, about)) = path.split_once("/send/") {
            let kind = about.split_once('/').map(|(kind, _)| kind);
            let content = serde_json::from_str(&request.body).unwrap_or(Value::Null);
            took.lock().unwrap().push(json!({
                "type": kind, "event_id": id, "sender": fake::ME, "origin_server_ts": 2_000,
                "content": content,
            }));
        }
        let taken = json!({
            "event_id": id,
            "content_uri": format!("mxc://localhost/file{n}"),
        });
        let taken = taken.to_string();
        let planned = planned.lock().unwrap();
        let does = planned
            .iter()
            .find(|(word, _)| request.body.contains(**word));
        Some(match does.map(|(_, does)| does) {
            None => fake::Reply::Json(taken),
            Some(Does::Holds(permits)) => fake::Reply::Held(permits.clone(), taken),
            Some(Does::Busy) => {
                let busy = json!({ "errcode": "M_UNKNOWN", "error": "busy" });
                fake::Reply::Status(503, busy.to_string())
            }
            Some(Does::Refuses) => {
                let refused = json!({ "errcode": "M_FORBIDDEN", "error": "no" });
                fake::Reply::Status(403, refused.to_string())
            }
        })
    };
    let left = json!({ LEFT: { "timeline": { "events": [], "limited": false } } });
    let rooms = json!({ "join": rooms, "leave": left });
    fake::Server::answering(rooms, Box::new(answer)).await
}

/// Whether the request brings something of ours into a room.
pub(super) fn writes(request: &fake::Request) -> bool {
    let path = request.path.as_str();
    request.method == "PUT" && (path.contains("/send/") || path.contains("/redact/"))
}

/// What one of the news of a send queue says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum What {
    /// Something new is to be sent: a message, but also an edit, a vote, or a reaction to a message
    /// that the server has.
    New,
    /// A reaction to a message that is itself still to be sent.
    NewReaction,
    NewDeletion,
    /// It says something else now.
    Replaced,
    Cancelled,
    /// It could not be sent, which may pass.
    Fails,
    Refused,
    /// It is tried again.
    Again,
    Sent,
    /// A part of a file is with the server.
    Uploaded,
}

pub(super) fn what(update: &RoomSendQueueUpdate) -> What {
    match update {
        RoomSendQueueUpdate::NewLocalEvent(echo) => match echo.content {
            LocalEchoContent::Event { .. } => What::New,
            LocalEchoContent::React { .. } => What::NewReaction,
            LocalEchoContent::Redaction { .. } => What::NewDeletion,
        },
        RoomSendQueueUpdate::ReplacedLocalEvent { .. } => What::Replaced,
        RoomSendQueueUpdate::CancelledLocalEvent { .. } => What::Cancelled,
        RoomSendQueueUpdate::SendError {
            is_recoverable: true,
            ..
        } => What::Fails,
        RoomSendQueueUpdate::SendError { .. } => What::Refused,
        RoomSendQueueUpdate::RetryEvent { .. } => What::Again,
        RoomSendQueueUpdate::SentEvent { .. } => What::Sent,
        RoomSendQueueUpdate::MediaUpload { .. } => What::Uploaded,
    }
}

/// The number of the message that one of the news is about.
pub(super) fn number(update: &RoomSendQueueUpdate) -> OwnedTransactionId {
    match update {
        RoomSendQueueUpdate::NewLocalEvent(echo) => echo.transaction_id.clone(),
        RoomSendQueueUpdate::ReplacedLocalEvent { transaction_id, .. }
        | RoomSendQueueUpdate::CancelledLocalEvent { transaction_id }
        | RoomSendQueueUpdate::SendError { transaction_id, .. }
        | RoomSendQueueUpdate::RetryEvent { transaction_id }
        | RoomSendQueueUpdate::SentEvent { transaction_id, .. }
        | RoomSendQueueUpdate::MediaUpload {
            related_to: transaction_id,
            ..
        } => transaction_id.clone(),
    }
}

/// The five rooms of a client whose switch for all rooms is off, as the app leaves it.
pub(super) struct Stage {
    pub(super) server: fake::Server,
    pub(super) client: Client,
    planned: Planned,
    /// The channel for all rooms.
    pub(super) news: broadcast::Receiver<SendQueueUpdate>,
}

impl Stage {
    pub(super) async fn new() -> Self {
        Self::with(vec![]).await
    }

    /// With these events in [`HERE`].
    pub(super) async fn with(events: Vec<Value>) -> Self {
        let planned = Planned::default();
        let server = server(events, planned.clone()).await;
        let client = fake_client_with_cache(&server.url).await;
        Self::of(server, client, planned).await
    }

    pub(super) async fn of(server: fake::Server, client: Client, planned: Planned) -> Self {
        let news = client.send_queue().subscribe();
        client.send_queue().set_enabled(false).await;
        Self {
            server,
            client,
            planned,
            news,
        }
    }

    /// What the server does from now on with what has `word` in it.
    pub(super) fn plan(&self, word: &'static str, does: Does) {
        self.planned.lock().unwrap().insert(word, does);
    }

    /// The server holds back its answer to what has `word` in it, until there is a permit.
    pub(super) fn holds(&self, word: &'static str) -> Arc<Semaphore> {
        let permits = Arc::new(Semaphore::new(0));
        self.plan(word, Does::Holds(permits.clone()));
        permits
    }

    /// The server takes everything from now on.
    pub(super) fn takes_all(&self) {
        self.planned.lock().unwrap().clear();
    }

    pub(super) fn queue(&self, room: &str) -> RoomSendQueue {
        queue(&self.client, room)
    }

    pub(super) fn switch(&self, room: &str, on: bool) {
        self.queue(room).set_enabled(on);
    }

    pub(super) fn is_on(&self, room: &str) -> bool {
        self.queue(room).is_enabled()
    }

    pub(super) async fn write(&self, room: &str, words: &str) -> SendHandle {
        self.queue(room).send(text(words)).await.unwrap()
    }

    /// A picture with a small version of it. These are three things for the server, one after the
    /// other: "the small version", "the whole file", and the message "picture.png".
    pub(super) async fn sends_picture(&self, room: &str) {
        let small = Thumbnail {
            data: b"the small version".to_vec(),
            content_type: mime::IMAGE_PNG,
            height: uint!(3),
            width: uint!(4),
            size: uint!(17),
        };
        let config = AttachmentConfig::new().thumbnail(Some(small));
        let file = b"the whole file".to_vec();
        let queue = self.queue(room);
        let sends = queue.send_attachment("picture.png", mime::IMAGE_PNG, file, config);
        sends.await.unwrap();
    }

    /// What the server was asked to take in `room`, in order, whether it took it or not.
    pub(super) fn asked(&self, room: &str) -> Vec<String> {
        let here = format!("/rooms/{room}/");
        let requests = self.server.requests();
        let written = requests.iter().filter(|request| writes(request));
        written
            .filter(|request| request.path.contains(&here))
            .map(|request| {
                let content: Value = serde_json::from_str(&request.body).unwrap();
                let words = content["m.new_content"]["body"].as_str();
                words.or(content["body"].as_str()).unwrap_or("").to_owned()
            })
            .collect()
    }

    /// Whether the server was sent something with `word` in it.
    pub(super) fn has_come(&self, word: &str) -> bool {
        let requests = self.server.requests();
        requests.iter().any(|request| request.body.contains(word))
    }

    /// The server was asked to take these in `room`, and nothing else, also a moment later.
    pub(super) async fn only_these_go(&self, room: &str, words: &[&str]) {
        let came = || self.asked(room).len() >= words.len();
        until(&format!("{words:?} went"), came).await;
        tokio::time::sleep(QUIET).await;
        assert_eq!(self.asked(room), words);
    }

    /// The next one of the news, which is about `room`.
    pub(super) async fn told(&mut self, room: &str) -> (What, OwnedTransactionId) {
        let next = tokio::time::timeout(LONG, self.news.recv()).await;
        let next = next.expect("nothing is told").expect("nothing is missed");
        assert_eq!(next.room_id, room);
        (what(&next.update), number(&next.update))
    }

    /// The next `n` of the news, which are about `room`.
    pub(super) async fn all_told(&mut self, room: &str, n: usize) -> Vec<What> {
        let mut all = Vec::new();
        for _ in 0..n {
            all.push(self.told(room).await.0);
        }
        all
    }

    /// One message was written into a room that is on, and is sent.
    pub(super) async fn new_and_sent_are_told(&mut self, room: &str) {
        self.told_beside_sent(room, What::New, 1).await;
    }

    /// `this` is told once, and of `sent` messages that they are sent. The SDK wakes the task that
    /// sends before it tells why, so `this` may be told after some of them.
    pub(super) async fn told_beside_sent(&mut self, room: &str, this: What, sent: usize) {
        let told = self.all_told(room, sent + 1).await;
        let count = |what| told.iter().filter(|it| **it == what).count();
        assert_eq!((count(this), count(What::Sent)), (1, sent), "{told:?}");
    }

    /// What else is told, after a moment.
    pub(super) async fn also_told(&mut self) -> Vec<What> {
        tokio::time::sleep(QUIET).await;
        let mut all = Vec::new();
        while let Ok(next) = self.news.try_recv() {
            all.push(what(&next.update));
        }
        all
    }

    /// How much the store has that is to be sent in `room`.
    pub(super) async fn stored(&self, room: &str) -> usize {
        let room = <&RoomId>::try_from(room).unwrap();
        let store = self.client.state_store();
        store.load_send_queue_requests(room).await.unwrap().len()
    }
}

pub(super) fn queue(client: &Client, room: &str) -> RoomSendQueue {
    let room = <&RoomId>::try_from(room).unwrap();
    client.get_room(room).unwrap().send_queue()
}

pub(super) fn text(words: &str) -> AnyMessageLikeEventContent {
    RoomMessageEventContent::text_plain(words).into()
}

pub(super) async fn until(what: &str, ready: impl Fn() -> bool) {
    let ready = async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let came = tokio::time::timeout(LONG, ready).await;
    came.unwrap_or_else(|_| panic!("it did not come to this: {what}"));
}
