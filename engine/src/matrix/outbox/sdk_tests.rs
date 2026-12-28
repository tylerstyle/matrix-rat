//! What the rules rest on: how the send queues of matrix-sdk behave, seen at a stand-in server.
//!
//! The rules in [`super::rules`] know nothing of the SDK, and their tests cannot say whether the
//! SDK does what they count on. That is what these tests are for. **If one of them goes red after
//! an update of the SDK, the rules have to be looked at again, and with them whoever turns the
//! switches.** To make the test fit what the SDK does now is not enough: a message may be sent too
//! early then, or never.
//!
//! What is counted on:
//!
//! - There is a switch for all rooms, and each room has its own. While the one for all is off, a
//!   room stays off that is opened for the first time, and so does what waits from before a start.
//!   One room can be switched on by itself all the same, and only that one sends.
//! - The switch for all, turned off (again), turns off a room that is on.
//! - A failure that may pass turns off the room it happened in, and no other.
//! - Behind a message that the server refused nothing goes, whatever is switched, until somebody
//!   tries that one again or throws it away.
//! - Some things that are to be sent come into being without any news: an edit of a message that
//!   was on its way when it was changed, and the second part of a file. So whether a room has
//!   something to send is asked of the store, and not worked out from the news.
//! - All else that a user writes is told on one channel for all rooms ([`ways`]). It holds a few
//!   news only, and a listener that does not keep up is told how many it missed.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
use tokio::sync::broadcast::{self, error::RecvError};

use crate::matrix::rooms::tests::fake_client_with_cache;
use crate::matrix::spaces::fake;
use crate::upload::tests::Scratch;

mod ways;

const HERE: &str = "!here:localhost";
const THERE: &str = "!there:localhost";
const ELSEWHERE: &str = "!elsewhere:localhost";
const ROOMS: [&str; 5] = [
    HERE,
    THERE,
    ELSEWHERE,
    "!fourth:localhost",
    "!fifth:localhost",
];

/// Long enough for something that is not to happen: what goes is with the server in a few
/// milliseconds.
const QUIET: Duration = Duration::from_millis(400);
/// Long enough for something that is to happen, also on a busy machine.
const LONG: Duration = Duration::from_secs(20);

/// What the server does with something of ours that has a certain word in it.
#[derive(Clone)]
enum Does {
    /// It has no time for it (503). The SDK takes that as passing.
    Busy,
    /// It does not want it (403).
    Refuses,
    /// It takes it, and answers when there is a permit.
    Holds(Arc<Semaphore>),
}

type Planned = Arc<Mutex<BTreeMap<&'static str, Does>>>;

/// A server with five rooms, not encrypted. `events` are the latest ones in [`HERE`]. It can be asked
/// for these, and for what it took itself: the SDK does so before it sends an edit.
async fn server(events: Vec<Value>, planned: Planned) -> fake::Server {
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
    fake::Server::answering(json!({ "join": rooms }), Box::new(answer)).await
}

/// Whether the request brings something of ours into a room.
fn writes(request: &fake::Request) -> bool {
    let path = request.path.as_str();
    request.method == "PUT" && (path.contains("/send/") || path.contains("/redact/"))
}

/// What one of the news of a send queue says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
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

