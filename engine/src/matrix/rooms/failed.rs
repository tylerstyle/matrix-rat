//! A change of ours that could not be sent (a message, an edit, a deletion, a reaction)
//! is shown so, holds up what we send after it in the room, and is tried again
//! (`Retry`) or thrown away (`Discard`, or `Redact` for a message): on a stand-in server
//! that refuses what it is told to, the way it is told to.
//!
//! 503 is a failure the SDK takes as passing: it tries three times, then stops the
//! room's queue and keeps the request. 403 is one it does not: the request is parked
//! ("wedged") and blocks the room's queue. Whoever turns the queues (`outbox`) is at work here, with
//! a pause after a failure that no test waits for.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tokio::sync::Semaphore;

use super::NOT_IN_THIS_ROOM;
use super::tests::{fake_client_with_cache, live_timelines_of, message_of, said, timeline_where};
use crate::format::Outgoing;
use crate::matrix::direct::Door;
use crate::matrix::left::LeftRooms;
use crate::matrix::outbox::{BROKEN, ByHand, Input, Keeper, People};
use crate::matrix::spaces::fake;
use crate::matrix::{MatrixCmd, MatrixEvent};
use crate::model::{ChangesWaiting, FailedChange, ItemRef, Message, MsgKind, SendState};

mod changed;
mod not_loaded;
mod noted;
mod on_a_server;
mod told;
mod tried_again;
mod unheard;
mod votes;

const ROOM: &str = "!failed:localhost";
/// A message of ours, and one of bob's, on the server from the start.
const MINE: &str = "$mine:localhost";
const BOBS: &str = "$bobs:localhost";
/// How long a failed message waits before it is tried again by itself.
const PAUSES: &[Duration] = &[Duration::from_secs(3600)];
/// Instead of a status: the connection ends before there is an answer.
const CUT: u16 = 1;
/// What a message says that the server takes and does not answer until it is let.
const HELD_BACK: &str = "held back";
/// What the server calls that message then.
const HELD: &str = "$held:localhost";

/// What the stand-in server refuses, while it refuses.
#[derive(Clone, Copy)]
enum Refused {
    /// Edits.
    Edit,
    /// Our new message saying this.
    Message(&'static str),
    /// Our new poll.
    Poll,
    Reaction,
    Vote,
    Deletion,
    /// What a file is made of, before there is a message about it.
    File,
}

impl Refused {
    fn matches(self, request: &fake::Request) -> bool {
        let message = request.path.contains("/send/m.room.message/");
        let poll = request
            .path
            .contains("/send/org.matrix.msc3381.poll.start/");
        let edit = request.body.contains("m.new_content");
        match self {
            Self::Edit => (message || poll) && edit,
            Self::Message(text) => {
                message && !edit && request.body.contains(&format!("\"{text}\""))
            }
            Self::Poll => poll && !edit,
            Self::Reaction => request.path.contains("/send/m.reaction/"),
            Self::Vote => (request.path).contains("/send/org.matrix.msc3381.poll.response/"),
            Self::Deletion => request.path.contains("/redact/"),
            Self::File => request.path.ends_with("/media/v3/upload"),
        }
    }
}

/// What an open room listens to, kept for as long as it is open.
type Watches = (
    tokio::sync::watch::Sender<super::IgnoredSet>,
    tokio::sync::watch::Sender<u64>,
);

/// The room on the stand-in server, open, with what it takes to change it.
struct Stage {
    server: fake::Server,
    client: matrix_sdk::Client,
    timelines: super::Timelines,
    events: crate::matrix::MatrixEventRx,
    /// The last timeline of each generation that came while something else was waited for.
    shown: BTreeMap<u64, Vec<Message>>,
    left: LeftRooms,
    keeper: Keeper,
    _watches: Watches,
    /// The status what is refused gets; 0 while nothing is.
    status: Arc<AtomicU16>,
    /// Each lets the server answer one message that says [`HELD_BACK`].
    permits: Arc<Semaphore>,
    /// What the next syncs bring of the room, each once.
    syncs: Arc<Mutex<VecDeque<serde_json::Value>>>,
}

impl Stage {
    async fn new(refused: Refused, status: u16) -> Self {
        Self::with_patience(refused, status, Duration::ZERO).await
    }

