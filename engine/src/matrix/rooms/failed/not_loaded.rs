//! What waits is marked also where nothing that is shown says why: while there is no connection, and
//! behind something that was refused in another conversation of the room.

use super::*;

/// Longer than any test runs.
pub(super) const LONG: Duration = Duration::from_secs(3600);
/// The number of the thread's timeline, and of the room's once it is shown again.
pub(super) const THREAD: u64 = 2;
const ROOM_AGAIN: u64 = 3;

impl Stage {
    pub(super) fn hears(&self, all: impl IntoIterator<Item = Input>) {
        for input in all {
            self.keeper.outbox().tell(input);
        }
    }

    pub(super) async fn until_in(
        &mut self,
        generation: u64,
        ready: impl Fn(&[Message]) -> bool,
    ) -> Vec<Message> {
        timeline_where(&mut self.events, ROOM, generation, ready).await
    }

    /// The thread below bob's message, in place of the room.
    pub(super) async fn opens_the_thread(&mut self) {
        self.handle(MatrixCmd::OpenThread {
            room_id: ROOM.to_owned(),
            root: BOBS.to_owned(),
            generation: THREAD,
        })
        .await;
        let is_there = |messages: &[Message]| message_of(messages, BOBS).is_some();
        self.until_in(THREAD, is_there).await;
    }

    pub(super) async fn sends_in_the_thread(&mut self, text: &str) {
        self.handle(MatrixCmd::InThread {
            root: BOBS.to_owned(),
            command: Box::new(MatrixCmd::Send {
                send: 0,
                room_id: ROOM.to_owned(),
                message: text_of(text),
                reply_to: None,
            }),
        })
        .await;
    }
}

fn failed(messages: &[Message], body: &str) -> bool {
    echo(messages, body).is_some_and(|message| message.state == SendState::Failed)
}

fn waits(messages: &[Message], event: &str) -> ChangesWaiting {
    message_of(messages, event).map_or_else(Default::default, |message| message.waits)
}

/// None of it has failed, and none of it goes. All of it is said to wait, and nothing any more once it
/// has gone.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_written_and_changed_without_a_connection_is_said_to_wait() {
    let mut stage = Stage::with_patience(Refused::Edit, 0, LONG).await;
    stage.hears([Input::NetworkGone]);
    stage.send("hello").await;
    stage.edit_mine("changed").await;
    stage.react_to_bobs().await;
    let all_wait = |messages: &[Message]| {
        held(messages, "hello") && waits(messages, MINE).edit && waits(messages, BOBS).reaction
    };
    let messages = stage.until(all_wait).await;
    assert!(messages.iter().all(|message| !message.failed_any()));

    stage.delete(ItemRef::Event(MINE.to_owned())).await;
    stage.until(|messages| waits(messages, MINE).deletion).await;
    assert_eq!(stage.sent(Refused::Deletion), 0);

    stage.hears([Input::Restarts, Input::Began, Input::Answered]);
    let nothing_waits = |messages: &[Message]| {
        let none = ChangesWaiting::default();
        gone_out(messages, "hello") && messages.iter().all(|message| message.waits == none)
    };
    stage.until(nothing_waits).await;
    stage.until_sent(Refused::Deletion).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_written_in_a_thread_waits_behind_what_was_refused_in_the_room() {
    let mut stage = Stage::new(Refused::Message("first"), 403).await;
    stage.send("first").await;
    let messages = stage.until(|messages| failed(messages, "first")).await;
    let first = transaction(&messages, "first");
    stage.opens_the_thread().await;
    stage.sends_in_the_thread("in there").await;
    let messages = stage
        .until_in(THREAD, |messages| held(messages, "in there"))
        .await;
    assert!(messages.iter().all(|message| !message.failed_any()));

    stage.delete(first).await;
    stage
        .until_in(THREAD, |messages| gone_out(messages, "in there"))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_written_in_the_room_waits_behind_what_was_refused_in_a_thread() {
    let mut stage = Stage::new(Refused::Message("in there"), 403).await;
    stage.opens_the_thread().await;
    stage.sends_in_the_thread("in there").await;
    stage
        .until_in(THREAD, |messages| failed(messages, "in there"))
        .await;
    stage
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: ROOM_AGAIN,
        })
        .await;
    stage.send("after").await;
    stage.edit_mine("changed").await;
    let both_wait = |messages: &[Message]| held(messages, "after") && waits(messages, MINE).edit;
    let messages = stage.until_in(ROOM_AGAIN, both_wait).await;
    assert!(messages.iter().all(|message| !message.failed_any()));
}
