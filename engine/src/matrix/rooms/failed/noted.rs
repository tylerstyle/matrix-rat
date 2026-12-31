//! A change of a message that is just being sent waits beside the send queue until that one is out, and
//! gets into the queue then. The SDK does not tell a timeline that is open of this request. If the server
//! refuses it, the chat says so all the same, and the user can decide about it there.

use super::*;

/// What a text is changed into, and the question of a poll.
const BETTER: &str = "changed";
const WHERE: &str = "Where?";

/// What is changed while it is being sent.
#[derive(Clone, Copy)]
enum Changed {
    Text,
    Poll,
}

impl Changed {
    fn is_sent(self) -> MatrixCmd {
        match self {
            Self::Text => MatrixCmd::Send {
                send: 0,
                room_id: ROOM.to_owned(),
                message: text_of(HELD_BACK),
                reply_to: None,
            },
            Self::Poll => poll(HELD_BACK),
        }
    }

    /// What it says once it is changed.
    fn says_then(self) -> &'static str {
        match self {
            Self::Text => BETTER,
            Self::Poll => WHERE,
        }
    }

    fn is_changed(self, item: ItemRef) -> MatrixCmd {
        match self {
            Self::Text => MatrixCmd::Edit {
                send: 7,
                room_id: ROOM.to_owned(),
                item,
                message: text_of(BETTER),
            },
            Self::Poll => MatrixCmd::EditPoll {
                room_id: ROOM.to_owned(),
                item,
                question: WHERE.to_owned(),
                answers: answers(),
                disclosed: true,
                max_selections: 1,
            },
        }
    }
}

fn answers() -> Vec<String> {
    vec!["here".to_owned(), "there".to_owned()]
}

fn poll(question: &str) -> MatrixCmd {
    MatrixCmd::SendPoll {
        room_id: ROOM.to_owned(),
        question: question.to_owned(),
        answers: answers(),
        disclosed: true,
        max_selections: 1,
    }
}

/// What the message, or the poll, says now.
fn says_now(messages: &[Message], event: &str) -> String {
    let message = message_of(messages, event).unwrap();
    let question = message.poll.as_ref().map(|poll| poll.question.clone());
    question.unwrap_or_else(|| message.body.clone())
}

fn why_not_changed<'a>(messages: &'a [Message], event: &str) -> Option<&'a str> {
    message_of(messages, event)?.edit_error.as_deref()
}

/// Nothing is marked any more, and what waited has gone out.
fn goes_on(messages: &[Message]) -> bool {
    messages.iter().all(|message| !message.failed_any()) && gone_out(messages, "after")
}