    /// The same, but without a connection nothing goes out before this time has passed.
    async fn with_patience(refused: Refused, status: u16, patience: Duration) -> Self {
        let mut joined = fake::joined(false, vec![]);
        joined["timeline"]["events"] = json!([
            said(ROOM, MINE, fake::ME, "original", None),
            said(ROOM, BOBS, "@bob:localhost", "from bob", None),
        ]);
        let status = Arc::new(AtomicU16::new(status));
        let refusing = status.clone();
        let sent = AtomicU64::new(0);
        let permits = Arc::new(Semaphore::new(0));
        let held_back = permits.clone();
        let syncs: Arc<Mutex<VecDeque<serde_json::Value>>> = Arc::default();
        let brings = syncs.clone();
        let brought = AtomicU64::new(2);
        let server = fake::Server::answering(
            json!({ "join": { ROOM: joined } }),
            Box::new(move |request| {
                let path = request.path.as_str();
                if path.ends_with("/sync")
                    && let Some(room) = brings.lock().unwrap().pop_front()
                {
                    // (One with a position that the client has seen is not read.)
                    let position = format!("s{}", brought.fetch_add(1, Ordering::SeqCst));
                    let rooms = json!({ "join": { ROOM: room } });
                    let sync = json!({ "next_batch": position, "rooms": rooms });
                    return Some(fake::Reply::Json(sync.to_string()));
                }
                // The room is not encrypted: sending asks before it sends.
                if request.method == "GET" && path.contains("/state/m.room.encryption") {
                    return Some(fake::Reply::Status(
                        404,
                        json!({ "errcode": "M_NOT_FOUND", "error": "not found" }).to_string(),
                    ));
                }
                // A message replied to that the server is asked for and never gives: a
                // send stuck on its way to the send queue.
                if request.method == "GET" && path.contains("/event/") && path.contains("never") {
                    return Some(fake::Reply::Never);
                }
                // What a thread is opened with: nothing is in it yet.
                if request.method == "GET" && path.contains("/relations/") {
                    return Some(fake::Reply::Json(json!({ "chunk": [] }).to_string()));
                }
                if request.method == "GET" && path.contains("/event/") && path.contains("bobs") {
                    let bobs = said(ROOM, BOBS, "@bob:localhost", "from bob", None);
                    return Some(fake::Reply::Json(bobs.to_string()));
                }
                if fake::asks_for_the_limit(request) {
                    return Some(fake::Reply::Json(fake::UPLOADS.to_owned()));
                }
                let changes = path.contains("/send/") || path.contains("/redact/");
                if !(request.method == "PUT" && changes || path.ends_with("/upload")) {
                    return None;
                }
                let status = refusing.load(Ordering::SeqCst);
                if status == CUT && refused.matches(request) {
                    return Some(fake::Reply::Cut);
                }
                if status != 0 && refused.matches(request) {
                    let errcode = match (status, refused) {
                        (403, _) => "M_FORBIDDEN",
                        (400, Refused::Reaction) => "M_DUPLICATE_ANNOTATION",
                        _ => "M_UNKNOWN",
                    };
                    return Some(fake::Reply::Status(
                        status,
                        json!({ "errcode": errcode, "error": "no" }).to_string(),
                    ));
                }
                if request.body.contains(HELD_BACK) {
                    let taken = json!({ "event_id": HELD }).to_string();
                    return Some(fake::Reply::Held(held_back.clone(), taken));
                }
                let n = sent.fetch_add(1, Ordering::SeqCst);
                let (event, file) = (
                    format!("$sent{n}:localhost"),
                    format!("mxc://localhost/file{n}"),
                );
                let taken = json!({ "event_id": event, "content_uri": file });
                Some(fake::Reply::Json(taken.to_string()))
            }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let left = LeftRooms::default();
        let (timelines, events, keeper, watches) = worker_for(&client, &left, patience).await;
        Self {
            server,
            client,
            timelines,
            events,
            shown: BTreeMap::new(),
            left,
            keeper,
            _watches: watches,
            status,
            permits,
            syncs,
        }
    }

    /// The worker ends, and another one begins with what the store has.
    async fn starts_anew(self, patience: Duration) -> Self {
        let Self {
            server,
            client,
            timelines,
            left,
            keeper,
            status,
            permits,
            syncs,
            ..
        } = self;
        drop((timelines, keeper));
        let (timelines, events, keeper, watches) = worker_for(&client, &left, patience).await;
        Self {
            server,
            client,
            timelines,
            events,
            shown: BTreeMap::new(),
            left,
            keeper,
            _watches: watches,
            status,
            permits,
            syncs,
        }
    }

    /// The next sync has `event` in the room.
    async fn brings(&self, event: serde_json::Value) {
        let room = json!({ "timeline": { "events": [event] } });
        self.syncs.lock().unwrap().push_back(room);
        let settings = matrix_sdk::config::SyncSettings::default();
        self.client.sync_once(settings).await.unwrap();
    }

    /// The server takes everything from now on.
    fn accept(&self) {
        self.status.store(0, Ordering::SeqCst);
    }

    /// The first messages of the room that `ready` accepts.
    async fn until(&mut self, ready: impl Fn(&[Message]) -> bool) -> Vec<Message> {
        self.until_in(1, ready).await
    }

    /// The same of the timeline with this number. It may have come already, and no other one may follow.
    async fn until_in(
        &mut self,
        generation: u64,
        ready: impl Fn(&[Message]) -> bool,
    ) -> Vec<Message> {
        let comes = async {
            loop {
                let shown = self.shown.remove(&generation);
                if let Some(messages) = shown.filter(|messages| ready(messages)) {
                    return messages;
                }
                self.next().await;
            }
        };
        let comes = tokio::time::timeout(Duration::from_secs(15), comes).await;
        comes.expect("timed out waiting for the timeline")
    }

    /// What the worker says next. A timeline is kept for [`Self::until_in`], whoever waits for what.
    async fn next(&mut self) -> MatrixEvent {
        let event = self.events.recv().await.expect("the worker goes on");
        if let MatrixEvent::Timeline {
            generation,
            messages,
            ..
        } = &event
        {
            self.shown.insert(*generation, messages.clone());
        }
        event
    }

    async fn handle(&mut self, command: MatrixCmd) {
        self.timelines.handle(command).await;
    }

    async fn send(&mut self, text: &str) {
        self.handle(MatrixCmd::Send {
            send: 0,
            room_id: ROOM.to_owned(),
            message: text_of(text),
            reply_to: None,
        })
        .await;
    }

    async fn edit_mine(&mut self, text: &str) {
        self.handle(MatrixCmd::Edit {
            send: 0,
            room_id: ROOM.to_owned(),
            item: ItemRef::Event(MINE.to_owned()),
            message: text_of(text),
        })
        .await;
    }

    async fn retry(&mut self, item: ItemRef) {
        self.handle(MatrixCmd::Retry {
            room_id: ROOM.to_owned(),
            item,
        })
        .await;
    }

    async fn discard(&mut self, item: ItemRef) {
        self.handle(MatrixCmd::Discard {
            room_id: ROOM.to_owned(),
            item,
        })
        .await;
    }

    async fn react_to_bobs(&mut self) {
        self.handle(MatrixCmd::ToggleReaction {
            room_id: ROOM.to_owned(),
            item: ItemRef::Event(BOBS.to_owned()),
            key: "👍".to_owned(),
            shortcode: None,
        })
        .await;
    }

    async fn delete(&mut self, item: ItemRef) {
        self.handle(MatrixCmd::Redact {
            room_id: ROOM.to_owned(),
            item,
            reason: None,
        })
        .await;
    }

    /// Whether the room's send queue is on.
    fn queue_on(&self) -> bool {
        let room_id = <&matrix_sdk::ruma::RoomId>::try_from(ROOM).unwrap();
        self.client
            .get_room(room_id)
            .unwrap()
            .send_queue()
            .is_enabled()
    }

    /// The next thing that is said not to have worked.
    async fn refusal(&mut self) -> String {
        let refused = async {
            loop {
                if let MatrixEvent::ActionFailed(said) = self.next().await {
                    break said;
                }
            }
        };
        let refused = tokio::time::timeout(Duration::from_secs(15), refused).await;
        refused.expect("nobody said that it does not work")
    }

    /// How many requests of this kind the server was sent.
    fn sent(&self, refused: Refused) -> usize {
        self.server
            .requests()
            .iter()
            .filter(|request| request.method == "PUT" && refused.matches(request))
            .count()
    }

    /// Waits for the first of these. (What the timeline shows may be ahead of what is sent.)
    async fn until_sent(&self, refused: Refused) {
        let sent = async {
            while self.sent(refused) == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let sent = tokio::time::timeout(Duration::from_secs(15), sent);
        sent.await.expect("it is sent");
    }
}

/// A worker for the session of `client`, with the room open.
async fn worker_for(
    client: &matrix_sdk::Client,
    left: &LeftRooms,
    patience: Duration,
) -> (
    super::Timelines,
    crate::matrix::MatrixEventRx,
    Keeper,
    Watches,
) {
    let (timelines, mut events, watches) = live_timelines_of(client.clone(), left);
    let people = People {
        client: client.clone(),
        devices: Default::default(),
        door: Default::default(),
    };
    let events_too = timelines.events.clone();
    let keeper = Keeper::with_patience(people, patience, PAUSES, events_too).await;
    let mut timelines = timelines.with_outbox(keeper.outbox());
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    timeline_where(&mut events, ROOM, 1, |messages| {
        message_of(messages, MINE).is_some() && message_of(messages, BOBS).is_some()
    })
    .await;
    (timelines, events, keeper, watches)
}

fn text_of(text: &str) -> Outgoing {
    Outgoing::Text {
        plain: text.to_owned(),
        html: None,
        mentions: None,
    }
}

/// Our message on its way (a local echo) that says `body`.
fn echo<'a>(messages: &'a [Message], body: &str) -> Option<&'a Message> {
    messages.iter().find(|message| {
        message.body == body && matches!(message.item, Some(ItemRef::Transaction(_)))
    })
}

fn held(messages: &[Message], body: &str) -> bool {
    echo(messages, body).is_some_and(|m| m.state == SendState::Sending && m.held)
}

/// Our message saying `body` went out: the server took it (once it has, the SDK may show
/// the event in place of the local echo).
fn gone_out(messages: &[Message], body: &str) -> bool {
    messages
        .iter()
        .any(|m| m.body == body && m.own && m.state == SendState::Sent && !m.held)
}

fn transaction(messages: &[Message], body: &str) -> ItemRef {
    echo(messages, body)
        .and_then(|m| m.item.clone())
        .unwrap_or_else(|| panic!("no message saying {body:?}"))
}

/// An edit the server answers 503: after the SDK's three tries it has failed, the
/// room's queue is off, and a message sent after it is held up. Discarding the edit
/// brings the old text back, and the held message goes out with no `Retry` and no pause.
#[tokio::test(flavor = "multi_thread")]
async fn an_edit_that_failed_for_now_is_discarded_and_what_waited_goes_out() {
    let mut stage = Stage::new(Refused::Edit, 503).await;
    stage.edit_mine("changed").await;
    let messages = stage
        .until(|messages| message_of(messages, MINE).is_some_and(|m| m.edit_error.is_some()))
        .await;
    let mine = message_of(&messages, MINE).unwrap();
    assert_eq!(mine.body, "changed");
    assert!(mine.edit_error.is_some());
    assert!(mine.failed_any());
    assert!(
        !stage.queue_on(),
        "a passing failure stops the room's queue"
    );

    stage.send("after").await;
    stage.until(|messages| held(messages, "after")).await;

    stage.discard(ItemRef::Event(MINE.to_owned())).await;
    let messages = stage
        .until(|messages| {
            message_of(messages, MINE).is_some_and(|m| m.body == "original")
                && gone_out(messages, "after")
        })
        .await;
    let mine = message_of(&messages, MINE).unwrap();
    assert_eq!(mine.edit_error, None);
    assert!(!mine.edited);
}

/// The same with a message of ours that failed for now in place of the edit, thrown
/// away with Del (`Redact` on it): the message held up behind it goes out.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_failed_for_now_is_discarded_and_what_waited_goes_out() {
    let mut stage = Stage::new(Refused::Message("first"), 503).await;
    stage.send("first").await;
    let messages = stage
        .until(|messages| echo(messages, "first").is_some_and(|m| m.state == SendState::Failed))
        .await;
    let first = transaction(&messages, "first");
    assert!(!stage.queue_on());
    stage.send("after").await;
    stage.until(|messages| held(messages, "after")).await;

