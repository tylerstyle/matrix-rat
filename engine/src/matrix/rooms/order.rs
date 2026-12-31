//! What is written in a room goes out in the order it was written in, whatever each piece needs
//! on its way into the send queue: at a stand-in server that notes what comes when.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::send_queue::{LocalEchoContent, SendQueueRoomError};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, broadcast};

use super::tests::{fake_client_with_cache, live_timelines_of, timeline_where};
use crate::format::Outgoing;
use crate::matrix::lanes::Limits;
use crate::matrix::left::testing::BOB;
use crate::matrix::spaces::fake;
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixEventRx};
use crate::model::ItemRef;
use crate::time::Instant;

mod agent;
mod alone;
mod deletion;
mod files;
mod noted;
mod on_a_server;
mod taken_out;
mod went;

const ROOM: &str = "!order:localhost";
/// Another room.
const THERE: &str = "!there:localhost";
/// A room that we are invited to, and have not joined.
const ASKED: &str = "!asked:localhost";
/// A room in which messages are encrypted.
const CLOSED: &str = "!closed:localhost";
/// A message of ours that is not at hand: the user jumps to it. A thread starts there, too.
const OLD: &str = "$old:localhost";
/// The last message in that thread.
const LAST: &str = "$last:localhost";
/// What bob said, in the room and in that thread.
const BOBS: &str = "$bobs:localhost";
const BOBS_THERE: &str = "$there-bob:localhost";
/// A message that the server is asked for and never sends.
const NEVER: &str = "$never:localhost";
/// A message of ours that has come back from the server, and its number in the send queue.
const CAME: (&str, &str) = ("$came:localhost", "m1.2");
const ROUNDS: usize = 20;
/// How long the first of two texts is held right before the send queue: long enough for the second
/// to get there, if it can. (By itself it does so once in some ten or twenty times.)
const HELD: Duration = Duration::from_millis(50);
/// What a message says that the server takes and does not answer until it is let.
const HELD_BACK: &str = "held back";
/// What the server refuses for good says this.
const REFUSED: &str = "refuse this";
/// What the second message of a pair says.
const THEN: &str = "and then this";

struct Stage {
    server: fake::Server,
    timelines: super::Timelines,
    events: MatrixEventRx,
    _watches: (
        tokio::sync::watch::Sender<super::IgnoredSet>,
        tokio::sync::watch::Sender<u64>,
    ),
    /// The messages the server took, in order.
    taken: Arc<Mutex<Vec<String>>>,
    /// Each lets the server answer one message that has [`HELD_BACK`] in it.
    permits: Arc<Semaphore>,
    /// The server knows none of the messages that it is asked for.
    forgets: Arc<AtomicBool>,
    /// What the send queue of the SDK could not do.
    errors: broadcast::Receiver<SendQueueRoomError>,
}

impl Stage {
    async fn new() -> Self {
        Self::with(async |server| fake_client_with_cache(&server.url).await).await
    }