fn what(update: &RoomSendQueueUpdate) -> What {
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
fn number(update: &RoomSendQueueUpdate) -> OwnedTransactionId {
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
struct Stage {
    server: fake::Server,
    client: Client,
    planned: Planned,
    /// The channel for all rooms.
    news: broadcast::Receiver<SendQueueUpdate>,
}

impl Stage {
    async fn new() -> Self {
        Self::with(vec![]).await
    }

    /// With these events in [`HERE`].
    async fn with(events: Vec<Value>) -> Self {
        let planned = Planned::default();
        let server = server(events, planned.clone()).await;
        let client = fake_client_with_cache(&server.url).await;
        Self::of(server, client, planned).await
    }

    async fn of(server: fake::Server, client: Client, planned: Planned) -> Self {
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
    fn plan(&self, word: &'static str, does: Does) {
        self.planned.lock().unwrap().insert(word, does);
    }

    /// The server holds back its answer to what has `word` in it, until there is a permit.
    fn holds(&self, word: &'static str) -> Arc<Semaphore> {
        let permits = Arc::new(Semaphore::new(0));
        self.plan(word, Does::Holds(permits.clone()));
        permits
    }

    /// The server takes everything from now on.
    fn takes_all(&self) {
        self.planned.lock().unwrap().clear();
    }

    fn queue(&self, room: &str) -> RoomSendQueue {
        queue(&self.client, room)
    }

    fn switch(&self, room: &str, on: bool) {
        self.queue(room).set_enabled(on);
    }

    fn is_on(&self, room: &str) -> bool {
        self.queue(room).is_enabled()
    }

    async fn write(&self, room: &str, words: &str) -> SendHandle {
        self.queue(room).send(text(words)).await.unwrap()
    }

    /// What the server was asked to take in `room`, in order, whether it took it or not.
    fn asked(&self, room: &str) -> Vec<String> {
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
    fn has_come(&self, word: &str) -> bool {
        let requests = self.server.requests();
        requests.iter().any(|request| request.body.contains(word))
    }

    /// The server was asked to take these in `room`, and nothing else, also a moment later.
    async fn only_these_go(&self, room: &str, words: &[&str]) {
        let came = || self.asked(room).len() >= words.len();
        until(&format!("{words:?} went"), came).await;
        tokio::time::sleep(QUIET).await;
        assert_eq!(self.asked(room), words);
    }

    /// The next one of the news, which is about `room`.
    async fn told(&mut self, room: &str) -> (What, OwnedTransactionId) {
        let next = tokio::time::timeout(LONG, self.news.recv()).await;
        let next = next.expect("nothing is told").expect("nothing is missed");
        assert_eq!(next.room_id, room);
        (what(&next.update), number(&next.update))
    }

    /// The next `n` of the news, which are about `room`.
    async fn all_told(&mut self, room: &str, n: usize) -> Vec<What> {
        let mut all = Vec::new();
        for _ in 0..n {
            all.push(self.told(room).await.0);
        }
        all
    }

    /// What else is told, after a moment.
    async fn also_told(&mut self) -> Vec<What> {
        tokio::time::sleep(QUIET).await;
        let mut all = Vec::new();
        while let Ok(next) = self.news.try_recv() {
            all.push(what(&next.update));
        }
        all
    }

    /// How much the store has that is to be sent in `room`.
    async fn stored(&self, room: &str) -> usize {
        let room = <&RoomId>::try_from(room).unwrap();
        let store = self.client.state_store();
        store.load_send_queue_requests(room).await.unwrap().len()
    }
}

fn queue(client: &Client, room: &str) -> RoomSendQueue {
    let room = <&RoomId>::try_from(room).unwrap();
    client.get_room(room).unwrap().send_queue()
}

fn text(words: &str) -> AnyMessageLikeEventContent {
    RoomMessageEventContent::text_plain(words).into()
}

async fn until(what: &str, ready: impl Fn() -> bool) {
    let ready = async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let came = tokio::time::timeout(LONG, ready).await;
    came.unwrap_or_else(|_| panic!("it did not come to this: {what}"));
}

/// Also not when the SDK is told to go on where something waits, or when it is switched off again.
#[tokio::test(flavor = "multi_thread")]
async fn with_the_switch_for_all_off_nothing_is_sent_and_nothing_begins_by_itself() {
    let stage = Stage::new().await;
    stage.write(HERE, "here").await;
    stage.write(THERE, "there").await;
    let all = stage.client.send_queue();
    all.respawn_tasks_for_rooms_with_unsent_requests().await;
    all.set_enabled(false).await;
    for room in [HERE, THERE] {
        stage.only_these_go(room, &[]).await;
        assert!(!stage.is_on(room));
    }
    // (They would have gone.)
    all.set_enabled(true).await;
    stage.only_these_go(HERE, &["here"]).await;
    stage.only_these_go(THERE, &["there"]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_room_that_is_switched_on_sends_while_all_others_stay_off() {
    let mut stage = Stage::new().await;
    stage.write(HERE, "one").await;
    stage.write(THERE, "one there").await;
    assert_eq!(stage.told(HERE).await.0, What::New);
    assert_eq!(stage.told(THERE).await.0, What::New);
    stage.switch(HERE, true);
    assert_eq!(stage.told(HERE).await.0, What::Sent);
    // It stays on for what is written then.
    stage.write(HERE, "two").await;
    assert_eq!(stage.all_told(HERE, 2).await, [What::New, What::Sent]);
    // Nobody had opened this one yet.
    stage.write(ELSEWHERE, "one elsewhere").await;

    stage.only_these_go(HERE, &["one", "two"]).await;
    stage.only_these_go(THERE, &[]).await;
    stage.only_these_go(ELSEWHERE, &[]).await;
    assert!(!stage.client.send_queue().is_enabled(), "it is off for all");
    assert!(stage.is_on(HERE) && !stage.is_on(THERE) && !stage.is_on(ELSEWHERE));
}

/// The rooms are known from the store then, and nobody has opened any of them.
#[tokio::test(flavor = "multi_thread")]
async fn what_waits_from_before_a_start_goes_only_in_the_room_that_is_switched_on() {
    let scratch = Scratch::new("waits-over-a-start");
    let stores = scratch.0.join("stores");
    let planned = Planned::default();
    let server = server(vec![], planned.clone()).await;
    let client = fake::client_with_databases(&server, &stores).await;
    client.send_queue().set_enabled(false).await;
    for room in [HERE, THERE] {
        queue(&client, room).send(text("before")).await.unwrap();
    }
    drop(client);

    let client = fake::client_with_databases(&server, &stores).await;
    let mut stage = Stage::of(server, client, planned).await;
    let store = stage.client.state_store();
    let waiting = store.load_rooms_with_unsent_requests().await.unwrap();
    assert_eq!(waiting.len(), 2);
    stage.only_these_go(HERE, &[]).await;
    stage.switch(HERE, true);
    assert_eq!(stage.told(HERE).await.0, What::Sent);
    stage.only_these_go(HERE, &["before"]).await;
    stage.only_these_go(THERE, &[]).await;
}

/// What is on its way arrives all the same.
#[tokio::test(flavor = "multi_thread")]
async fn the_switch_for_all_turns_off_a_room_that_is_on() {
    let mut stage = Stage::new().await;
    let answers = stage.holds("on its way");
    stage.switch(HERE, true);
    stage.write(HERE, "on its way").await;
    stage.write(HERE, "behind it").await;
    until("one is on its way", || stage.has_come("on its way")).await;
    stage.client.send_queue().set_enabled(false).await;
    assert!(!stage.is_on(HERE));

    answers.add_permits(1);
    let told = stage.all_told(HERE, 3).await;
    assert_eq!(told, [What::New, What::New, What::Sent]);
    stage.only_these_go(HERE, &["on its way"]).await;
    stage.switch(HERE, true);
    stage
        .only_these_go(HERE, &["on its way", "behind it"])
        .await;
}

/// The SDK tries by itself first, and then turns the room off. What it does not touch is whether
/// the others are on.
#[tokio::test(flavor = "multi_thread")]
async fn a_failure_that_may_pass_turns_off_that_room_alone_and_it_goes_on_when_it_is_on_again() {
    let mut stage = Stage::new().await;
    stage.plan("fails", Does::Busy);
    stage.write(THERE, "waits there").await;
    assert_eq!(stage.told(THERE).await.0, What::New);
    let number = stage.write(HERE, "fails").await.transaction_id().to_owned();
    stage.write(HERE, "behind it").await;
    assert_eq!(stage.all_told(HERE, 2).await, [What::New, What::New]);
    stage.switch(ELSEWHERE, true);
    stage.switch(HERE, true);
    assert_eq!(stage.told(HERE).await, (What::Fails, number.clone()));
    assert!(!stage.is_on(HERE) && !stage.is_on(THERE));
    assert!(stage.is_on(ELSEWHERE));
    stage.write(ELSEWHERE, "goes elsewhere").await;
    let told = stage.all_told(ELSEWHERE, 2).await;
    assert_eq!(told, [What::New, What::Sent]);

    let tries = stage.asked(HERE);
    assert!(tries.iter().all(|words| words == "fails"), "{tries:?}");
    stage.takes_all();
    stage.only_these_go(HERE, &vec!["fails"; tries.len()]).await;
    assert_eq!(stage.also_told().await, [], "it does not go on by itself");
    stage.switch(HERE, true);
    assert_eq!(stage.told(HERE).await, (What::Sent, number));
    assert_eq!(stage.told(HERE).await.0, What::Sent);
    let mut all = vec!["fails"; tries.len() + 1];
    all.push("behind it");
    stage.only_these_go(HERE, &all).await;
    stage.only_these_go(THERE, &[]).await;
    println!("a failure that may pass: {} tries of the SDK", tries.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn behind_a_refused_message_nothing_goes_until_it_is_tried_again_or_thrown_away() {
    for again in [true, false] {
        let mut stage = Stage::new().await;
        stage.plan("refused", Does::Refuses);
        let refused = stage.write(HERE, "refused").await;
        stage.write(HERE, "behind it").await;
        stage.switch(HERE, true);
        let told = stage.all_told(HERE, 3).await;
        assert_eq!(told, [What::New, What::New, What::Refused]);
        // The room is on all the while, also for what is written later, and being switched off and
        // on does not help it on.
        assert!(stage.is_on(HERE));
        stage.write(HERE, "later").await;
        stage.only_these_go(HERE, &["refused"]).await;
        stage.switch(HERE, false);
        stage.switch(HERE, true);
        stage.only_these_go(HERE, &["refused"]).await;
        assert_eq!(stage.also_told().await, [What::New]);

        stage.takes_all();
        let mut all = vec!["refused"];
        if again {
            refused.unwedge().await.unwrap();
            assert_eq!(stage.told(HERE).await.0, What::Again);
            assert_eq!(stage.told(HERE).await.0, What::Sent);
            all.push("refused");
        } else {
            assert!(refused.abort().await.unwrap());
            assert_eq!(stage.told(HERE).await.0, What::Cancelled);
        }
        assert_eq!(stage.all_told(HERE, 2).await, [What::Sent, What::Sent]);
        all.extend(["behind it", "later"]);
        stage.only_these_go(HERE, &all).await;
    }
}

/// The news of the change came while the message was on its way. That the change is a message of its
/// own now, which waits, is not told.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_is_told_when_a_change_of_a_message_on_its_way_is_to_be_sent_by_itself() {
    let mut stage = Stage::new().await;
    let answers = stage.holds("first words");
    stage.switch(HERE, true);
    let message = stage.write(HERE, "first words").await;
    until("it is on its way", || stage.has_come("first words")).await;
    assert!(message.edit(text("better ones")).await.unwrap());
    stage.switch(HERE, false);
    let told = stage.all_told(HERE, 2).await;
    assert_eq!(told, [What::New, What::Replaced]);

    let number = message.transaction_id().to_owned();
    answers.add_permits(1);
    assert_eq!(stage.told(HERE).await, (What::Sent, number.clone()));
    assert_eq!(stage.also_told().await, []);
    assert_eq!(stage.stored(HERE).await, 1, "the change waits");
    stage.only_these_go(HERE, &["first words"]).await;

    // It has a number that nobody has heard of.
    stage.switch(HERE, true);
    let (sent, its_number) = stage.told(HERE).await;
    assert_eq!(sent, What::Sent);
    assert_ne!(its_number, number);
    stage
        .only_these_go(HERE, &["first words", "better ones"])
        .await;
}

/// The small version goes first, then the file itself, then the message about them. Only the room's
/// own channel tells of the first step.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_is_told_when_the_second_part_of_a_file_is_to_be_sent() {
    let mut stage = Stage::new().await;
    let answers = stage.holds("the small version");
    let (_, mut own) = stage.queue(HERE).subscribe().await.unwrap();
    stage.switch(HERE, true);
    let small = Thumbnail {
        data: b"the small version".to_vec(),
        content_type: mime::IMAGE_PNG,
        height: uint!(3),
        width: uint!(4),
        size: uint!(17),
    };
    let config = AttachmentConfig::new().thumbnail(Some(small));
    let file = b"the whole file".to_vec();
    let sends = stage.queue(HERE);
    let sends = sends.send_attachment("picture.png", mime::IMAGE_PNG, file, config);
    sends.await.unwrap();
    until("it is on its way", || stage.has_come("the small version")).await;
    stage.switch(HERE, false);
    assert_eq!(stage.told(HERE).await.0, What::New);

    answers.add_permits(1);
    assert_eq!(stage.also_told().await, []);
    assert_eq!(stage.stored(HERE).await, 1, "the file itself waits");
    assert!(!stage.has_come("the whole file"));

    stage.switch(HERE, true);
    let told = stage.all_told(HERE, 2).await;
    assert_eq!(told, [What::Replaced, What::Sent]);
    stage.only_these_go(HERE, &["picture.png"]).await;
    let mut also = Vec::new();
    while let Ok(update) = own.try_recv() {
        also.push(what(&update));
    }
    let uploads = also.iter().filter(|what| **what == What::Uploaded);
    assert_eq!(uploads.count(), 2, "{also:?}");
}

/// How many of the news a listener heard, how many it missed, and in how many gaps.
#[derive(Debug, Default)]
struct Heard {
    all: usize,
    missed: usize,
    gaps: usize,
}

/// Listens until `n` were told, and does something else for the time `busy` after each.
async fn hears(mut news: broadcast::Receiver<SendQueueUpdate>, n: usize, busy: Duration) -> Heard {
    let mut heard = Heard::default();
    let listens = async {
        while heard.all + heard.missed < n {
            match news.recv().await {
                Ok(_) => heard.all += 1,
                Err(RecvError::Lagged(missed)) => {
                    heard.missed += usize::try_from(missed).unwrap();
                    heard.gaps += 1;
                }
                Err(RecvError::Closed) => break,
            }
            if !busy.is_zero() {
                tokio::time::sleep(busy).await;
            }
        }
    };
    let _ = tokio::time::timeout(LONG, listens).await;
    heard
}

/// The channel holds 32. Whoever hears of a gap has to ask the store what waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_listener_that_does_not_keep_up_with_a_burst_is_told_how_much_it_missed() {
    const EACH: usize = 40;
    const ALL: usize = EACH * ROOMS.len();
    let stage = Stage::new().await;
    let listen = |busy| {
        let news = stage.client.send_queue().subscribe();
        tokio::spawn(hears(news, 2 * ALL, busy))
    };
    let quick = listen(Duration::ZERO);
    let slow = listen(Duration::from_millis(1));
    let mut asleep = stage.client.send_queue().subscribe();

    let started = Instant::now();
    let writing = ROOMS.map(|room| {
        let queue = stage.queue(room);
        tokio::spawn(async move {
            for n in 0..EACH {
                queue.send(text(&format!("{n}"))).await.unwrap();
            }
        })
    });
    for writes in writing {
        writes.await.unwrap();
    }
    let written = started.elapsed();
    let missed = asleep.recv().await;
    let expected = u64::try_from(ALL - 32).unwrap();
    assert!(
        matches!(missed, Err(RecvError::Lagged(n)) if n == expected),
        "{missed:?}"
    );
    let mut kept = 0;
    while asleep.try_recv().is_ok() {
        kept += 1;
    }
    assert_eq!(kept, 32, "it goes on with the latest");

    let started = Instant::now();
    for room in ROOMS {
        stage.switch(room, true);
    }
    let all_went = || ROOMS.iter().all(|room| stage.asked(room).len() == EACH);
    until("all are sent", all_went).await;
    let sent = started.elapsed();
    for (who, listener) in [("one that only listens", quick), ("busy for 1 ms", slow)] {
        let heard = listener.await.unwrap();
        println!("{ALL} messages, written in {written:?}, sent in {sent:?}: {who}: {heard:?}");
        let told = heard.all + heard.missed;
        assert_eq!(told, 2 * ALL, "one when written, one when sent");
    }
}