    stage
        .handle(MatrixCmd::Redact {
            room_id: ROOM.to_owned(),
            item: first,
            reason: None,
        })
        .await;
    let messages = stage
        .until(|messages| echo(messages, "first").is_none() && gone_out(messages, "after"))
        .await;
    assert!(messages.iter().all(|m| !m.failed_any()));
}

/// A message that failed for now is sent again by `Retry` once the server takes it, whatever is
/// left of its pause.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_failed_for_now_is_sent_by_retry() {
    let mut stage = Stage::new(Refused::Message("first"), 503).await;
    stage.send("first").await;
    let messages = stage
        .until(|messages| echo(messages, "first").is_some_and(|m| m.state == SendState::Failed))
        .await;
    assert!(!stage.queue_on());
    stage.accept();
    stage.retry(transaction(&messages, "first")).await;
    stage.until(|messages| gone_out(messages, "first")).await;
}

/// An edit the server refuses (403): the message says so and a message sent after it
/// is held up. `Retry`, once the server takes it: the edit goes out, then the message.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_edit_is_sent_by_retry_and_what_waited_goes_out() {
    let mut stage = Stage::new(Refused::Edit, 403).await;
    stage.edit_mine("changed").await;
    let messages = stage
        .until(|messages| message_of(messages, MINE).is_some_and(|m| m.edit_error.is_some()))
        .await;
    assert_eq!(
        message_of(&messages, MINE).unwrap().edit_error.as_deref(),
        Some("not allowed in this room")
    );
    stage.send("after").await;
    stage.until(|messages| held(messages, "after")).await;

    stage.accept();
    stage.retry(ItemRef::Event(MINE.to_owned())).await;
    let messages = stage
        .until(|messages| {
            message_of(messages, MINE).is_some_and(|m| m.edit_error.is_none())
                && gone_out(messages, "after")
        })
        .await;
    let mine = message_of(&messages, MINE).unwrap();
    assert_eq!(mine.body, "changed");
    assert!(mine.edited);
    assert_eq!(stage.sent(Refused::Edit), 2, "refused once, then taken");
}

