//! The server refused something before the timeline was told that there is anything to send
//! (`held_up::refused` says how that comes). It is shown as refused all the same, and the user can try it
//! again or throw it away.
//!
//! The SDK is only that slow where much else is going on. So most of this is done without a connection: the
//! queue is off, and what it holds is marked as refused in the store, as the SDK would do it. The timeline
//! hears nothing of that.

use matrix_sdk::attachment::{AttachmentConfig, Thumbnail};
use matrix_sdk::ruma::{OwnedTransactionId, uint};
use matrix_sdk_base::store::QueueWedgeError;

use super::not_loaded::{LONG, THREAD};
use super::told::in_the_thread;
use super::*;
use crate::picture_metadata::Metadata;
use crate::upload::tests::bytes;

/// So long nothing has to come for it to be over.
const QUIET: Duration = Duration::from_millis(500);

const WORDS: &str = "not for this room";
const FILE: &str = "notes.txt";
const PICTURE: &str = "picture.png";

/// What is refused.
#[derive(Clone, Copy, Debug)]
enum What {
    Message,
    InTheThread,
    File,
    /// Its small version: that goes first, and the file waits for it.
    Picture,
    /// Of our message.
    Deletion,
}

const ALL: [What; 5] = [
    What::Message,
    What::InTheThread,
    What::File,
    What::Picture,
    What::Deletion,
];

impl What {
    /// What the server refuses then.
    fn refused(self) -> Refused {
        match self {
            Self::Message | Self::InTheThread => Refused::Message(WORDS),
            Self::File | Self::Picture => Refused::File,
            Self::Deletion => Refused::Deletion,
        }
    }

    /// The number of the timeline that shows it.
    fn timeline(self) -> u64 {
        match self {
            Self::InTheThread => THREAD,
            Self::Message | Self::File | Self::Picture | Self::Deletion => 1,
        }
    }

    /// The message that it is, or that it is about, as it is shown.
    fn of(self, messages: &[Message]) -> Option<&Message> {
        let says = |word| {
            let mut ours = messages.iter().filter(|message| message.own);
            ours.find(|message| message.body.contains(word))
        };
        match self {
            Self::Message | Self::InTheThread => says(WORDS),
            Self::File => says(FILE),
            Self::Picture => says(PICTURE),
            Self::Deletion => message_of(messages, MINE),
        }
    }
}

/// It is shown as if it went, or had to wait.
fn is_on_its_way(message: &Message) -> bool {
    let is_shown = message.state == SendState::Sending || message.kind == MsgKind::Redacted;
    is_shown && !message.failed_any()
}

/// It is said to be refused, and nothing else.
fn is_refused(message: &Message) -> bool {
    let is_waiting = message.is_waiting() || message.changes_waiting() > 0;
    message.failed_for_good() && !is_waiting && message.upload.is_none()
}

/// Nothing is said of it any more: the server has it.
fn is_out(message: &Message) -> bool {
    message.state == SendState::Sent && !message.failed_any() && message.changes_waiting() == 0
}

/// It is shown as a message that was deleted for good.
fn is_deleted(message: &Message) -> bool {
    message.kind == MsgKind::Redacted && is_out(message)
}

/// What the send queue keeps of an answer of the server.
fn answer(words: &str) -> QueueWedgeError {
    let msg = format!("the server returned an error: [400 / M_UNKNOWN] {words}");
    QueueWedgeError::GenericApiError { msg }
}

impl Stage {
    async fn without_a_connection() -> Self {
        let stage = Self::with_patience(Refused::Poll, 0, LONG).await;
        stage.hears([Input::NetworkGone]);
        stage
    }