    /// At the server, with the client that `signs_in` makes there.
    async fn with(signs_in: impl AsyncFnOnce(&fake::Server) -> matrix_sdk::Client) -> Self {
        let taken = Arc::new(Mutex::new(Vec::new()));
        let log = taken.clone();
        let permits = Arc::new(Semaphore::new(0));
        let held = permits.clone();
        let forgets = Arc::new(AtomicBool::new(false));
        let is_forgotten = forgets.clone();
        let uploads = AtomicUsize::new(0);
        let answer = move |request: &fake::Request| {
            let path = request.path.as_str();
            if request.method == "GET" && path.contains("/state/m.room.encryption") {
                let none = json!({ "errcode": "M_NOT_FOUND", "error": "not found" });
                return Some(fake::Reply::Status(404, none.to_string()));
            }
            // Of a message from before what the app has loaded.
            let old = super::tests::said(ROOM, OLD, fake::ME, "older", None);
            if path.contains("/context/") {
                let around = json!({
                    "event": old, "events_before": [], "events_after": [], "state": [],
                    "start": "before", "end": "after",
                });
                return Some(fake::Reply::Json(around.to_string()));
            }
            let last = super::tests::said(ROOM, LAST, fake::ME, "the last there", Some(OLD));
            if path.ends_with("/members") {
                let me = fake::state("m.room.member", fake::ME, json!({ "membership": "join" }));
                return Some(fake::Reply::Json(json!({ "chunk": [me] }).to_string()));
            }
            if path.contains("/relations/") {
                return Some(fake::Reply::Json(json!({ "chunk": [last] }).to_string()));
            }
            if path.contains("/event/") && is_forgotten.load(Ordering::SeqCst) {
                let none = json!({ "errcode": "M_NOT_FOUND", "error": "not found" });
                return Some(fake::Reply::Status(404, none.to_string()));
            }
            if path.contains("/event/") {
                if path.contains("never") {
                    return Some(fake::Reply::Never);
                }
                let sent = |id| super::tests::said(ROOM, id, fake::ME, "sent before", None);
                let event = match path {
                    _ if path.contains("last") => last,
                    _ if path.contains("sent1") => sent("$sent1:localhost"),
                    _ if path.contains("came") => sent(CAME.0),
                    _ if path.contains("bobs") => {
                        super::tests::said(ROOM, BOBS, BOB, "what bob said", None)
                    }
                    _ if path.contains("there-bob") => {
                        super::tests::said(ROOM, BOBS_THERE, BOB, "bob too", Some(OLD))
                    }
                    _ => old,
                };
                return Some(fake::Reply::Late(event.to_string()));
            }
            if fake::asks_for_the_limit(request) {
                return Some(fake::Reply::Json(fake::UPLOADS.to_owned()));
            }
            if path.ends_with("/upload") {
                // (Each has an address of its own, as the store of the pictures asks for.)
                let n = uploads.fetch_add(1, Ordering::Relaxed);
                let kept = json!({ "content_uri": format!("mxc://localhost/picture{n}") });
                return Some(fake::Reply::Json(kept.to_string()));
            }
            if path.contains("/redact/") {
                return Some(fake::Reply::Never);
            }
            if request.method != "PUT" || !path.contains("/send/") {
                return None;
            }
            if request.body.contains(REFUSED) {
                let refused = json!({ "errcode": "M_FORBIDDEN", "error": "no" });
                return Some(fake::Reply::Status(403, refused.to_string()));
            }
            let mut log = log.lock().unwrap();
            log.push(request.body.clone());
            let sent = json!({ "event_id": format!("$sent{}:localhost", log.len()) });
            if request.body.contains(HELD_BACK) {
                return Some(fake::Reply::Held(held.clone(), sent.to_string()));
            }
            Some(fake::Reply::Json(sent.to_string()))
        };
        let mut here = fake::joined(false, vec![]);
        let mut came = super::tests::said(ROOM, CAME.0, fake::ME, "came back", None);
        came["unsigned"] = json!({ "transaction_id": CAME.1 });
        here["timeline"]["events"] = json!([came]);
        let encryption = json!({ "algorithm": "m.megolm.v1.aes-sha2" });
        let encryption = fake::state("m.room.encryption", "", encryption);
        let rooms = json!({ "join": {
            ROOM: here,
            THERE: fake::joined(false, vec![]),
            CLOSED: fake::joined(false, vec![encryption]),
        }, "invite": { ASKED: fake::invited(false) } });
        let server = fake::Server::answering(rooms, Box::new(answer)).await;
        let client = signs_in(&server).await;
        let errors = client.send_queue().subscribe_errors();
        let (timelines, events, watches) =
            live_timelines_of(client, &crate::matrix::left::LeftRooms::default());
        Self {
            server,
            timelines,
            events,
            _watches: watches,
            taken,
            permits,
            forgets,
            errors,
        }
    }

    /// [`Self::new`] with the room open.
    async fn open() -> Self {
        let mut stage = Self::new().await;
        stage.timelines.handle(opens()).await;
        timeline_where(&mut stage.events, ROOM, 1, |_| true).await;
        stage
    }

    /// Hands the timelines one command after the other, as the session loop does, and says
    /// whether the server took the second, which is [`THEN`], first.
    async fn overtaken(&mut self, first: MatrixCmd) -> bool {
        self.taken.lock().unwrap().clear();
        self.timelines.handle_in_session(first).await;
        self.timelines.handle_in_session(says(THEN)).await;
        self.second_was_first().await
    }

    async fn second_was_first(&mut self) -> bool {
        self.took(2).await;
        let taken = self.taken.lock().unwrap();
        assert_eq!(taken.iter().filter(|text| text.contains(THEN)).count(), 1);
        taken[0].contains(THEN)
    }