/// The same, discarded: the old text is back, it is not edited, and the message held
/// up goes out.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_edit_is_discarded_and_what_waited_goes_out() {
    let mut stage = Stage::new(Refused::Edit, 403).await;
    stage.edit_mine("changed").await;
    stage
        .until(|messages| message_of(messages, MINE).is_some_and(|m| m.edit_error.is_some()))
        .await;
    stage.send("after").await;
    stage.until(|messages| held(messages, "after")).await;

    stage.discard(ItemRef::Event(MINE.to_owned())).await;
    let messages = stage
        .until(|messages| {
            message_of(messages, MINE).is_some_and(|m| m.edit_error.is_none())
                && gone_out(messages, "after")
        })
        .await;
    let mine = message_of(&messages, MINE).unwrap();
    assert_eq!(mine.body, "original");
    assert!(!mine.edited);
    assert_eq!(stage.sent(Refused::Edit), 1, "never sent again");
}

/// A deletion the server refuses (here of bob's message, as a moderator): the message
/// shows as deleted, and says the deletion was not sent. Discarding it brings the text
/// back; a deletion refused again and then tried again deletes it for good.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_deletion_is_kept_back_or_sent_by_retry() {
    let mut stage = Stage::new(Refused::Deletion, 403).await;
    let delete = || MatrixCmd::Redact {
        room_id: ROOM.to_owned(),
        item: ItemRef::Event(BOBS.to_owned()),
        reason: None,
    };
    stage.handle(delete()).await;
    let messages = stage
        .until(|messages| {
            // (That it was refused may be known a moment before the timeline shows it deleted.)
            message_of(messages, BOBS)
                .is_some_and(|m| m.delete_error.is_some() && m.kind == MsgKind::Redacted)
        })
        .await;
    let bobs = message_of(&messages, BOBS).unwrap();
    assert_eq!(bobs.body, "Message deleted");
    assert!(!bobs.own && bobs.failed_any());

    stage.discard(ItemRef::Event(BOBS.to_owned())).await;
    let messages = stage
        .until(|messages| message_of(messages, BOBS).is_some_and(|m| m.delete_error.is_none()))
        .await;
    let bobs = message_of(&messages, BOBS).unwrap();
    assert_eq!(bobs.kind, MsgKind::Text);
    assert_eq!(bobs.body, "from bob");
    assert_eq!(stage.sent(Refused::Deletion), 1);

    stage.handle(delete()).await;
    stage
        .until(|messages| message_of(messages, BOBS).is_some_and(|m| m.delete_error.is_some()))
        .await;
    stage.accept();
    stage.retry(ItemRef::Event(BOBS.to_owned())).await;
    tokio::time::timeout(Duration::from_secs(15), async {
        while stage.sent(Refused::Deletion) < 3 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the deletion is sent again");
    let messages = stage
        .until(|messages| message_of(messages, BOBS).is_some_and(|m| m.delete_error.is_none()))
        .await;
    assert_eq!(message_of(&messages, BOBS).unwrap().kind, MsgKind::Redacted);
}

/// A reaction the server refuses (on bob's message): the chip says so. Toggling it
/// takes it away, and nothing more is sent.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_reaction_is_taken_back_by_toggling_it() {
    let mut stage = Stage::new(Refused::Reaction, 403).await;
    let toggle = || MatrixCmd::ToggleReaction {
        room_id: ROOM.to_owned(),
        item: ItemRef::Event(BOBS.to_owned()),
        key: "👍".to_owned(),
        shortcode: None,
    };
    stage.handle(toggle()).await;
    let messages = stage
        .until(|messages| {
            message_of(messages, BOBS).is_some_and(|m| m.reactions.iter().any(|r| r.failed))
        })
        .await;
    let bobs = message_of(&messages, BOBS).unwrap();
    assert!(bobs.reactions[0].own);
    assert!(bobs.failed_any());
    let why = bobs.reaction_error.as_deref();
    assert_eq!(why, Some("not allowed in this room"));
    assert_eq!(stage.sent(Refused::Reaction), 1);

    stage.handle(toggle()).await;
    stage
        .until(|messages| message_of(messages, BOBS).is_some_and(|m| m.reactions.is_empty()))
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(stage.sent(Refused::Reaction), 1, "nothing sent");
    assert!(
        !stage
            .server
            .requests()
            .iter()
            .any(|request| request.path.contains("/redact/")),
        "a reaction that never went out is not deleted on the server"
    );
}

