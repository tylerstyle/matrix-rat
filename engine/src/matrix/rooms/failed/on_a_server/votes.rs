//! The server cannot be reached for a while, and the app is closed and started again meanwhile.

use matrix_sdk::ruma::events::poll::unstable_start::{
    NewUnstablePollStartEventContent, UnstablePollAnswer, UnstablePollStartContentBlock,
    UnstablePollStartEventContent,
};

use matrix_sdk::ruma::user_id;

use super::*;

/// Longer than the test runs, until it says otherwise.
const LONG: Duration = Duration::from_secs(3600);

const START: &str = "org.matrix.msc3381.poll.start";
const RESPONSE: &str = "org.matrix.msc3381.poll.response";

impl Bob {
    /// Alice gets the keys of an encrypted room only on a device that bob knows. He asked for hers as he
    /// invited her, maybe before this one had told its own, and not every server says that it has since.
    async fn knows_the_device_behind(&self, proxy: &Proxy) {
        let is_told = async {
            while !(proxy.answers("/keys/upload").iter()).any(|answer| answer.status == 200) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        in_time("her device has told its keys", is_told).await;
        let alice = user_id!("@alice:localhost");
        let asked = crate::matrix::direct::identity_now(&self.client, alice).await;
        assert!(asked.is_ok(), "bob asks for her devices");
    }

    /// Asks something, and says what the server calls it.
    async fn asks(&self, question: &str, answers: [&str; 2]) -> String {
        let answers = answers.map(|id| UnstablePollAnswer::new(id, id));
        let answers = answers.to_vec().try_into().unwrap();
        let asks = UnstablePollStartContentBlock::new(question, answers);
        let asks = NewUnstablePollStartEventContent::plain_text(question, asks);
        let asks = self.room.send(UnstablePollStartEventContent::New(asks));
        let sent = in_time("bob asks", async { asks.await }).await;
        sent.unwrap().response.event_id.to_string()
    }
}

impl Alice {
    /// The app is closed, and started again. Her room is open then.
    async fn starts_again(&mut self) {
        self.handle.send(MatrixCmd::Shutdown);
        let ends = async { while self.events.recv().await.is_some() {} };
        in_time("the worker ends", ends).await;
        (self.handle, self.events) = spawn_that_asks_for_older(paths_in(&self.root));
        self.handle.send(MatrixCmd::OpenRoom {
            room_id: self.room_id.clone(),
            generation: 1,
        });
    }

    /// Her timeline once `ready` accepts it. (What is said of the connection meanwhile does not matter.)
    async fn shows(&mut self, what: &str, ready: impl Fn(&[Message]) -> bool) -> Vec<Message> {
        let shown = async {
            loop {
                if let MatrixEvent::Timeline { messages, .. } =
                    self.events.recv().await.expect("worker stopped")
                    && ready(&messages)
                {
                    return messages;
                }
            }
        };
        in_time(what, shown).await
    }
}

/// Whether alice is shown to have voted for `answer` in `poll`, and that it waits or not.
fn has_voted(messages: &[Message], poll: &str, answer: &str, waits: bool) -> bool {
    let Some(message) = message_of(messages, poll) else {
        return false;
    };
    let answers = message.poll.iter().flat_map(|poll| &poll.answers);
    let ours: Vec<_> = answers.filter(|it| it.own).map(|it| &it.text).collect();
    ours == [answer] && message.waits.vote == waits
}

/// Her own poll with this `question`.
fn asked<'a>(messages: &'a [Message], question: &str) -> Option<&'a Message> {
    let asks = |it: &&Message| {
        let poll = it.poll.as_ref();
        it.own && poll.is_some_and(|poll| poll.question == question)
    };
    messages.iter().find(asks)
}

/// What alice has asked, as bob can read it.
fn questions(seen: &[Value]) -> Vec<&Value> {
    let hers = seen
        .iter()
        .filter(|event| event["type"] == START && event["sender"] == "@alice:localhost");
    hers.map(|event| &event["content"][START]["question"]["org.matrix.msc1767.text"])
        .collect()
}

/// Bob asks something. While the server cannot be reached alice votes, and asks something herself, which she
/// changes at once. It is the same in a room that is encrypted, where bob has to have the keys.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn a_vote_and_a_changed_poll_wait_until_the_server_can_be_reached_after_a_restart_too() {
    logs();
    let pid = std::process::id();
    for encrypted in [false, true] {
        let proxy = Proxy::start(&homeserver()).await;
        let bob = Bob::with_a_room_that_is(format!("vote {encrypted} {pid}"), encrypted).await;
        let mut alice = Alice::in_the_room_of(&bob, proxy.url.clone(), "vote").await;
        bob.knows_the_device_behind(&proxy).await;
        let poll = bob.asks("where", ["here", "there"]).await;
        let is_read = |messages: &[Message]| {
            message_of(messages, &poll).is_some_and(|message| message.poll.is_some())
        };
        alice.until("the poll", is_read).await;

        proxy.down_for(LONG);
        let room_id = alice.room_id.clone();
        alice.handle.send(MatrixCmd::VotePoll {
            room_id: room_id.clone(),
            poll_event_id: poll.clone(),
            answers: vec!["there".to_owned()],
        });
        let waits = |messages: &[Message]| has_voted(messages, &poll, "there", true);
        alice.shows("her vote waits", waits).await;
        let answers = || vec!["now".to_owned(), "later".to_owned()];
        alice.handle.send(MatrixCmd::SendPoll {
            room_id: room_id.clone(),
            question: "when".to_owned(),
            answers: answers(),
            disclosed: true,
            max_selections: 1,
        });
        let is_there = |messages: &[Message]| asked(messages, "when").is_some();
        let messages = alice.shows("her poll", is_there).await;
        alice.handle.send(MatrixCmd::EditPoll {
            room_id,
            item: asked(&messages, "when").unwrap().item.clone().unwrap(),
            question: "why".to_owned(),
            answers: answers(),
            disclosed: true,
            max_selections: 1,
        });
        let both_wait = |messages: &[Message]| {
            let is_changed = asked(messages, "why").is_some_and(|it| it.held && !it.edited);
            waits(messages) && is_changed && asked(messages, "when").is_none()
        };
        alice.shows("both wait", both_wait).await;
        alice.starts_again().await;
        alice.shows("both wait after the start", both_wait).await;

        proxy.down_for(Duration::ZERO);
        let are_out = |messages: &[Message]| {
            let is_out = |it: &Message| it.state == SendState::Sent && !it.held && !it.edited;
            has_voted(messages, &poll, "there", false) && asked(messages, "why").is_some_and(is_out)
        };
        alice.shows("both are out", are_out).await;
        let is_vote = |event: &Value| event["type"] == RESPONSE;
        let both = |seen: &[Value]| seen.iter().any(is_vote) && !questions(seen).is_empty();
        let seen = bob.sees_soon("both", both).await;
        let votes: Vec<_> = seen.iter().filter(|event| is_vote(event)).collect();
        assert_eq!(votes.len(), 1, "encrypted: {encrypted}");
        let answered = &votes[0]["content"][RESPONSE]["answers"];
        assert_eq!(answered, &serde_json::json!(["there"]));
        assert_eq!(questions(&seen), ["why"], "encrypted: {encrypted}");
        let sent = proxy.seen("/send/");
        assert!(!sent.is_empty());
        for request in sent {
            let is_secret = request.path.contains("/send/m.room.encrypted/");
            assert_eq!(is_secret, encrypted, "what the server gets to see");
        }
        alice.end().await;
        bob.end().await;
    }
}