    /// Sends it, or deletes ours.
    async fn does(&mut self, what: What) {
        match what {
            What::Message => self.send(WORDS).await,
            What::InTheThread => self.sends_in_the_thread(WORDS).await,
            What::File => {
                let sends = MatrixCmd::SendFiles {
                    metadata: Metadata::Keep,
                    send: 1,
                    room_id: ROOM.to_owned(),
                    files: vec![bytes(FILE, "text/plain", b"notes").into()],
                    caption: None,
                    reply_to: None,
                    noted: Vec::new(),
                };
                self.handle(sends).await;
            }
            What::Picture => {
                let small = Thumbnail {
                    data: b"the small version".to_vec(),
                    content_type: mime::IMAGE_PNG,
                    height: uint!(3),
                    width: uint!(4),
                    size: uint!(17),
                };
                let config = AttachmentConfig::new().thumbnail(Some(small));
                let file = b"the whole file".to_vec();
                let room = self.client.get_room(ROOM.try_into().unwrap()).unwrap();
                let queue = room.send_queue();
                let sends = queue.send_attachment(PICTURE, mime::IMAGE_PNG, file, config);
                sends.await.unwrap();
            }
            What::Deletion => self.delete(ItemRef::Event(MINE.to_owned())).await,
        }
    }

    /// The user asks for this where `what` is shown.
    async fn asks(&mut self, what: What, command: MatrixCmd) {
        self.handle(match what {
            What::InTheThread => in_the_thread(command),
            What::Message | What::File | What::Picture | What::Deletion => command,
        })
        .await;
    }

    async fn tries_again(&mut self, what: What, item: ItemRef) {
        let room_id = ROOM.to_owned();
        self.asks(what, MatrixCmd::Retry { room_id, item }).await;
    }

    async fn throws_away(&mut self, what: What, item: ItemRef) {
        let room_id = ROOM.to_owned();
        let throws_away = match what {
            What::Deletion => MatrixCmd::Discard { room_id, item },
            What::Message | What::InTheThread | What::File | What::Picture => MatrixCmd::Redact {
                room_id,
                item,
                reason: None,
            },
        };
        self.asks(what, throws_away).await;
    }

    /// Until the chat shows `what` in this way.
    async fn until_it(&mut self, what: What, ready: fn(&Message) -> bool) -> Message {
        let is_so = |messages: &[Message]| what.of(messages).is_some_and(ready);
        let messages = self.until_in(what.timeline(), is_so).await;
        what.of(&messages).unwrap().clone()
    }

    /// It waits without a connection, and is refused then. The timeline does not hear of it.
    async fn refuses_unheard(&mut self, what: What, why: QueueWedgeError) -> Message {
        self.does(what).await;
        self.until_it(what, is_on_its_way).await;
        self.marks_the_first(Some(why)).await;
        self.hears([Input::Refused(ROOM.try_into().unwrap())]);
        self.until_it(what, is_refused).await
    }

    /// Marks in the store that the first in the queue was refused, or was not.
    async fn marks_the_first(&self, refused: Option<QueueWedgeError>) {
        let room = ROOM.try_into().unwrap();
        let number = self.first_number().await;
        let store = self.client.state_store();
        let marks = store.update_send_queue_request_status(room, &number, refused);
        marks.await.unwrap();
    }

    async fn first_number(&self) -> OwnedTransactionId {
        let store = self.client.state_store();
        let queue = store.load_send_queue_requests(ROOM.try_into().unwrap());
        queue.await.unwrap().remove(0).transaction_id
    }

    /// The chat is shown anew, and nothing has happened in the queue: bob writes something.
    async fn is_shown_anew(&mut self, what: What) -> Message {
        let thread = matches!(what, What::InTheThread).then_some(BOBS);
        let event = said(ROOM, "$later:localhost", "@bob:localhost", "later", thread);
        let room = json!({ "timeline": { "events": [event] } });
        self.syncs.lock().unwrap().push_back(room);
        let settings = matrix_sdk::config::SyncSettings::default();
        self.client.sync_once(settings).await.unwrap();
        let is_there = |messages: &[Message]| messages.iter().any(|it| it.body == "later");
        let messages = self.until_in(what.timeline(), is_there).await;
        what.of(&messages).expect("it is there").clone()
    }

    /// All the ways in which the chat shows `what` from now on, until it is `over` and nothing new comes for
    /// a while.
    async fn all_shown(&mut self, what: What, over: impl Fn(&Message) -> bool) -> Vec<Message> {
        let mut all = Vec::new();
        loop {
            let shown = self.shown.remove(&what.timeline());
            all.extend(shown.and_then(|messages| what.of(&messages).cloned()));
            let patience = if all.last().is_some_and(&over) {
                QUIET
            } else {
                Duration::from_secs(15)
            };
            if tokio::time::timeout(patience, self.next()).await.is_err() {
                return all;
            }
        }
    }