/// A reaction that the server has is taken back at once, past the queue: not while nothing may go
/// out.
#[tokio::test(flavor = "multi_thread")]
async fn a_reaction_is_not_taken_back_while_nothing_may_go_out() {
    let mut stage = Stage::new(Refused::Deletion, 0).await;
    let fence = tokio::sync::watch::Sender::new(false);
    let session = ByHand::new(&fence, Duration::ZERO);
    stage.timelines = stage.timelines.with_door(Door::of(&session));
    let toggle = || MatrixCmd::ToggleReaction {
        room_id: ROOM.to_owned(),
        item: ItemRef::Event(BOBS.to_owned()),
        key: "👍".to_owned(),
        shortcode: None,
    };
    stage.handle(toggle()).await;
    stage
        .until(|messages| message_of(messages, BOBS).is_some_and(|m| !m.reactions.is_empty()))
        .await;
    stage.until_sent(Refused::Reaction).await;
    // (The timeline hears of the answer a moment later.)
    tokio::time::sleep(Duration::from_millis(300)).await;

    for paused in [true, false] {
        if paused {
            session.pause();
        } else {
            fence.send_replace(true);
        }
        stage.handle(toggle()).await;
        let said = stage.refusal().await;
        let why = match paused {
            true => "this tab is paused",
            false => "another tab is in use",
        };
        assert_eq!(said, format!("Could not remove the reaction: {why}"));
        session.resume();
    }
    assert_eq!(stage.sent(Refused::Deletion), 0);

    fence.send_replace(false);
    stage.handle(toggle()).await;
    stage
        .until(|messages| message_of(messages, BOBS).is_some_and(|m| m.reactions.is_empty()))
        .await;
    stage.until_sent(Refused::Deletion).await;
    assert_eq!(stage.sent(Refused::Deletion), 1);
}

/// Behind a reaction the server refuses, our deletion and our edit wait: they are shown, and said to
/// wait, for the others see nothing of them yet. Once the reaction is taken back they go out, and
/// nothing is said any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_deletion_and_an_edit_behind_a_refused_reaction_are_said_to_wait() {
    let mut stage = Stage::new(Refused::Reaction, 403).await;
    stage.react_to_bobs().await;
    let refused = |messages: &[Message]| {
        message_of(messages, BOBS).is_some_and(|bobs| bobs.reaction_error.is_some())
    };
    stage.until(refused).await;

    stage.edit_mine("changed").await;
    let waits = |messages: &[Message]| message_of(messages, MINE).map(|mine| mine.waits);
    let edit = |messages: &[Message]| waits(messages).is_some_and(|waits| waits.edit);
    let messages = stage.until(edit).await;
    assert_eq!(message_of(&messages, MINE).unwrap().body, "changed");

    stage.delete(ItemRef::Event(MINE.to_owned())).await;
    let deletion = |messages: &[Message]| waits(messages).is_some_and(|waits| waits.deletion);
    let messages = stage.until(deletion).await;
    let mine = message_of(&messages, MINE).unwrap();
    assert_eq!(mine.kind, MsgKind::Redacted);
    assert_eq!(
        stage.sent(Refused::Deletion),
        0,
        "nothing goes out behind it"
    );

    stage.react_to_bobs().await;
    let none = |messages: &[Message]| waits(messages) == Some(ChangesWaiting::default());
    stage.until(none).await;
    stage.until_sent(Refused::Deletion).await;
}

/// A change that is only on its way is not said to wait: most are gone in a moment. It is as soon as
/// something in the room has failed.
#[test]
fn a_change_waits_only_behind_something_that_failed() {
    let deletion = ChangesWaiting {
        deletion: true,
        ..ChangesWaiting::default()
    };
    let mine = Message {
        waits: deletion,
        ..Message::default()
    };
    let mut messages = [Message::default(), mine];
    let mut behind = messages.clone();
    super::mark_held(
        &mut messages,
        false,
        &Default::default(),
        &Default::default(),
    );
    assert_eq!(messages[1].waits, ChangesWaiting::default());

    behind[0].edit_error = Some("not allowed in this room".into());
    super::mark_held(&mut behind, false, &Default::default(), &Default::default());
    assert_eq!(behind[1].waits, deletion);
}

