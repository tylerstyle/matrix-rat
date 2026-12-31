//! A change of ours that could not be sent (a message, an edit, a deletion, a reaction)
//! is shown so, holds up what we send after it in the room, and is tried again
//! (`Retry`) or thrown away (`Discard`, or `Redact` for a message): on a stand-in server
//! that refuses what it is told to, the way it is told to.
//!
//! 503 is a failure the SDK takes as passing: it tries three times, then stops the
//! room's queue and keeps the request. 403 is one it does not: the request is parked
//! ("wedged") and blocks the room's queue. Whoever turns the queues (`outbox`) is at work here, with
//! a pause after a failure that no test waits for.

use std::collections::VecDeque;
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
use crate::model::{ChangesWaiting, ItemRef, Message, MsgKind, SendState};

mod not_loaded;
mod noted;
mod told;

const ROOM: &str = "!failed:localhost";
/// A message of ours, and one of bob's, on the server from the start.
const MINE: &str = "$mine:localhost";
const BOBS: &str = "$bobs:localhost";
/// How long a failed message waits before it is tried again by itself.
const PAUSES: &[Duration] = &[Duration::from_secs(3600)];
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
    Reaction,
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
            Self::Reaction => request.path.contains("/send/m.reaction/"),
            Self::Deletion => request.path.contains("/redact/"),
            Self::File => request.path.ends_with("/upload"),
        }
    }
}