    /// Waits until the server was asked so often for what it refuses.
    async fn until_asked(&self, what: What, times: usize) {
        let is_so = async {
            let asked = || {
                let requests = self.server.requests();
                let its = requests.iter().filter(|it| what.refused().matches(it));
                its.count()
            };
            while asked() != times {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let is_so = tokio::time::timeout(Duration::from_secs(15), is_so).await;
        is_so.unwrap_or_else(|_| panic!("{what:?} is not asked for {times} times"));
    }

    /// Of everything in the queue whether it was refused.
    async fn queue(&self) -> Vec<bool> {
        let store = self.client.state_store();
        let queue = store.load_send_queue_requests(ROOM.try_into().unwrap());
        let queue = queue.await.unwrap();
        queue.iter().map(|one| one.is_wedged()).collect()
    }

    async fn until_the_queue_is(&self, wanted: &[bool]) {
        let is_so = async {
            while self.queue().await != wanted {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let is_so = tokio::time::timeout(Duration::from_secs(15), is_so).await;
        is_so.unwrap_or_else(|_| panic!("the queue is never {wanted:?}"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_was_refused_before_the_timeline_knew_of_it_is_shown_so_and_tried_again() {
    for what in ALL {
        let mut stage = Stage::without_a_connection().await;
        if matches!(what, What::InTheThread) {
            stage.opens_the_thread().await;
        }
        let refused = stage.refuses_unheard(what, answer("too long")).await;
        let why = refused.send_error.or(refused.delete_error);
        assert!(why.is_some_and(|why| why.contains("too long")), "{what:?}");
        assert!(!refused.send_lost, "{what:?}");

        stage.tries_again(what, refused.item.unwrap()).await;
        stage.until_it(what, is_on_its_way).await;
        assert!(!stage.queue().await.contains(&true), "{what:?}");
        stage.hears([Input::Restarts, Input::Began, Input::Answered]);
        stage.until_it(what, is_out).await;
        stage.until_the_queue_is(&[]).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_was_refused_before_the_timeline_knew_of_it_can_be_thrown_away() {
    for what in ALL {
        let mut stage = Stage::without_a_connection().await;
        if matches!(what, What::InTheThread) {
            stage.opens_the_thread().await;
        }
        let refused = stage.refuses_unheard(what, answer("no")).await;
        stage.throws_away(what, refused.item.unwrap()).await;
        if matches!(what, What::Deletion) {
            assert_eq!(refused.kind, MsgKind::Redacted);
            let is_back = |message: &Message| message.body == "original" && is_out(message);
            stage.until_it(what, is_back).await;
        } else {
            let is_gone = |messages: &[Message]| what.of(messages).is_none();
            stage.until_in(what.timeline(), is_gone).await;
        }
        stage.until_the_queue_is(&[]).await;
    }
}

/// The browser may have lost what was to be sent. To try that again is no use, and it is not offered.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_was_lost_before_the_timeline_knew_of_it_is_shown_so() {
    let mut stage = Stage::without_a_connection().await;
    let lost = QueueWedgeError::MissingMediaContent;
    let refused = stage.refuses_unheard(What::File, lost).await;
    assert!(refused.send_lost);
}

/// This is where it comes from: the room is on, as a message before it has just gone out, and the SDK
/// sends the next one while it still has to say that there is one. (Mostly it says it in time. Then this is
/// what every refusal is like.)
#[tokio::test(flavor = "multi_thread")]
async fn what_is_refused_right_behind_a_message_that_goes_out_is_shown_so_and_tried_again() {
    for what in ALL {
        let mut stage = Stage::new(what.refused(), 403).await;
        stage.send(HELD_BACK).await;
        stage.until_sent(Refused::Message(HELD_BACK)).await;
        if matches!(what, What::InTheThread) {
            stage.opens_the_thread().await;
        }
        stage.does(what).await;
        stage.until_the_queue_is(&[false, false]).await;
        stage.permits.add_permits(1);
        stage.until_the_queue_is(&[true]).await;
        let refused = stage.until_it(what, is_refused).await;

        stage.accept();
        stage.tries_again(what, refused.item.unwrap()).await;
        stage.until_it(what, is_out).await;
        stage.until_the_queue_is(&[]).await;
    }
}

/// The chat was shown anew while it was tried again, and not for that. Then the server refuses it with the
/// same words.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_refused_again_for_the_same_reason_is_shown_so_again() {
    for what in ALL {
        let mut stage = Stage::without_a_connection().await;
        if matches!(what, What::InTheThread) {
            stage.opens_the_thread().await;
        }
        let refused = stage.refuses_unheard(what, answer("too long")).await;
        stage.marks_the_first(None).await;
        let now = stage.is_shown_anew(what).await;
        assert!(is_on_its_way(&now), "{what:?}");

        stage.marks_the_first(Some(answer("too long"))).await;
        stage.hears([Input::Refused(ROOM.try_into().unwrap())]);
        let again = stage.until_it(what, is_refused).await;
        assert_eq!(again.send_error, refused.send_error, "{what:?}");
        assert_eq!(again.delete_error, refused.delete_error, "{what:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_server_refuses_twice_is_shown_as_refused_in_the_end() {
    for what in ALL {
        let mut stage = Stage::new(what.refused(), 403).await;
        if matches!(what, What::InTheThread) {
            stage.opens_the_thread().await;
        }
        stage.does(what).await;
        let refused = stage.until_it(what, is_refused).await;
        stage.until_asked(what, 1).await;
        stage.tries_again(what, refused.item.unwrap()).await;
        stage.until_asked(what, 2).await;
        let messages = stage.all_shown(what, is_refused).await;
        assert!(messages.last().is_some_and(is_refused), "{what:?}");
    }
}

/// The user throws it away: the queue has lost it, and the timeline has not heard of that yet. The message
/// is still there, and a change of it that the user keeps must not be taken for lost with it.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_deletion_that_is_thrown_away_is_never_shown_as_done() {
    let what = What::Deletion;
    for is_heard in [false, true] {
        let mut stage = Stage::without_a_connection().await;
        let refused = stage.refuses_unheard(what, answer("no")).await;
        if is_heard {
            stage.throws_away(what, refused.item.unwrap()).await;
        } else {
            let (store, number) = (stage.client.state_store(), stage.first_number().await);
            let goes = store.remove_send_queue_request(ROOM.try_into().unwrap(), &number);
            assert!(goes.await.unwrap());
            stage.hears([Input::Changed(ROOM.try_into().unwrap())]);
        }
        let over = |message: &Message| match is_heard {
            true => message.kind == MsgKind::Text && is_out(message),
            false => message.kind == MsgKind::Redacted && is_on_its_way(message),
        };
        let messages = stage.all_shown(what, over).await;
        assert!(!messages.iter().any(is_deleted), "{is_heard}");
        assert!(messages.last().is_some_and(over), "{is_heard}");
    }
}

/// It is gone from the queue a moment before the timeline hears that it is out.
#[tokio::test(flavor = "multi_thread")]
async fn a_deletion_that_goes_out_is_never_said_to_be_refused() {
    let what = What::Deletion;
    for is_tried_again in [false, true] {
        let mut stage = Stage::without_a_connection().await;
        if is_tried_again {
            let refused = stage.refuses_unheard(what, answer("no")).await;
            stage.tries_again(what, refused.item.unwrap()).await;
        } else {
            stage.does(what).await;
        }
        stage.until_it(what, is_on_its_way).await;
        stage.hears([Input::Restarts, Input::Began, Input::Answered]);
        stage.until_the_queue_is(&[]).await;
        let messages = stage.all_shown(what, is_deleted).await;
        assert!(
            !messages.iter().any(Message::failed_any),
            "{is_tried_again}"
        );
        assert!(messages.last().is_some_and(is_deleted), "{is_tried_again}");
    }
}