/// A reaction that failed for now (503, here on bob's message) stops the room's queue,
/// and a message sent after it is held up. Once the reaction is taken back with its chip the held
/// message goes out.
#[tokio::test(flavor = "multi_thread")]
async fn a_reaction_that_failed_for_now_is_taken_back_and_what_waited_goes_out() {
    let mut stage = Stage::new(Refused::Reaction, 503).await;
    let toggle = || MatrixCmd::ToggleReaction {
        room_id: ROOM.to_owned(),
        item: ItemRef::Event(BOBS.to_owned()),
        key: "👍".to_owned(),
        shortcode: None,
    };
    stage.handle(toggle()).await;
    stage
        .until(|messages| {
            message_of(messages, BOBS).is_some_and(|m| m.reactions.iter().any(|r| r.failed))
        })
        .await;
    assert!(
        !stage.queue_on(),
        "a passing failure stops the room's queue"
    );
    stage.send("after").await;
    stage.until(|messages| held(messages, "after")).await;

    stage.handle(toggle()).await;
    stage
        .until(|messages| {
            message_of(messages, BOBS).is_some_and(|m| m.reactions.is_empty())
                && gone_out(messages, "after")
        })
        .await;
}

/// A reaction refused with `400 M_DUPLICATE_ANNOTATION` (e.g. Tuwunel when another device
/// of ours already sent the same reaction before this device synced it): the SDK drops the
/// local echo quietly without marking a failed reaction, without stopping or wedging the
/// room's send queue, so the next message goes straight out.
#[tokio::test(flavor = "multi_thread")]
async fn a_duplicate_reaction_is_dropped_quietly_without_blocking_the_queue() {
    let mut stage = Stage::new(Refused::Reaction, 400).await;
    stage
        .handle(MatrixCmd::ToggleReaction {
            room_id: ROOM.to_owned(),
            item: ItemRef::Event(BOBS.to_owned()),
            key: "👍".to_owned(),
            shortcode: None,
        })
        .await;
    // Wait until the duplicate reaction request reached the server and was rejected.
    tokio::time::timeout(Duration::from_secs(10), async {
        while stage.sent(Refused::Reaction) < 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("reaction request sent");
    // Send a follow-up message: the room's queue must remain unblocked and deliver it.
    stage.send("after duplicate").await;
    let messages = stage
        .until(|messages| {
            message_of(messages, BOBS).is_some_and(|m| m.reactions.is_empty() && !m.failed_any())
                && gone_out(messages, "after duplicate")
        })
        .await;
    let bobs = message_of(&messages, BOBS).unwrap();
    assert!(bobs.reactions.is_empty());
    assert!(!bobs.failed_any());
    assert_eq!(stage.sent(Refused::Reaction), 1, "never retried");
}

/// `Retry` and `Discard` on a message with nothing waiting say so.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_to_retry_or_discard_is_said() {
    let mut stage = Stage::new(Refused::Edit, 0).await;
    stage.retry(ItemRef::Event(MINE.to_owned())).await;
    stage.discard(ItemRef::Event(MINE.to_owned())).await;
    let mut toasts = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        while toasts.len() < 2 {
            if let Some(MatrixEvent::ActionFailed(text)) = stage.events.recv().await {
                toasts.push(text);
            }
        }
    })
    .await
    .expect("both answered");
    // Each command's work runs as a task of its own (`with_active_timeline`), so the two
    // answers come in either order.
    toasts.sort();
    assert_eq!(
        toasts,
        [
            "Could not discard: nothing waits to be sent here any more",
            "Could not retry: nothing waits to be sent here any more",
        ]
    );
}

/// Back online: with the first answer of the sync a message that failed while it was down goes out by
/// itself, with the one held up behind it, whatever is left of its pause.
#[tokio::test(flavor = "multi_thread")]
async fn back_online_sends_what_failed_for_now() {
    let mut stage = Stage::new(Refused::Message("first"), 503).await;
    let outbox = stage.keeper.outbox();
    outbox.tell(Input::NetworkGone);
    stage.send("first").await;
    stage
        .until(|messages| echo(messages, "first").is_some_and(|m| m.state == SendState::Failed))
        .await;
    stage.send("after").await;
    stage.until(|messages| held(messages, "after")).await;
    assert!(!stage.queue_on());
    stage.accept();

    outbox.tell(Input::Restarts);
    outbox.tell(Input::Began);
    outbox.tell(Input::Answered);
    stage
        .until(|messages| gone_out(messages, "first") && gone_out(messages, "after"))
        .await;
}