/// The room on the stand-in server, open, with what it takes to change it.
struct Stage {
    server: fake::Server,
    client: matrix_sdk::Client,
    timelines: super::Timelines,
    events: crate::matrix::MatrixEventRx,
    left: LeftRooms,
    keeper: Keeper,
    _watches: (
        tokio::sync::watch::Sender<super::IgnoredSet>,
        tokio::sync::watch::Sender<u64>,
    ),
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
        let server = fake::Server::answering(
            json!({ "join": { ROOM: joined } }),
            Box::new(move |request| {
                let path = request.path.as_str();
                if path.ends_with("/sync")
                    && let Some(room) = brings.lock().unwrap().pop_front()
                {
                    let sync = json!({ "next_batch": "s2", "rooms": { "join": { ROOM: room } } });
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
                Some(fake::Reply::Json(
                    json!({ "event_id": format!("$sent{n}:localhost") }).to_string(),
                ))
            }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let left = LeftRooms::default();
        let (timelines, mut events, watches) = live_timelines_of(client.clone(), &left);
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
        Self {
            server,
            client,
            timelines,
            events,
            left,
            keeper,
            _watches: watches,
            status,
            permits,
            syncs,
        }
    }

    /// The server takes everything from now on.
    fn accept(&self) {
        self.status.store(0, Ordering::SeqCst);
    }

    /// The first messages of the room that `ready` accepts.
    async fn until(&mut self, ready: impl Fn(&[Message]) -> bool) -> Vec<Message> {
        timeline_where(&mut self.events, ROOM, 1, ready).await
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
                if let MatrixEvent::ActionFailed(said) = self.events.recv().await.unwrap() {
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
        .until(|messages| message_of(messages, BOBS).is_some_and(|m| m.delete_error.is_some()))
        .await;
    let bobs = message_of(&messages, BOBS).unwrap();
    assert_eq!(bobs.kind, MsgKind::Redacted);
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
    super::mark_held(&mut messages, false);
    assert_eq!(messages[1].waits, ChangesWaiting::default());

    behind[0].edit_error = Some("not allowed in this room".into());
    super::mark_held(&mut behind, false);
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

/// On the dev homeserver, a send fails for real the same way every time: by permission.
/// Bob makes a room, invites alice (the worker) and raises the level needed to send
/// anything (`events_default`) to 50 whenever alice is to fail.
/// 1. Alice's edit is refused and her next message waits; with the level back down,
///    `Retry` sends both, and bob sees the edit.
/// 2. Her reaction is refused; `Discard` takes it back, and bob never sees it.
/// 3. Her deletion of her message is refused; `Discard` keeps the message, with its
///    text (`abort_send` of a deletion of an event on the server puts the content
///    back), and bob still sees it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn failed_changes_can_be_retried_or_discarded() {
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::TimelineEventType;
    use matrix_sdk::ruma::events::room::power_levels::RoomPowerLevelsEventContent;
    use serde_json::Value;

    use crate::matrix::spawn;
    use crate::paths::Paths;

    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
        .with_test_writer()
        .try_init();
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let pid = std::process::id();

    let bob = matrix_sdk::Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    bob.matrix_auth()
        .login_username("bob", "bobpass")
        .initial_device_display_name("matrix-rat failed changes test")
        .send()
        .await
        .unwrap();
    bob.sync_once(SyncSettings::default()).await.unwrap();
    let mut create = CreateRoom::new();
    create.invite = vec!["@alice:localhost".try_into().unwrap()];
    create.name = Some(format!("failed changes {pid}"));
    let bob_room = bob.create_room(create).await.expect("create room");
    let room_id = bob_room.room_id().to_string();
    // Bob's client knows the room's state from the sync.
    let bob_sync = tokio::spawn({
        let bob = bob.clone();
        async move {
            let _ = bob.sync(SyncSettings::default()).await;
        }
    });
    // Sending anything at all takes this level.
    let set_level = |level: i64| {
        let room = bob_room.clone();
        async move {
            let mut levels = tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Ok(levels) = room.power_levels().await {
                        return levels;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await
            .expect("bob knows the room's power levels");
            levels.events_default = level.try_into().unwrap();
            for kind in [
                TimelineEventType::RoomMessage,
                TimelineEventType::Reaction,
                TimelineEventType::RoomRedaction,
            ] {
                levels.events.remove(&kind);
            }
            // Room v12+ forbids listing privileged creators in `users`.
            if let Some(creators) = &levels.rules.privileged_creators {
                for creator in creators.clone() {
                    levels.users.remove(&creator);
                }
            }
            let content = RoomPowerLevelsEventContent::try_from(levels).unwrap();
            room.send_state_event(content).await.unwrap();
        }
    };
    // What bob's server gives him of the room's latest events, as JSON.
    let bob_sees = |room: matrix_sdk::Room| async move {
        let page = room
            .messages(matrix_sdk::room::MessagesOptions::backward())
            .await
            .unwrap();
        page.chunk
            .iter()
            .filter_map(|event| serde_json::from_str::<Value>(event.raw().json().get()).ok())
            .collect::<Vec<Value>>()
    };

    let root = std::env::temp_dir().join(format!("matrix-rat-failed-{pid}"));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver: homeserver.clone(),
        username: "alice".to_owned(),
        password: "alicepass".to_owned().into(),
    });
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) if rooms.iter().any(|r| r.id == room_id) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("the invitation arrives");
    handle.send(MatrixCmd::Join {
        room_id: room_id.clone(),
    });
    // An invitation has no timeline to open: joined first.
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::ActionFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms)
                    if rooms.iter().any(|r| r.id == room_id && !r.is_pending()) =>
                {
                    return;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("alice joins");
    handle.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 1,
    });
    // The worker's timeline once `ready` accepts it.
    macro_rules! until {
        ($what:expr, $ready:expr) => {
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    match events.recv().await.expect("worker stopped") {
                        MatrixEvent::ActionFailed(err) | MatrixEvent::Error(err) => {
                            panic!("{err}")
                        }
                        MatrixEvent::Timeline {
                            room_id: shown,
                            messages,
                            ..
                        } if shown == room_id && ($ready)(&messages[..]) => break messages,
                        _ => {}
                    }
                }
            })
            .await
            .expect($what)
        };
    }
    let text = |body: &str| Outgoing::Text {
        plain: body.to_owned(),
        html: None,
        mentions: None,
    };
    let send = |body: &str| MatrixCmd::Send {
        send: 0,
        room_id: room_id.clone(),
        message: text(body),
        reply_to: None,
    };
    let on_server = |messages: &[Message], body: &str| {
        messages
            .iter()
            .find(|m| m.body == body && matches!(m.item, Some(ItemRef::Event(_))))
            .and_then(|m| m.item.clone())
    };

    // Alice's message, on the server.
    let original = format!("original {pid}");
    handle.send(send(&original));
    let messages = until!("the message is sent", |messages: &[Message]| on_server(
        messages, &original
    )
    .is_some());
    let mine = on_server(&messages, &original).unwrap();
    let ItemRef::Event(mine_id) = mine.clone() else {
        unreachable!()
    };
    let is_mine = |m: &&Message| m.item.as_ref() == Some(&mine);

    // 1. An edit refused, a message held up, both sent by `Retry`.
    set_level(50).await;
    let edited = format!("edited {pid}");
    handle.send(MatrixCmd::Edit {
        send: 0,
        room_id: room_id.clone(),
        item: mine.clone(),
        message: text(&edited),
    });
    until!("the edit fails", |messages: &[Message]| messages
        .iter()
        .find(is_mine)
        .is_some_and(
            |m| m.edit_error.as_deref() == Some("not allowed in this room")
        ));
    let after_edit = format!("after the edit {pid}");
    handle.send(send(&after_edit));
    until!("the message waits", |messages: &[Message]| messages
        .iter()
        .any(|m| m.body == after_edit
            && m.held
            && m.state == SendState::Sending));
    set_level(0).await;
    handle.send(MatrixCmd::Retry {
        room_id: room_id.clone(),
        item: mine.clone(),
    });
    until!("both go out", |messages: &[Message]| messages
        .iter()
        .find(is_mine)
        .is_some_and(|m| m.edit_error.is_none() && m.body == edited)
        && messages.iter().any(|m| m.body == after_edit
            && m.state == SendState::Sent
            && !m.held));
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let seen = bob_sees(bob_room.clone()).await;
            let edit = seen
                .iter()
                .any(|event| event["content"]["m.new_content"]["body"] == edited.as_str());
            let after = seen
                .iter()
                .any(|event| event["content"]["body"] == after_edit.as_str());
            if edit && after {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("bob sees the edit and the message after it");

    // 2. A reaction refused, discarded: bob never sees it.
    set_level(50).await;
    handle.send(MatrixCmd::ToggleReaction {
        room_id: room_id.clone(),
        item: mine.clone(),
        key: "👍".to_owned(),
        shortcode: None,
    });
    until!("the reaction fails", |messages: &[Message]| messages
        .iter()
        .find(is_mine)
        .is_some_and(|m| m.reactions.iter().any(|r| r.failed)));
    let after_reaction = format!("after the reaction {pid}");
    handle.send(send(&after_reaction));
    until!("the message waits", |messages: &[Message]| messages
        .iter()
        .any(|m| m.body == after_reaction && m.held));
    set_level(0).await;
    handle.send(MatrixCmd::Discard {
        room_id: room_id.clone(),
        item: mine.clone(),
    });
    until!(
        "the reaction is gone, the message out",
        |messages: &[Message]| messages
            .iter()
            .find(is_mine)
            .is_some_and(|m| m.reactions.is_empty())
            && on_server(messages, &after_reaction).is_some()
    );
    let seen = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let seen = bob_sees(bob_room.clone()).await;
            if seen
                .iter()
                .any(|event| event["content"]["body"] == after_reaction.as_str())
            {
                return seen;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("bob sees the message after the reaction");
    assert!(
        !seen.iter().any(|event| event["type"] == "m.reaction"),
        "bob never sees the reaction"
    );

    // 3. A deletion refused, discarded: the message stays, here and for bob.
    set_level(50).await;
    handle.send(MatrixCmd::Redact {
        room_id: room_id.clone(),
        item: mine.clone(),
        reason: None,
    });
    until!("the deletion fails", |messages: &[Message]| messages
        .iter()
        .find(is_mine)
        .is_some_and(
            |m| m.delete_error.is_some() && m.kind == MsgKind::Redacted
        ));
    let after_deletion = format!("after the deletion {pid}");
    handle.send(send(&after_deletion));
    until!("the message waits", |messages: &[Message]| messages
        .iter()
        .any(|m| m.body == after_deletion && m.held));
    set_level(0).await;
    handle.send(MatrixCmd::Discard {
        room_id: room_id.clone(),
        item: mine.clone(),
    });
    let messages = until!(
        "the message is back, the next one out",
        |messages: &[Message]| {
            messages
                .iter()
                .find(is_mine)
                .is_some_and(|m| m.delete_error.is_none() && m.kind == MsgKind::Text)
                && on_server(messages, &after_deletion).is_some()
        }
    );
    let back = messages.iter().find(is_mine).unwrap();
    // Its text is back (the risk: `abort_send` of a deletion of an event on the server
    // must put the content back). With the edit or without, by matrix-sdk-ui:
    // where the timeline applies the message's aggregations afresh (`apply_all`), it
    // applies our pending deletion before `resolve_edits`, so the copy the deletion
    // keeps (`unredacted_item`) is the text from before the edit; aborting the deletion
    // (`unredact`) puts that copy back without resolving the edits again. The edit is
    // still on the server and in the event cache: reopening the room, or a restart,
    // shows it again. Left as it is on the reviewer's advice.
    assert!(
        back.body == edited || back.body == original,
        "its text is back: {:?}",
        back.body
    );
    assert!(back.deleted.is_none());
    let seen = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let seen = bob_sees(bob_room.clone()).await;
            if seen
                .iter()
                .any(|event| event["content"]["body"] == after_deletion.as_str())
            {
                return seen;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("bob sees the message after the deletion");
    assert!(
        !seen.iter().any(|event| event["type"] == "m.room.redaction"),
        "no deletion reached the server"
    );
    // Asked of the server: not deleted, its text as it was.
    let event_id = <&matrix_sdk::ruma::EventId>::try_from(mine_id.as_str()).unwrap();
    let original_event = bob_room.event(event_id, None).await.unwrap();
    let original_event: Value = serde_json::from_str(original_event.raw().json().get()).unwrap();
    assert_eq!(
        original_event["content"]["body"],
        Value::from(original.as_str())
    );
    assert!(original_event["unsigned"]["redacted_because"].is_null());

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    bob_sync.abort();
    let _ = bob_room.leave().await;
    let _ = bob.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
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
/// failure was only logged. So is one that is stored, where the UI asked for that.
#[tokio::test(flavor = "multi_thread")]
async fn a_draft_that_cannot_be_stored_is_told() {
    let mut stage = Stage::new(Refused::Message("never said"), 0).await;
    let save = |room_id: &str, tell: bool| MatrixCmd::SaveDraft {
        room_id: room_id.to_owned(),
        text: "kept".to_owned(),
        below_stored: false,
        tell,
    };
    let in_thread = |root: &str| MatrixCmd::InThread {
        root: root.to_owned(),
        command: Box::new(save(ROOM, true)),
    };
    stage.handle(save("!nowhere:localhost", true)).await;
    stage.handle(in_thread("no event id")).await;
    stage.handle(in_thread("$root:localhost")).await;
    stage.handle(save(ROOM, true)).await;
    stage.handle(save(ROOM, false)).await;
    // Drafts are written in place: the answers are there once the commands return.
    let mut refused = Vec::new();
    let mut stored = Vec::new();
    while let Ok(event) = stage.events.try_recv() {
        match event {
            MatrixEvent::DraftNotSaved { room_id, thread } => refused.push((room_id, thread)),
            MatrixEvent::DraftSaved { room_id, thread } => stored.push((room_id, thread)),
            _ => {}
        }
    }
    let root = Some("$root:localhost".to_owned());
    assert_eq!(stored, [(ROOM.to_owned(), root), (ROOM.to_owned(), None)]);
    assert_eq!(
        refused,
        [
            ("!nowhere:localhost".to_owned(), None),
            (ROOM.to_owned(), Some("no event id".to_owned())),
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
            tell: false,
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
