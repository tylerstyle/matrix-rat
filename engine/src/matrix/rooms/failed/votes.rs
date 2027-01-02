//! A vote of ours that does not go out at once: the poll says so, until the server has the vote or has
//! refused it.

use std::sync::atomic::AtomicUsize;

use matrix_sdk::Client;
use matrix_sdk::ruma::OwnedRoomId;

use super::not_loaded::LONG;
use super::*;
use crate::matrix::held_up::{self, InQueue, in_queue};

const POLL: &str = "$poll:localhost";
/// The number of the room's timeline once it is opened again.
const ROOM_AGAIN: u64 = 3;

/// What the poll says of our vote.
#[derive(Debug, PartialEq, Eq)]
struct Says {
    /// The answers we have voted for.
    votes: Vec<String>,
    waits: bool,
    refused: bool,
}

fn says(votes: &str, waits: bool, refused: bool) -> Says {
    Says {
        votes: vec![votes.to_owned()],
        waits,
        refused,
    }
}

fn said_of(messages: &[Message]) -> Option<Says> {
    let message = message_of(messages, POLL)?;
    let answers = message.poll.as_ref()?.answers.iter();
    Some(Says {
        votes: answers
            .filter(|it| it.own)
            .map(|it| it.text.clone())
            .collect(),
        waits: message.waits.vote,
        refused: message.vote_error.is_some(),
    })
}

impl Stage {
    /// Bob asks something.
    async fn with_a_poll(mut self) -> Self {
        let answer = |id: &str| json!({ "id": id, "org.matrix.msc1767.text": id });
        let mut poll = said(ROOM, POLL, "@bob:localhost", "", None);
        poll["type"] = "org.matrix.msc3381.poll.start".into();
        poll["content"] = json!({
            "org.matrix.msc1767.text": "which",
            "org.matrix.msc3381.poll.start": {
                "question": { "org.matrix.msc1767.text": "which" },
                "kind": "org.matrix.msc3381.poll.disclosed",
                "max_selections": 1,
                "answers": [answer("one"), answer("other"), answer(HELD_BACK)],
            },
        });
        self.brings(poll).await;
        self.until(|messages| said_of(messages).is_some()).await;
        self
    }

    async fn votes(&mut self, answer: &str) {
        self.handle(MatrixCmd::VotePoll {
            room_id: ROOM.to_owned(),
            poll_event_id: POLL.to_owned(),
            answers: vec![answer.to_owned()],
        })
        .await;
    }

    /// Until the poll says `this`. Gives the message.
    async fn until_it_says(&mut self, this: Says) -> Message {
        let messages = self
            .until(|messages| said_of(messages).as_ref() == Some(&this))
            .await;
        message_of(&messages, POLL).unwrap().clone()
    }

    /// From now on the queues are looked up by `look`. (What the chats know stays.)
    fn looks_up_by<Look>(
        &mut self,
        look: impl Fn(Client, OwnedRoomId) -> Look + Send + Sync + 'static,
    ) where
        Look: Future<Output = Option<InQueue>> + Send + 'static,
    {
        let (events, queues) = (&self.timelines.events, &self.timelines.queues);
        let (events, queues) = (events.clone(), queues.clone());
        let outbox = self.keeper.outbox();
        let tells = held_up::tells(self.client.clone(), outbox, events, queues, look);
        let before = self.timelines.held_up.replace(crate::rt::spawn(tells));
        before.unwrap().abort();
    }

    /// Bob writes it, and the chat shows it. Gives what the poll says then.
    async fn bob_says(&mut self, text: &str) -> Option<Says> {
        let event = said(
            ROOM,
            &format!("${text}:localhost"),
            "@bob:localhost",
            text,
            None,
        );
        self.brings(event).await;
        let is_there = |messages: &[Message]| messages.iter().any(|it| it.body == text);
        said_of(&self.until(is_there).await)
    }

    /// For which answers the server was sent a vote, in this order.
    fn voted(&self) -> Vec<&'static str> {
        let requests = self.server.requests();
        let votes = requests.iter().filter(|it| Refused::Vote.matches(it));
        let all = ["one", "other", HELD_BACK];
        votes
            .filter_map(|it| {
                all.into_iter()
                    .find(|id| it.body.contains(&format!("\"{id}\"")))
            })
            .collect()
    }
}

/// There is no connection. Whoever votes again has one vote, as always, and one thing that waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_vote_is_said_to_wait_until_it_can_be_sent() {
    let stage = Stage::with_patience(Refused::Vote, 0, LONG).await;
    let mut stage = stage.with_a_poll().await;
    stage.hears([Input::NetworkGone]);
    for answer in ["one", "other"] {
        stage.votes(answer).await;
        let message = stage.until_it_says(says(answer, true, false)).await;
        assert_eq!(message.changes_waiting(), 1);
        assert!(!message.failed_any());
    }
    assert_eq!(stage.sent(Refused::Vote), 0);

    stage.hears([Input::Restarts, Input::Began, Input::Answered]);
    stage.until_it_says(says("other", false, false)).await;
    let all = async {
        while stage.sent(Refused::Vote) < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let all = tokio::time::timeout(Duration::from_secs(15), all).await;
    all.expect("both are sent");
    assert_eq!(stage.voted(), ["one", "other"]);
}