/// No room is turned on that the user has left: what is tried again there, or put into its queue, would
/// wait, and nobody would hear of it.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_tried_again_or_changed_in_a_room_that_was_left() {
    let mut stage = Stage::new(Refused::Message("first"), 503).await;
    stage.send("first").await;
    let messages = stage
        .until(|messages| echo(messages, "first").is_some_and(|m| m.state == SendState::Failed))
        .await;
    let tries = stage.sent(Refused::Message("first"));
    stage.accept();
    stage.left.mark(<_>::try_from(ROOM).unwrap());
    stage.retry(transaction(&messages, "first")).await;
    let why = NOT_IN_THIS_ROOM;
    assert_eq!(stage.refusal().await, format!("Could not retry: {why}"));
    stage.react_to_bobs().await;
    assert_eq!(stage.refusal().await, format!("Could not react: {why}"));
    stage.delete(ItemRef::Event(MINE.to_owned())).await;
    assert_eq!(stage.refusal().await, format!("Could not delete: {why}"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(stage.sent(Refused::Message("first")), tries);
    assert_eq!(stage.sent(Refused::Reaction), 0);
    assert_eq!(stage.sent(Refused::Deletion), 0);
}

/// Whoever turns the queues has broken down for good, so nothing would ever go from one: that is
/// said, and nothing is put there. What failed before can still be thrown away.
#[tokio::test(flavor = "multi_thread")]
async fn once_nothing_goes_any_more_a_try_a_reaction_and_a_deletion_are_refused() {
    let mut stage = Stage::new(Refused::Message("first"), 403).await;
    stage.send("first").await;
    let messages = stage
        .until(|messages| echo(messages, "first").is_some_and(|m| m.state == SendState::Failed))
        .await;
    let first = transaction(&messages, "first");
    let session = ByHand::quick();
    session.breaks_for_good();
    stage.timelines = stage.timelines.with_outbox(session.outbox());
    stage.retry(first.clone()).await;
    assert_eq!(stage.refusal().await, format!("Could not retry: {BROKEN}"));
    stage.react_to_bobs().await;
    assert_eq!(stage.refusal().await, format!("Could not react: {BROKEN}"));
    stage.delete(ItemRef::Event(MINE.to_owned())).await;
    assert_eq!(stage.refusal().await, format!("Could not delete: {BROKEN}"));
    assert_eq!(session.was_told().len(), 0);
    stage.delete(first).await;
    let messages = stage.until(|messages| echo(messages, "first").is_none());
    let messages = messages.await;
    assert!(message_of(&messages, BOBS).unwrap().reactions.is_empty());
    // (It is told right after the message is gone from the timeline.)
    let told = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let told = session.was_told();
            if !told.is_empty() {
                return told;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    let told = told.await.expect("nobody was told of the deletion");
    assert!(matches!(told[..], [Input::TryAgain(_)]), "{told:?}");
}

/// A message that waits is taken out of the queue. It may have failed in that very moment, which
/// stops the queue, so what is behind it is tried without a pause in any case.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_is_taken_back_ends_the_pause_of_its_room() {
    let mut stage = Stage::new(Refused::Message("first"), 503).await;
    stage.send("first").await;
    stage
        .until(|messages| echo(messages, "first").is_some_and(|m| m.state == SendState::Failed))
        .await;
    stage.send("after").await;
    let messages = stage.until(|messages| held(messages, "after")).await;
    let session = ByHand::quick();
    stage.timelines = stage.timelines.with_outbox(session.outbox());
    stage.delete(transaction(&messages, "after")).await;
    let told = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let told = session.was_told();
            if !told.is_empty() {
                return told;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    let told = told.await.expect("nobody was told of it");
    assert!(matches!(told[..], [Input::TryAgain(_)]), "{told:?}");
}

/// Every message is answered by its number: queued once the send queue holds it, or not
/// sent when it never got there (a reply to a message the server does not give, a room
/// that is not there), so that its text goes back to the composer instead of being lost
/// with a toast.
#[tokio::test(flavor = "multi_thread")]
async fn every_message_is_answered_queued_or_not_sent() {
    let mut stage = Stage::new(Refused::Message("never said"), 0).await;
    let send = |send: u64, room_id: &str, body: &str, reply_to: Option<&str>| MatrixCmd::Send {
        send,
        room_id: room_id.to_owned(),
        message: text_of(body),
        reply_to: reply_to.map(str::to_owned),
    };
    stage.handle(send(7, ROOM, "plain", None)).await;
    stage
        .handle(send(8, ROOM, "an answer", Some("$unknown:localhost")))
        .await;
    stage
        .handle(send(9, "!nowhere:localhost", "lost", None))
        .await;
    let mut queued = Vec::new();
    let mut not_sent = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        while queued.len() + not_sent.len() < 3 {
            match stage.events.recv().await {
                Some(MatrixEvent::TextQueued(n)) => queued.push(n),
                Some(MatrixEvent::TextNotSent { send, reason }) => {
                    assert!(reason.starts_with("Could not send"), "{reason}");
                    not_sent.push(send);
                }
                Some(_) => {}
                None => break,
            }
        }
    })
    .await
    .expect("every message is answered");
    not_sent.sort_unstable();
    assert_eq!(queued, [7]);
    assert_eq!(not_sent, [8, 9]);

    // Stuck on its way (the message replied to does not come), and the session ends:
    // answered as not sent all the same.
    stage
        .handle(send(10, ROOM, "stuck", Some("$never:localhost")))
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    stage.timelines.stop().await;
    let stopped = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match stage.events.recv().await {
                Some(MatrixEvent::TextNotSent { send, reason }) => return (send, reason),
                Some(MatrixEvent::TextQueued(n)) => panic!("{n} was not queued"),
                Some(_) => {}
                None => panic!("the worker stopped"),
            }
        }
    })
    .await
    .expect("a message stopped half-way is answered");
    assert_eq!(stopped.0, 10);
    assert_eq!(stopped.1, "The connection stopped before it was sent");
}

/// A draft the store does not take (a room it does not know, a thread root that
/// is no event id) is told to the UI, which keeps the text and tries again. Before, the
/// failure was only logged. So is one that is stored. Each answer names the save it is for.
#[tokio::test(flavor = "multi_thread")]
async fn a_draft_that_cannot_be_stored_is_told() {
    let mut stage = Stage::new(Refused::Message("never said"), 0).await;
    let save = |room_id: &str, save: u64| MatrixCmd::SaveDraft {
        room_id: room_id.to_owned(),
        text: "kept".to_owned(),
        below_stored: false,
        save,
    };
    let in_thread = |root: &str, number: u64| MatrixCmd::InThread {
        root: root.to_owned(),
        command: Box::new(save(ROOM, number)),
    };
    stage.handle(save("!nowhere:localhost", 1)).await;
    stage.handle(in_thread("no event id", 2)).await;
    stage.handle(in_thread("$root:localhost", 3)).await;
    stage.handle(save(ROOM, 4)).await;
    stage.handle(save(ROOM, 5)).await;
    // Drafts are written in place: the answers are there once the commands return.
    let mut refused = Vec::new();
    let mut stored = Vec::new();
    while let Ok(event) = stage.events.try_recv() {
        match event {
            MatrixEvent::DraftNotSaved {
                room_id,
                thread,
                save,
            } => refused.push((room_id, thread, save)),
            MatrixEvent::DraftSaved {
                room_id,
                thread,
                save,
            } => stored.push((room_id, thread, save)),
            _ => {}
        }
    }
    let root = Some("$root:localhost".to_owned());
    assert_eq!(
        stored,
        [
            (ROOM.to_owned(), root, 3),
            (ROOM.to_owned(), None, 4),
            (ROOM.to_owned(), None, 5),
        ]
    );
    assert_eq!(
        refused,
        [
            ("!nowhere:localhost".to_owned(), None, 1),
            (ROOM.to_owned(), Some("no event id".to_owned()), 2),
        ]
    );
}