    /// The messages the server took, which are `n` at least. However slow the machine is, one more
    /// comes within twenty seconds, or none comes any more.
    async fn took(&mut self, n: usize) -> Vec<Value> {
        let (mut came, mut since) = (0, Instant::now());
        let mut is_stuck = false;
        while came < n && !is_stuck {
            tokio::time::sleep(Duration::from_millis(5)).await;
            let now = self.taken.lock().unwrap().len();
            if now > came {
                (came, since) = (now, Instant::now());
            }
            is_stuck = since.elapsed() > Duration::from_secs(20);
        }
        if came < n {
            let mut why = Vec::new();
            while let Ok(event) = self.events.try_recv() {
                match event {
                    MatrixEvent::TextNotSent { reason, .. }
                    | MatrixEvent::FilesNotSent { reason, .. }
                    | MatrixEvent::EditNotSent { reason, .. }
                    | MatrixEvent::NotSent(reason)
                    | MatrixEvent::ActionFailed(reason) => why.push(reason),
                    _ => {}
                }
            }
            for request in self.server.requests() {
                let (method, path) = (request.method, request.path);
                eprintln!(
                    "{:?} ago: {method} {path} {}",
                    request.at.elapsed(),
                    request.query
                );
            }
            let how_far = self.how_far().await;
            panic!("not all went out, only {came} of {n}: {why:?}\n{how_far}");
        }
        let taken = self.taken.lock().unwrap();
        let parsed = taken.iter().map(|body| serde_json::from_str(body).unwrap());
        parsed.collect()
    }

    /// How far everything is that is to be sent, and when it last went on: whether the sending is
    /// slow or stands still, and at what.
    async fn how_far(&mut self) -> String {
        let requests = self.server.requests();
        let is_sending =
            |it: &&fake::Request| it.path.ends_with("/upload") || it.path.contains("/send/");
        let steps: Vec<_> = requests.iter().filter(is_sending).collect();
        let pauses = steps.windows(2).map(|two| two[1].at - two[0].at);
        let (longest, last) = (pauses.max(), steps.last().map(|it| it.at.elapsed()));
        let mut said = format!(
            "{} files and messages came, the last {last:?} ago; the longest pause between two was \
             {longest:?}",
            steps.len()
        );
        for room in self.timelines.client.rooms() {
            let queue = room.send_queue();
            let works = if queue.is_enabled() { "on" } else { "off" };
            let waiting = queue.subscribe();
            let waiting = tokio::time::timeout(Duration::from_secs(5), waiting).await;
            let Ok(Ok((waiting, _))) = waiting else {
                let _ = write!(said, "\n{}: the store does not answer", room.room_id());
                continue;
            };
            let _ = write!(
                said,
                "\n{}: the send queue is {works}, {} in it",
                room.room_id(),
                waiting.len()
            );
            for echo in waiting {
                let id = echo.transaction_id;
                let came = steps.iter().find(|it| it.path.contains(id.as_str()));
                let came = came.map(|it| it.at.elapsed());
                let what = match echo.content {
                    LocalEchoContent::Event {
                        serialized_event,
                        send_error,
                        ..
                    } => {
                        let text = serialized_event.raw().0.json().get();
                        format!("{text}, error: {send_error:?}")
                    }
                    LocalEchoContent::React { .. } => "a reaction".to_owned(),
                    LocalEchoContent::Redaction { .. } => "a deletion".to_owned(),
                };
                let _ = write!(said, "\n  {id}, at the server {came:?} ago: {what}");
            }
        }
        while let Ok(error) = self.errors.try_recv() {
            let _ = write!(said, "\nthe send queue had an error: {error:?}");
        }
        said
    }

    /// The next answers on `n` texts and files: the number, and why it was not sent.
    async fn answers(&mut self, n: usize) -> Vec<(u64, Option<String>)> {
        let mut answers = Vec::new();
        while answers.len() < n {
            let next = tokio::time::timeout(Duration::from_secs(20), self.events.recv()).await;
            match next.expect("an answer").expect("the lanes go on") {
                MatrixEvent::TextQueued(send) | MatrixEvent::FilesSent(send) => {
                    answers.push((send, None));
                }
                MatrixEvent::TextNotSent { send, reason }
                | MatrixEvent::FilesNotSent { send, reason } => answers.push((send, Some(reason))),
                _ => {}
            }
        }
        answers
    }