impl Stage {
    /// Hands over `message`, which the server has then and does not answer. Says its number.
    async fn is_sending(&mut self, message: MatrixCmd) -> ItemRef {
        self.handle(message).await;
        let number = |messages: &[Message]| {
            let items = messages.iter().filter_map(|message| message.item.clone());
            let mut waiting = items.filter(|item| matches!(item, ItemRef::Transaction(_)));
            waiting.next()
        };
        let messages = self.until(|messages| number(messages).is_some()).await;
        let is_there = |request: &crate::matrix::spaces::fake::Request| {
            request.method == "PUT" && request.body.contains(HELD_BACK)
        };
        let came = async {
            while !self.server.requests().iter().any(is_there) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let came = tokio::time::timeout(Duration::from_secs(15), came).await;
        came.expect("the server has it");
        number(&messages).unwrap()
    }

    /// A sync brings the message [`HELD_BACK`], which is `item` here still, before the server answers.
    async fn is_synced(&mut self, item: &ItemRef) {
        let ItemRef::Transaction(number) = item else {
            panic!("it is with the server already");
        };
        let mut event = said(ROOM, HELD, fake::ME, HELD_BACK, None);
        event["unsigned"] = json!({ "transaction_id": number });
        let room = json!({ "timeline": { "events": [event] } });
        self.syncs.lock().unwrap().push_back(room);
        let settings = matrix_sdk::config::SyncSettings::default();
        self.client.sync_once(settings).await.unwrap();
        self.until(|messages| message_of(messages, HELD).is_some())
            .await;
    }

    /// Something in the send queue was refused.
    async fn is_refused(&self) {
        let store = self.client.state_store();
        let looks = async {
            loop {
                let queue = store.load_send_queue_requests(ROOM.try_into().unwrap());
                if queue.await.unwrap().iter().any(|one| one.is_wedged()) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let refused = tokio::time::timeout(Duration::from_secs(15), looks).await;
        refused.expect("nothing was refused");
    }

    /// All that was handed over is in the store.
    pub(super) async fn all_is_stored(&mut self) {
        let is_noted = self.timelines.all_queued_so_far(ROOM);
        is_noted.await.unwrap();
        while self.timelines.actions.join_next().await.is_some() {}
    }

    /// The change that was refused, of a message that was just being sent. The chat was open all the time.
    async fn refuses_a_change(of: Changed) -> Self {
        let mut stage = Self::new(Refused::Edit, 403).await;
        let item = stage.is_sending(of.is_sent()).await;
        stage.handle(of.is_changed(item)).await;
        stage.all_is_stored().await;
        stage.permits.add_permits(1);
        stage.is_refused().await;
        stage
    }

    /// The chat says so, and shows what would be sent. What is written after it waits.
    async fn says_so(&mut self, of: Changed) {
        let is_marked = |messages: &[Message]| why_not_changed(messages, HELD).is_some();
        let messages = self.until(is_marked).await;
        let why = why_not_changed(&messages, HELD);
        assert_eq!(why, Some("not allowed in this room"));
        assert_eq!(says_now(&messages, HELD), of.says_then());
        self.send("after").await;
        self.until(|messages| held(messages, "after")).await;
    }

    async fn goes_on(&mut self) -> Vec<Message> {
        self.until(goes_on).await
    }

    /// The numbers in the send queue of what was refused, as the store has them.
    async fn all_refused(&self) -> Vec<String> {
        let store = self.client.state_store();
        let queue = store.load_send_queue_requests(ROOM.try_into().unwrap());
        let queue = queue.await.unwrap().into_iter();
        let refused = queue.filter(|one| one.is_wedged());
        refused.map(|one| one.transaction_id.to_string()).collect()
    }

    /// A reaction of ours to `event` was refused, and only the store knows of it: its number.
    async fn has_refused_reaction(&self, event: &str) -> String {
        use matrix_sdk::ruma::events::reaction::ReactionEventContent;
        use matrix_sdk::ruma::events::relation::Annotation;
        use matrix_sdk_base::store::{QueueWedgeError, SerializableEventContent};
        let room = ROOM.try_into().unwrap();
        let reaction = Annotation::new(event.try_into().unwrap(), "👍".to_owned());
        let reaction = ReactionEventContent::new(reaction);
        let reaction = SerializableEventContent::new(&reaction.into()).unwrap();
        let store = self.client.state_store();
        let now = matrix_sdk::ruma::MilliSecondsSinceUnixEpoch::now();
        let number = "by-hand";
        let writes = store.save_send_queue_request(room, number.into(), now, reaction.into(), 0);
        writes.await.unwrap();
        let msg = "the server returned an error: [403 / M_FORBIDDEN] no".to_owned();
        let wrong = QueueWedgeError::GenericApiError { msg };
        let marks = store.update_send_queue_request_status(room, number.into(), Some(wrong));
        marks.await.unwrap();
        number.to_owned()
    }

    async fn is_sent_by_retry(of: Changed) {
        let mut stage = Self::refuses_a_change(of).await;
        stage.says_so(of).await;
        stage.accept();
        stage.retry(ItemRef::Event(HELD.to_owned())).await;
        stage.goes_on().await;
        assert_eq!(stage.sent(Refused::Edit), 2, "refused once, then taken");
    }

    async fn is_discarded(of: Changed) {
        let mut stage = Self::refuses_a_change(of).await;
        stage.says_so(of).await;
        stage.accept();
        stage.discard(ItemRef::Event(HELD.to_owned())).await;
        let messages = stage.goes_on().await;
        assert_eq!(says_now(&messages, HELD), HELD_BACK, "as it was sent");
        assert_eq!(stage.sent(Refused::Edit), 1, "never sent again");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_change_of_a_text_that_was_being_sent_is_marked_and_sent_by_retry() {
    Stage::is_sent_by_retry(Changed::Text).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_change_of_a_text_that_was_being_sent_is_marked_and_discarded() {
    Stage::is_discarded(Changed::Text).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_change_of_a_poll_that_was_being_sent_is_marked_and_sent_by_retry() {
    Stage::is_sent_by_retry(Changed::Poll).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_change_of_a_poll_that_was_being_sent_is_marked_and_discarded() {
    Stage::is_discarded(Changed::Poll).await;
}

/// `Retry` and `Discard` do not need the mark: they ask the queue.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_chat_does_not_know_is_found_in_the_queue() {
    for retried in [true, false] {
        let mut stage = Stage::refuses_a_change(Changed::Text).await;
        stage.accept();
        let item = ItemRef::Event(HELD.to_owned());
        if retried {
            stage.retry(item).await;
        } else {
            stage.discard(item).await;
        }
        stage.send("after").await;
        stage.goes_on().await;
    }
}

/// As every change of the store: another tab may have it by now.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_taken_from_the_queue_while_another_tab_is_in_use() {
    let mut stage = Stage::refuses_a_change(Changed::Text).await;
    stage.accept();
    let fence = tokio::sync::watch::Sender::new(true);
    let session = ByHand::new(&fence, Duration::ZERO);
    let door = std::mem::take(&mut stage.timelines.door);
    stage.timelines.door = Door::of(&session);
    let item = ItemRef::Event(HELD.to_owned());
    stage.retry(item.clone()).await;
    let why = "another tab is in use";
    assert_eq!(stage.refusal().await, format!("Could not retry: {why}"));
    stage.discard(item.clone()).await;
    assert_eq!(stage.refusal().await, format!("Could not discard: {why}"));
    assert_eq!(stage.sent(Refused::Edit), 1);
    stage.is_refused().await;

    stage.timelines.door = door;
    stage.discard(item).await;
    stage.send("after").await;
    stage.goes_on().await;
}

/// Two changes of a message were refused, and the timeline knows of one of them. While another tab is in
/// use, neither is touched.
#[tokio::test(flavor = "multi_thread")]
async fn while_another_tab_is_in_use_not_even_a_part_is_tried_or_discarded() {
    let mut stage = Stage::new(Refused::Edit, 403).await;
    stage.edit_mine(BETTER).await;
    let is_marked = |messages: &[Message]| why_not_changed(messages, MINE).is_some();
    stage.until(is_marked).await;
    let edit = stage.all_refused().await;
    let mut both = edit.clone();
    both.push(stage.has_refused_reaction(MINE).await);
    stage.accept();

    let fence = tokio::sync::watch::Sender::new(true);
    let session = ByHand::new(&fence, Duration::ZERO);
    let door = std::mem::take(&mut stage.timelines.door);
    stage.timelines.door = Door::of(&session);
    let item = ItemRef::Event(MINE.to_owned());
    stage.retry(item.clone()).await;
    let why = "another tab is in use";
    assert_eq!(stage.refusal().await, format!("Could not retry: {why}"));
    assert_eq!(stage.all_refused().await, both);
    stage.discard(item.clone()).await;
    assert_eq!(stage.refusal().await, format!("Could not discard: {why}"));
    assert_eq!(stage.all_refused().await, both);

    // Then both go at once.
    stage.timelines.door = door;
    stage.retry(item).await;
    stage.send("after").await;
    stage.until(|messages| gone_out(messages, "after")).await;
    assert_eq!(stage.sent(Refused::Edit), 2, "refused once, then taken");
    assert_eq!(stage.sent(Refused::Reaction), 1);
    assert!(stage.all_refused().await.is_empty());
}

impl Stage {
    fn reacts(to: ItemRef) -> MatrixCmd {
        MatrixCmd::ToggleReaction {
            room_id: ROOM.to_owned(),
            item: to,
            key: "👍".to_owned(),
            shortcode: None,
        }
    }

    /// The same with a reaction to a message that is just being sent, and it is marked.
    async fn refuses_a_reaction(is_synced_first: bool) -> Self {
        let mut stage = Self::new(Refused::Reaction, 403).await;
        let item = stage.is_sending(Changed::Text.is_sent()).await;
        stage.handle(Self::reacts(item.clone())).await;
        stage.all_is_stored().await;
        if is_synced_first {
            stage.is_synced(&item).await;
        }
        stage.permits.add_permits(1);
        stage.is_refused().await;
        let is_marked = |messages: &[Message]| {
            let sent = message_of(messages, HELD);
            sent.is_some_and(|sent| sent.reaction_error.is_some())
        };
        let messages = stage.until(is_marked).await;
        let sent = message_of(&messages, HELD).unwrap();
        assert_eq!(
            sent.reaction_error.as_deref(),
            Some("not allowed in this room")
        );
        let [reaction] = &sent.reactions[..] else {
            panic!("{:?}", sent.reactions);
        };
        assert_eq!((reaction.key.as_str(), reaction.count), ("👍", 1));
        assert!(reaction.own && reaction.failed);
        stage
    }
}

/// The timeline has been told of it. But if a sync brings the message before the server has answered, the
/// timeline knows of no reaction to it any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_reaction_to_a_message_that_was_being_sent_is_marked_and_sent_by_retry() {
    for is_synced_first in [true, false] {
        let mut stage = Stage::refuses_a_reaction(is_synced_first).await;
        stage.accept();
        stage.retry(ItemRef::Event(HELD.to_owned())).await;
        stage.send("after").await;
        stage.goes_on().await;
        assert_eq!(stage.sent(Refused::Reaction), 2, "refused once, then taken");
    }
}

/// By `Discard`, or by a click on it as on any reaction of ours.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_reaction_to_a_message_that_was_being_sent_is_taken_back() {
    for (is_clicked, is_synced_first) in
        [(true, true), (false, true), (true, false), (false, false)]
    {
        let mut stage = Stage::refuses_a_reaction(is_synced_first).await;
        stage.accept();
        let item = ItemRef::Event(HELD.to_owned());
        if is_clicked {
            stage.handle(Stage::reacts(item)).await;
        } else {
            stage.discard(item).await;
        }
        stage.send("after").await;
        stage.goes_on().await;
        assert_eq!(stage.sent(Refused::Reaction), 1, "never sent again");
    }
}

/// The user clicks on a reaction that was refused, to have it gone. But it is out of the queue already, and
/// the chat does not know that yet: none is added instead.
#[tokio::test(flavor = "multi_thread")]
async fn a_click_on_a_refused_reaction_that_is_just_gone_adds_none() {
    let mut stage = Stage::refuses_a_reaction(true).await;
    stage.accept();
    let store = stage.client.state_store();
    for number in stage.all_refused().await {
        let room = ROOM.try_into().unwrap();
        let removes = store.remove_send_queue_request(room, number.as_str().into());
        assert!(removes.await.unwrap());
    }
    stage
        .handle(Stage::reacts(ItemRef::Event(HELD.to_owned())))
        .await;
    stage.all_is_stored().await;
    stage.send("after").await;
    stage.goes_on().await;
    assert_eq!(stage.sent(Refused::Reaction), 1, "only the refused one");
}

/// The user is told what did not work: taking it back, not reacting.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_reaction_that_cannot_be_taken_back_says_so() {
    let mut stage = Stage::refuses_a_reaction(true).await;
    let fence = tokio::sync::watch::Sender::new(true);
    let session = ByHand::new(&fence, Duration::ZERO);
    stage.timelines.door = Door::of(&session);
    stage
        .handle(Stage::reacts(ItemRef::Event(HELD.to_owned())))
        .await;
    let said = "Could not remove the reaction: another tab is in use";
    assert_eq!(stage.refusal().await, said);
    stage.is_refused().await;
}

/// A click does what the chat shows. Where it shows no reaction of ours, one is added, and nobody reads the
/// whole send queue before.
#[tokio::test(flavor = "multi_thread")]
async fn a_reaction_is_added_without_a_look_into_the_queue() {
    let mut stage = Stage::new(Refused::Edit, 0).await;
    let number = stage.has_refused_reaction(BOBS).await;
    stage.react_to_bobs().await;
    stage.all_is_stored().await;
    assert_eq!(stage.all_refused().await, [number]);
    let queue = stage.client.state_store();
    let queue = queue.load_send_queue_requests(ROOM.try_into().unwrap());
    assert_eq!(
        queue.await.unwrap().len(),
        2,
        "the refused one, and the new one"
    );
}

/// A deletion never gets into the queue in this case, and holds up nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_deletion_of_a_message_that_was_being_sent_holds_up_nothing() {
    let mut stage = Stage::new(Refused::Deletion, 403).await;
    let item = stage.is_sending(Changed::Text.is_sent()).await;
    stage.delete(item).await;
    stage.all_is_stored().await;
    stage.permits.add_permits(1);
    stage.until_sent(Refused::Deletion).await;
    stage.send("after").await;
    stage.goes_on().await;
}

/// The app gives a change of the message back then. One that is in the queue is answered with nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_deletion_that_does_not_get_into_the_queue_says_that_the_message_is_there() {
    let mut stage = Stage::new(Refused::Deletion, 0).await;
    stage.delete(ItemRef::Event(MINE.to_owned())).await;
    stage.all_is_stored().await;
    stage.left.mark(<_>::try_from(ROOM).unwrap());
    // (The timeline of the second room cannot even be had.)
    for (room, event) in [(ROOM, BOBS), ("!unknown:localhost", "$unknown:localhost")] {
        let item = ItemRef::Event(event.to_owned());
        let deletes = MatrixCmd::Redact {
            room_id: room.to_owned(),
            item: item.clone(),
            reason: None,
        };
        stage.handle(deletes).await;
        // (They are said in either order.)
        let both = async {
            let (mut there, mut said) = (None, None);
            while there.is_none() || said.is_none() {
                match stage.events.recv().await.unwrap() {
                    MatrixEvent::NotDeleted(item) => there = there.or(Some(item)),
                    MatrixEvent::ActionFailed(why) => said = Some(why),
                    _ => {}
                }
            }
            (there.unwrap(), said.unwrap())
        };
        let both = tokio::time::timeout(Duration::from_secs(15), both).await;
        let (there, said) = both.expect("the app is not told");
        assert!(said.starts_with("Could not delete: "), "{said}");
        assert_eq!(there, item);
    }
}

/// Of a vote no timeline says that it was refused, whenever the poll was sent.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_vote_is_marked_and_sent_by_retry_or_discarded() {
    for retried in [true, false] {
        let mut stage = Stage::new(Refused::Vote, 403).await;
        stage.permits.add_permits(1);
        stage.handle(poll(HELD_BACK)).await;
        let poll = |messages: &[Message]| message_of(messages, HELD)?.poll.clone();
        let messages = stage.until(|messages| poll(messages).is_some()).await;
        let answers = poll(&messages).unwrap().answers;
        let votes = MatrixCmd::VotePoll {
            room_id: ROOM.to_owned(),
            poll_event_id: HELD.to_owned(),
            answers: vec![answers[0].id.clone()],
        };
        stage.handle(votes).await;
        let why = |messages: &[Message]| message_of(messages, HELD)?.vote_error.clone();
        let messages = stage.until(|messages| why(messages).is_some()).await;
        assert_eq!(why(&messages).as_deref(), Some("not allowed in this room"));
        let message = message_of(&messages, HELD).unwrap();
        assert_eq!(message.failed_change(), Some(FailedChange::Vote));
        stage.send("after").await;
        stage.until(|messages| held(messages, "after")).await;

        stage.accept();
        let item = ItemRef::Event(HELD.to_owned());
        if retried {
            stage.retry(item).await;
        } else {
            stage.discard(item).await;
        }
        let messages = stage.until(goes_on).await;
        let times = if retried { 2 } else { 1 };
        assert_eq!(stage.sent(Refused::Vote), times, "{retried}");
        let answers = poll(&messages).unwrap().answers;
        assert_eq!(answers[0].own, retried, "whether the vote is still shown");
    }
}