impl Stage {
    /// The store holds the draft "old" for the room, which was opened already: as if it had
    /// just come (back), and nobody been told.
    async fn holds_an_old_draft(&mut self) -> matrix_sdk::Room {
        // The first opening looks its draft up beside everything else. A late one would read
        // "old" too, or take a failure that is meant for a later opening.
        while self.timelines.lookups.join_next().await.is_some() {}
        let id = matrix_sdk::ruma::RoomId::parse(ROOM).expect("a room id");
        let room = self.client.get_room(&id).expect("the room is known");
        crate::matrix::drafts::save(&room, None, "old".to_owned())
            .await
            .expect("saved");
        self.handle(MatrixCmd::ForgetDrafts {
            room_id: ROOM.to_owned(),
            threads: Vec::new(),
        })
        .await;
        while self.events.try_recv().is_ok() {}
        room
    }

    async fn open(&mut self, generation: u64) {
        self.handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation,
        })
        .await;
    }

    /// Stores a draft of a UI that was not told what the store holds.
    async fn write_untold(&mut self, text: &str) {
        self.handle(MatrixCmd::SaveDraft {
            room_id: ROOM.to_owned(),
            text: text.to_owned(),
            below_stored: true,
            save: 1,
        })
        .await;
    }

    /// The next stored draft the UI is told.
    async fn told_draft(&mut self) -> String {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(MatrixEvent::Draft { text, .. }) = self.events.recv().await {
                    return text;
                }
            }
        })
        .await
        .expect("the UI is told")
    }

    /// The stored drafts the UI was told by now.
    fn told_by_now(&mut self) -> Vec<String> {
        let mut told = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            if let MatrixEvent::Draft { text, .. } = event {
                told.push(text);
            }
        }
        told
    }
}

/// A draft that is saved the moment its room opens (a letter was typed, or a message sent,
/// before the UI could be told what is stored there) goes below the stored one, and the UI
/// is told that as it was. Before, the save came first more often than not, and the stored
/// draft was gone before it was read.
#[tokio::test(flavor = "multi_thread")]
async fn a_draft_saved_as_its_room_opens_leaves_the_stored_one() {
    let mut stage = Stage::new(Refused::Message("never said"), 0).await;
    let room = stage.holds_an_old_draft().await;
    stage.open(2).await;
    stage.write_untold("new").await;
    assert_eq!(stage.told_draft().await, "old");
    let stored = crate::matrix::drafts::load(&room, None).await;
    assert_eq!(stored.expect("it can be read"), "old\n\nnew");
}

/// A draft kept from the session before goes to the store as soon as there is a session, ahead
/// of the room list: the UI would drop what it is told of a room it does not know. It is told
/// once the room is opened.
#[tokio::test(flavor = "multi_thread")]
async fn a_draft_saved_before_its_room_is_opened_leaves_the_stored_one_to_be_told_then() {
    let mut stage = Stage::new(Refused::Message("never said"), 0).await;
    let room = stage.holds_an_old_draft().await;
    stage.write_untold("new").await;
    assert_eq!(stage.told_by_now(), Vec::<String>::new());
    stage.open(2).await;
    assert_eq!(stage.told_draft().await, "old");
    let stored = crate::matrix::drafts::load(&room, None).await;
    assert_eq!(stored.expect("it can be read"), "old\n\nnew");
}

/// The stored draft cannot be read as its room is opened: the UI is told it when the room is
/// opened again, or as soon as it was read for a draft that goes below it. Before, it was
/// told nothing in that session, while "old" stood above each draft in the store.
#[tokio::test(flavor = "multi_thread")]
async fn a_stored_draft_that_could_not_be_read_at_first_is_told_later() {
    use std::sync::atomic::Ordering::SeqCst;

    for opened_again in [true, false] {
        let mut stage = Stage::new(Refused::Message("never said"), 0).await;
        let room = stage.holds_an_old_draft().await;
        let failing = stage.timelines.stored_drafts.failing.clone();
        failing.store(1, SeqCst);
        stage.open(2).await;
        tokio::time::timeout(Duration::from_secs(10), async {
            while failing.load(SeqCst) > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the read failed");
        assert_eq!(stage.told_by_now(), Vec::<String>::new());

        if opened_again {
            stage.open(3).await;
        } else {
            stage.write_untold("new").await;
        }
        assert_eq!(stage.told_draft().await, "old");
        // Told once, and never what the UI wrote itself.
        stage.write_untold("newer").await;
        stage.open(4).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(stage.told_by_now(), Vec::<String>::new());
        let stored = crate::matrix::drafts::load(&room, None).await;
        assert_eq!(stored.expect("it can be read"), "old\n\nnewer");
    }
}