    /// The number of the message that waits to be sent in the room, or in the thread `root`.
    async fn waits(&mut self, root: Option<&str>) -> ItemRef {
        let key = crate::matrix::threads::key(ROOM, root);
        let shown = async {
            loop {
                if let Some(timeline) = self.timelines.cached(&key) {
                    let items = timeline.items().await;
                    let mut items = items.iter().filter_map(|item| item.as_event());
                    if let Some(id) = items.find_map(|item| item.transaction_id()) {
                        return ItemRef::Transaction(id.to_string());
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let shown = tokio::time::timeout(Duration::from_secs(20), shown).await;
        shown.expect("nothing waits to be sent")
    }

    /// Until nothing of the room is in the send queue.
    async fn none_waits(&self) {
        let room = self.timelines.client.get_room(<_>::try_from(ROOM).unwrap());
        let queue = room.unwrap().send_queue();
        let is_out = async {
            while !queue.subscribe().await.unwrap().0.is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let is_out = tokio::time::timeout(Duration::from_secs(20), is_out).await;
        is_out.expect("it is taken out of the send queue");
    }

    /// The user goes to a message from before what is loaded, and sees that part of the room.
    async fn jumps(&mut self) {
        let jumps = MatrixCmd::OpenEvent {
            room_id: ROOM.to_owned(),
            event_id: OLD.to_owned(),
            thread_root: None,
            generation: 2,
        };
        self.timelines.handle(jumps).await;
        let opened = self.timelines.next_opened().await.unwrap();
        self.timelines.on_opened(opened).await;
        let is_there = |all: &[crate::model::Message]| super::tests::message_of(all, OLD).is_some();
        timeline_where(&mut self.events, ROOM, 2, is_there).await;
    }

    /// Whether anything goes out.
    async fn sends(&self, on: bool) {
        self.timelines.client.send_queue().set_enabled(on).await;
    }
}

fn in_thread(command: MatrixCmd) -> MatrixCmd {
    MatrixCmd::InThread {
        root: OLD.to_owned(),
        command: Box::new(command),
    }
}

fn answers(send: u64, to: &str, what: &str) -> MatrixCmd {
    MatrixCmd::Send {
        send,
        room_id: ROOM.to_owned(),
        message: text(what),
        reply_to: Some(to.to_owned()),
    }
}

fn changes(item: ItemRef) -> MatrixCmd {
    MatrixCmd::Edit {
        send: 7,
        room_id: ROOM.to_owned(),
        item,
        message: text("better"),
    }
}

fn deletes(item: ItemRef) -> MatrixCmd {
    MatrixCmd::Redact {
        room_id: ROOM.to_owned(),
        item,
        reason: None,
    }
}

fn opens() -> MatrixCmd {
    MatrixCmd::OpenRoom {
        room_id: ROOM.to_owned(),
        generation: 1,
    }
}

fn text(text: &str) -> Outgoing {
    crate::format::parse(text)
}

fn says(what: &str) -> MatrixCmd {
    MatrixCmd::Send {
        send: 0,
        room_id: ROOM.to_owned(),
        message: text(what),
        reply_to: None,
    }
}

/// As much as fits on two screens, with some words of it in bold.
fn long() -> String {
    "This goes on for a **while**. ".repeat(80)
}

/// Fails if the second of two was ever first, and says how often.
fn never(overtaken: usize) {
    assert_eq!(overtaken, 0, "overtaken {overtaken} times out of {ROUNDS}");
}

/// The first of two texts is long, the second is short, and they are written right after each
/// other (or both waited until the session went on).
#[tokio::test(flavor = "multi_thread")]
async fn a_long_text_goes_out_before_the_short_one_written_after_it() {
    let mut stage = Stage::open().await;
    let mut overtaken = 0;
    for _ in 0..ROUNDS {
        stage.timelines.lanes.hold_next(HELD);
        overtaken += usize::from(stage.overtaken(says(&long())).await);
    }
    never(overtaken);
}

/// The same with two short ones.
#[tokio::test(flavor = "multi_thread")]
async fn a_short_text_goes_out_before_the_one_written_after_it() {
    let mut stage = Stage::open().await;
    let mut overtaken = 0;
    for _ in 0..ROUNDS {
        stage.timelines.lanes.hold_next(HELD);
        overtaken += usize::from(stage.overtaken(says("first this")).await);
    }
    never(overtaken);
}

/// A message that was jumped to is fetched once more for an answer to it, and for an edit of it.
async fn overtaken_after_a_jump(first: impl Fn() -> MatrixCmd) -> usize {
    let mut stage = Stage::open().await;
    stage.jumps().await;
    let mut overtaken = 0;
    for _ in 0..ROUNDS {
        overtaken += usize::from(stage.overtaken(first()).await);
    }
    overtaken
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_goes_out_before_the_text_written_after_it() {
    never(overtaken_after_a_jump(|| answers(0, OLD, "yes")).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edit_goes_out_before_the_text_written_after_it() {
    let edit = || changes(ItemRef::Event(OLD.to_owned()));
    never(overtaken_after_a_jump(edit).await);
}

/// The last message in the thread stands for the thread where nobody knows threads. Only its id is
/// needed for that, and nothing is loaded.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_in_a_thread_goes_out_before_the_text_written_in_the_room_after_it() {
    let mut stage = Stage::open().await;
    let opens = MatrixCmd::OpenThread {
        room_id: ROOM.to_owned(),
        root: OLD.to_owned(),
        generation: 2,
    };
    stage.timelines.handle(opens).await;
    timeline_where(&mut stage.events, ROOM, 2, |all| {
        super::tests::message_of(all, LAST).is_some()
    })
    .await;
    let mut overtaken = 0;
    for round in 0..ROUNDS {
        overtaken += usize::from(stage.overtaken(in_thread(says("in there"))).await);
        if round == 0 {
            let taken = stage.took(2).await;
            let there = taken.iter().find(|sent| sent["body"] == "in there");
            let relation = json!({
                "rel_type": "m.thread", "event_id": OLD, "is_falling_back": true,
                "m.in_reply_to": { "event_id": LAST },
            });
            assert_eq!(there.unwrap()["m.relates_to"], relation);
        }
    }
    never(overtaken);
}

/// The server never sends the message that is answered. The answer is given back in time, never
/// sent without what it answers, and holds up its own room for that long only, and no other.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_to_a_message_that_does_not_come_is_given_back_in_time() {
    let mut stage = Stage::open().await;
    stage.timelines.lanes.set_limits(Limits {
        original: Duration::from_millis(700),
        ..Limits::default()
    });
    let there = MatrixCmd::Send {
        send: 9,
        room_id: THERE.to_owned(),
        message: text("in another room"),
        reply_to: None,
    };
    for command in [answers(7, NEVER, "yes"), says(THEN), there] {
        stage.timelines.handle_in_session(command).await;
    }
    stage.timelines.settle_builds().await;
    let why = "Could not send: the message you answer could not be loaded in time";
    let heard = [(9, None), (7, Some(why.to_owned())), (0, None)];
    assert_eq!(stage.answers(3).await, heard);
    let taken = stage.took(2).await;
    assert_eq!(taken[1]["body"], THEN);
    assert_eq!(taken.len(), 2);
}

/// The same for a change of a message that the server never sends.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_a_message_that_does_not_come_is_given_up_in_time() {
    let mut stage = Stage::open().await;
    stage.timelines.lanes.set_limits(Limits {
        original: Duration::from_millis(700),
        ..Limits::default()
    });
    let changes = changes(ItemRef::Event(NEVER.to_owned()));
    for command in [changes, says(THEN)] {
        stage.timelines.handle_in_session(command).await;
    }
    stage.timelines.settle_builds().await;
    let mut told = Vec::new();
    while told.len() < 2 {
        let next = tokio::time::timeout(Duration::from_secs(20), stage.events.recv()).await;
        match next.expect("an answer").expect("the lanes go on") {
            MatrixEvent::EditNotSent { reason, .. } => told.push(reason),
            MatrixEvent::TextQueued(0) => told.push("the next one went".to_owned()),
            _ => {}
        }
    }
    let why = "Could not edit: the message you changed could not be loaded in time";
    assert_eq!(told, [why, "the next one went"]);
    let taken = stage.took(1).await;
    assert_eq!(taken[0]["body"], THEN);
    assert_eq!(taken.len(), 1);
}

/// What is not sent opens no timeline for it either, neither in a room that was left, or that we
/// are only invited to, nor in one in which too much waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_is_refused_begins_nothing() {
    let mut stage = Stage::open().await;
    stage.timelines.lanes.set_limits(Limits {
        pieces: 0,
        ..Limits::default()
    });
    stage.timelines.lanes.hold_next(Duration::from_secs(30));
    stage.timelines.handle_in_session(says("held")).await;
    stage
        .timelines
        .handle_in_session(in_thread(says("in there")))
        .await;
    let full = "Could not send: 0 messages wait in this room already";
    assert_eq!(stage.answers(1).await, [(0, Some(full.to_owned()))]);
    assert!(stage.timelines.pending_builds.is_empty());
    let room = matrix_sdk::ruma::RoomId::parse(ROOM).unwrap();
    stage.timelines.left.mark(&room);
    stage
        .timelines
        .handle_in_session(in_thread(says("in there")))
        .await;
    let left = "Could not send: you are not in this room any more";
    assert_eq!(stage.answers(1).await, [(0, Some(left.to_owned()))]);
    assert!(stage.timelines.pending_builds.is_empty());
    let asked = MatrixCmd::Send {
        send: 2,
        room_id: ASKED.to_owned(),
        message: text("in there"),
        reply_to: None,
    };
    stage.timelines.handle_in_session(asked).await;
    assert_eq!(stage.answers(1).await, [(2, Some(left.to_owned()))]);
    assert!(stage.timelines.pending_builds.is_empty());
}

/// It goes out once, as it was changed, and still answers what it answered, in its thread.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_waits_is_changed_where_it_waits() {
    let answered = json!({ "event_id": OLD });
    let there = |falling_back: bool, to: &str| {
        let mut there = json!({
            "rel_type": "m.thread", "event_id": OLD, "m.in_reply_to": { "event_id": to },
        });
        // Left out where it is not so.
        if falling_back {
            there["is_falling_back"] = json!(true);
        }
        there
    };
    let cases = [
        (None, says("so"), Value::Null),
        (
            None,
            answers(0, OLD, "so"),
            json!({ "m.in_reply_to": answered }),
        ),
        (Some(OLD), says("so"), there(true, OLD)),
        (Some(OLD), answers(0, LAST, "so"), there(false, LAST)),
    ];
    for (thread, sends, relation) in cases {
        let mut stage = Stage::open().await;
        let at = |command| {
            if thread.is_some() {
                in_thread(command)
            } else {
                command
            }
        };
        stage.sends(false).await;
        stage.timelines.handle_in_session(at(sends)).await;
        stage.timelines.settle_builds().await;
        let item = stage.waits(thread).await;
        stage.timelines.handle_in_session(at(changes(item))).await;
        stage.timelines.lanes.empty().await;
        stage.sends(true).await;
        let taken = stage.took(1).await;
        assert_eq!(taken[0]["body"], "better", "{relation}");
        assert_eq!(taken[0]["m.relates_to"], relation);
        assert!(taken[0].get("m.new_content").is_none(), "{relation}");
    }
}

/// The same for a poll in a thread.
#[tokio::test(flavor = "multi_thread")]
async fn a_poll_that_waits_in_a_thread_is_changed_there() {
    let mut stage = Stage::open().await;
    stage.sends(false).await;
    let answers = vec!["one".to_owned(), "two".to_owned()];
    let sends = MatrixCmd::SendPoll {
        room_id: ROOM.to_owned(),
        question: "which".to_owned(),
        answers: answers.clone(),
        disclosed: true,
        max_selections: 1,
    };
    stage.timelines.handle_in_session(in_thread(sends)).await;
    stage.timelines.settle_builds().await;
    let item = stage.waits(Some(OLD)).await;
    let changes = MatrixCmd::EditPoll {
        room_id: ROOM.to_owned(),
        item,
        question: "which one".to_owned(),
        answers,
        disclosed: true,
        max_selections: 1,
    };
    stage.timelines.handle_in_session(in_thread(changes)).await;
    stage.timelines.lanes.empty().await;
    stage.sends(true).await;
    let taken = stage.took(1).await;
    let poll = &taken[0]["org.matrix.msc3381.poll.start"];
    assert_eq!(poll["question"]["org.matrix.msc1767.text"], "which one");
    assert_eq!(taken[0]["m.relates_to"]["rel_type"], "m.thread");
    assert_eq!(taken[0]["m.relates_to"]["event_id"], OLD);
}

/// It waits as the change of it is made ready, and is with the server when that is written.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_goes_out_as_it_is_changed_is_changed_at_the_server() {
    let mut stage = Stage::open().await;
    stage.sends(false).await;
    stage.timelines.handle_in_session(says("first this")).await;
    let item = stage.waits(None).await;
    stage.timelines.lanes.hold_next(Duration::from_millis(600));
    stage.timelines.handle_in_session(changes(item)).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    stage.sends(true).await;
    let taken = stage.took(2).await;
    assert_eq!(taken[0]["body"], "first this");
    assert_eq!(taken[1]["m.new_content"]["body"], "better");
    let replaces = json!({ "rel_type": "m.replace", "event_id": "$sent1:localhost" });
    assert_eq!(taken[1]["m.relates_to"], replaces);
}

/// The app knows a message by its number in the send queue until it hears of the one from the
/// server, and the change of it may be sent before that.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_went_out_is_changed_by_its_number_in_the_queue_too() {
    let mut stage = Stage::open().await;
    stage.sends(false).await;
    stage.timelines.handle_in_session(says("first this")).await;
    let item = stage.waits(None).await;
    stage.sends(true).await;
    stage.took(1).await;
    stage.timelines.handle_in_session(changes(item)).await;
    let taken = stage.took(2).await;
    assert_eq!(taken[1]["m.relates_to"]["event_id"], "$sent1:localhost");
}

/// The app keeps what was written until a change is in the send queue, and finds the message again
/// by the id that the server gave it.
#[tokio::test(flavor = "multi_thread")]
async fn the_app_hears_what_becomes_of_a_change_and_which_id_its_message_got() {
    let mut stage = Stage::open().await;
    stage.sends(false).await;
    stage.timelines.handle_in_session(says("first this")).await;
    let item = stage.waits(None).await;
    stage.sends(true).await;
    stage.took(1).await;
    let change = || changes(item.clone());
    stage.timelines.handle_in_session(change()).await;
    stage.took(2).await;
    // The next one behind a text that is not there yet as the session ends.
    stage.timelines.lanes.hold_next(Duration::from_secs(30));
    for command in [says(THEN), change()] {
        stage.timelines.handle_in_session(command).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    stage.timelines.stop().await;
    let mut told = Vec::new();
    while told.len() < 3 {
        let next = tokio::time::timeout(Duration::from_secs(20), stage.events.recv()).await;
        match next.expect("a word of each").expect("the lanes go on") {
            MatrixEvent::EditQueued(send) => told.push(format!("{send} is queued")),
            MatrixEvent::EditNotSent { send, reason } => told.push(format!("{send}: {reason}")),
            MatrixEvent::MessageWent { number, event_id }
                if item == ItemRef::Transaction(number.clone()) =>
            {
                told.push(format!("it is {event_id}"));
            }
            _ => {}
        }
    }
    told.sort();
    let not_sent = "7: The connection stopped before it was sent";
    assert_eq!(told, ["7 is queued", not_sent, "it is $sent1:localhost"]);
}

/// The same for one that the server sent with a sync.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_came_back_is_changed_by_its_number_in_the_queue_too() {
    let mut stage = Stage::open().await;
    let item = ItemRef::Transaction(CAME.1.to_owned());
    stage.timelines.handle_in_session(changes(item)).await;
    let taken = stage.took(1).await;
    assert_eq!(taken[0]["m.relates_to"]["event_id"], CAME.0);
}

/// The first is written while the room is being opened, the second right as it is open.
#[tokio::test(flavor = "multi_thread")]
async fn a_text_written_while_the_room_opens_goes_out_before_the_next() {
    let mut overtaken = 0;
    for _ in 0..ROUNDS {
        let mut stage = Stage::new().await;
        stage.timelines.lanes.hold_next(HELD);
        stage.timelines.handle_in_session(opens()).await;
        stage.timelines.handle_in_session(says(&long())).await;
        stage.timelines.settle_open().await;
        stage.timelines.handle_in_session(says(THEN)).await;
        overtaken += usize::from(stage.second_was_first().await);
        stage.timelines.stop().await;
    }
    never(overtaken);
}
