//! The server cannot be reached for a while, and the app is closed and started again meanwhile.

use matrix_sdk::ruma::events::poll::unstable_start::{
    NewUnstablePollStartEventContent, UnstablePollAnswer, UnstablePollStartContentBlock,
    UnstablePollStartEventContent,
};

use super::*;

/// Longer than the test runs, until it says otherwise.
const LONG: Duration = Duration::from_secs(3600);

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

    /// Until `poll` says that she has voted for `answer`, and whether that waits. (What is said of the
    /// connection meanwhile does not matter.)
    async fn has_voted(&mut self, poll: &str, answer: &str, waits: bool) {
        let is_so = |message: &Message| {
            let answers = message.poll.iter().flat_map(|poll| &poll.answers);
            let mut ours = answers.filter(|it| it.own);
            ours.next().is_some_and(|it| it.text == answer) && message.waits.vote == waits
        };
        let shown = async {
            loop {
                if let MatrixEvent::Timeline { messages, .. } =
                    self.events.recv().await.expect("worker stopped")
                    && message_of(&messages, poll).is_some_and(is_so)
                {
                    return;
                }
            }
        };
        in_time("the poll shows her vote", shown).await;
    }
}

/// Bob asks something, and alice votes while the server cannot be reached.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn a_vote_waits_until_the_server_can_be_reached_after_a_restart_too() {
    logs();
    let pid = std::process::id();
    let proxy = Proxy::start(&homeserver()).await;
    let bob = Bob::with_a_room(format!("vote {pid}")).await;
    let mut alice = Alice::in_the_room_of(&bob, proxy.url.clone(), "vote").await;
    let answers = ["here", "there"].map(|id| UnstablePollAnswer::new(id, id));
    let answers = answers.to_vec().try_into().unwrap();
    let asks = UnstablePollStartContentBlock::new("where", answers);
    let asks = NewUnstablePollStartEventContent::plain_text("where", asks);
    let asks = bob.room.send(UnstablePollStartEventContent::New(asks));
    let sent = in_time("bob asks", async { asks.await }).await;
    let poll = sent.unwrap().response.event_id.to_string();
    alice
        .until("the poll", |messages| message_of(messages, &poll).is_some())
        .await;

    proxy.down_for(LONG);
    alice.handle.send(MatrixCmd::VotePoll {
        room_id: alice.room_id.clone(),
        poll_event_id: poll.clone(),
        answers: vec!["there".to_owned()],
    });
    alice.has_voted(&poll, "there", true).await;
    alice.starts_again().await;
    alice.has_voted(&poll, "there", true).await;

    proxy.down_for(Duration::ZERO);
    alice.has_voted(&poll, "there", false).await;
    let is_vote = |event: &Value| event["type"] == "org.matrix.msc3381.poll.response";
    let seen = bob
        .sees_soon("her vote", |seen| seen.iter().any(is_vote))
        .await;
    assert_eq!(seen.iter().filter(|event| is_vote(event)).count(), 1);
    alice.end().await;
    bob.end().await;
}