/// The chat is shown anew with everything that happens in the room. Nothing of that is a reason to look into
/// the queue, and if the store does not answer, the chat goes on with what it knew.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_with_a_vote_that_waits_does_not_wait_for_the_store() {
    let stage = Stage::with_patience(Refused::Vote, 0, LONG).await;
    let mut stage = stage.with_a_poll().await;
    stage.hears([Input::NetworkGone]);
    stage.votes("one").await;
    stage.until_it_says(says("one", true, false)).await;

    let looks = Arc::new(AtomicUsize::new(0));
    let counts = looks.clone();
    stage.looks_up_by(move |client, room| {
        counts.fetch_add(1, Ordering::SeqCst);
        in_queue(client, room)
    });
    for text in ["first", "second", "third"] {
        assert_eq!(stage.bob_says(text).await, Some(says("one", true, false)));
    }
    assert!(looks.load(Ordering::SeqCst) <= 1);

    stage.looks_up_by(|_, _| std::future::pending());
    assert_eq!(stage.bob_says("last").await, Some(says("one", true, false)));
    stage.votes("other").await;
    stage.until_it_says(says("other", true, false)).await;
    stage.hears([Input::Restarts, Input::Began, Input::Answered]);
    stage.until_it_says(says("other", false, false)).await;
}

/// The server has it and has not answered yet, and so it is in the queue still.
#[tokio::test(flavor = "multi_thread")]
async fn a_vote_that_goes_out_at_once_is_not_said_to_wait() {
    let stage = Stage::new(Refused::Vote, 0).await;
    let mut stage = stage.with_a_poll().await;
    stage.votes(HELD_BACK).await;
    stage.until_sent(Refused::Vote).await;
    let later = said(ROOM, "$later:localhost", "@bob:localhost", "later", None);
    stage.brings(later).await;
    let is_there = |messages: &[Message]| messages.iter().any(|it| it.body == "later");
    let messages = stage.until(is_there).await;
    assert_eq!(said_of(&messages), Some(says(HELD_BACK, false, false)));
    stage.permits.add_permits(1);
}

/// The first vote is refused once there is a connection. The next waits behind it, until the user has
/// decided about the first.
#[tokio::test(flavor = "multi_thread")]
async fn a_vote_that_was_refused_does_not_wait_and_the_next_one_waits_behind_it() {
    let stage = Stage::with_patience(Refused::Vote, 403, LONG).await;
    let mut stage = stage.with_a_poll().await;
    stage.hears([Input::NetworkGone]);
    stage.votes("one").await;
    stage.until_it_says(says("one", true, false)).await;
    stage.hears([Input::Restarts, Input::Began, Input::Answered]);
    let message = stage.until_it_says(says("one", false, true)).await;
    assert_eq!(message.changes_waiting(), 0);
    assert!(message.failed_for_good());

    stage.votes("other").await;
    let message = stage.until_it_says(says("other", true, true)).await;
    assert_eq!(message.changes_waiting(), 1);

    stage.accept();
    stage.discard(ItemRef::Event(POLL.to_owned())).await;
    stage.until_it_says(says("other", false, false)).await;
}

/// It is not known to have failed, as the timeline says nothing of it. But it waits for the next try.
#[tokio::test(flavor = "multi_thread")]
async fn a_vote_that_is_tried_again_by_itself_is_said_to_wait() {
    let stage = Stage::new(Refused::Vote, CUT).await;
    let mut stage = stage.with_a_poll().await;
    stage.votes("one").await;
    let message = stage.until_it_says(says("one", true, false)).await;
    assert!(!message.failed_any());
    assert_eq!(message.changes_waiting(), 1);
}

/// What waits behind something else that was refused is no different, whoever that was for.
#[tokio::test(flavor = "multi_thread")]
async fn a_vote_waits_behind_a_message_that_was_refused() {
    let stage = Stage::new(Refused::Message("first"), 403).await;
    let mut stage = stage.with_a_poll().await;
    stage.send("first").await;
    let has_failed = |messages: &[Message]| messages.iter().any(Message::failed_any);
    stage.until(has_failed).await;
    stage.votes("one").await;
    let messages = stage
        .until(|messages| said_of(messages) == Some(says("one", true, false)))
        .await;
    let first = transaction(&messages, "first");
    stage.delete(first).await;
    stage.until_it_says(says("one", false, false)).await;
    stage.until_sent(Refused::Vote).await;
}

/// All that is known of it then is in the store. The connection breaks at each try.
#[tokio::test(flavor = "multi_thread")]
async fn a_vote_is_said_to_wait_after_a_restart_and_in_a_room_that_is_opened_later() {
    let stage = Stage::with_patience(Refused::Vote, CUT, LONG).await;
    let mut stage = stage.with_a_poll().await;
    stage.hears([Input::NetworkGone]);
    stage.votes("one").await;
    stage.until_it_says(says("one", true, false)).await;

    let mut stage = stage.starts_anew(LONG).await;
    stage.until_it_says(says("one", true, false)).await;

    stage.opens_the_thread().await;
    stage
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: ROOM_AGAIN,
        })
        .await;
    let waits = |messages: &[Message]| said_of(messages) == Some(says("one", true, false));
    stage.until_in(ROOM_AGAIN, waits).await;

    stage.accept();
    stage.hears([Input::TryAgain(ROOM.try_into().unwrap())]);
    let is_out = |messages: &[Message]| said_of(messages) == Some(says("one", false, false));
    stage.until_in(ROOM_AGAIN, is_out).await;
    stage.until_the_queue_is(&[]).await;
}
