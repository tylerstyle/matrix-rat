//! A message of ours is changed before the server has it: while it waits, after a try that failed, and once
//! the server has refused it. The change takes its place in the send queue. The chat shows it changed at
//! once, and the server gets it as if it had been written so.

use super::super::message_content::poll_start_block;
use super::super::to_send;
use super::not_loaded::LONG;
use super::*;

const BEFORE: &str = "Were?";
const AFTER: &str = "Where?";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
    Text,
    Poll,
}

/// How far the message is as it is changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Waits,
    TriedAgain,
    Refused,
}

impl What {
    fn is_sent(self) -> MatrixCmd {
        match self {
            Self::Text => MatrixCmd::Send {
                send: 0,
                room_id: ROOM.to_owned(),
                message: text_of(BEFORE),
                reply_to: None,
            },
            Self::Poll => MatrixCmd::SendPoll {
                room_id: ROOM.to_owned(),
                question: BEFORE.to_owned(),
                answers: vec!["here".to_owned(), "there".to_owned()],
                disclosed: true,
                max_selections: 1,
            },
        }
    }

    fn is_changed(self, item: ItemRef) -> MatrixCmd {
        match self {
            Self::Text => MatrixCmd::Edit {
                send: 7,
                room_id: ROOM.to_owned(),
                item,
                message: text_of(AFTER),
            },
            Self::Poll => MatrixCmd::EditPoll {
                room_id: ROOM.to_owned(),
                item,
                question: AFTER.to_owned(),
                answers: vec!["left".to_owned(), "right".to_owned()],
                disclosed: true,
                max_selections: 1,
            },
        }
    }

    fn refused(self) -> Refused {
        match self {
            Self::Text => Refused::Message(BEFORE),
            Self::Poll => Refused::Poll,
        }
    }

    /// What the chat shows of it while it says `text`.
    fn shown(self, text: &str) -> String {
        match (self, text) {
            (Self::Text, text) => text.to_owned(),
            (Self::Poll, BEFORE) => format!("📊 {BEFORE} (here / there)"),
            (Self::Poll, text) => format!("📊 {text} (left / right)"),
        }
    }
}

impl State {
    async fn stage(self, what: What) -> Stage {
        match self {
            Self::Waits => {
                let stage = Stage::with_patience(what.refused(), 0, LONG).await;
                stage.hears([Input::NetworkGone]);
                stage
            }
            Self::TriedAgain => Stage::new(what.refused(), 503).await,
            Self::Refused => Stage::new(what.refused(), 403).await,
        }
    }

    fn is(self, message: &Message) -> bool {
        match self {
            Self::Waits => message.held && !message.failed_any(),
            Self::TriedAgain => message.state == SendState::Failed && message.tried_again.message,
            Self::Refused => message.state == SendState::Failed && !message.tried_again.message,
        }
    }
}

fn ours<'a>(messages: &'a [Message], shown: &str) -> Option<&'a Message> {
    messages.iter().find(|message| message.body == shown)
}

#[tokio::test(flavor = "multi_thread")]
async fn whatever_the_server_does_not_have_yet_can_be_changed_and_is_shown_and_sent_so() {
    for what in [What::Text, What::Poll] {
        for state in [State::Waits, State::TriedAgain, State::Refused] {
            let mut stage = state.stage(what).await;
            stage.handle(what.is_sent()).await;
            let (before, after) = (what.shown(BEFORE), what.shown(AFTER));
            let is_there =
                |messages: &[Message]| ours(messages, &before).is_some_and(|it| state.is(it));
            let messages = stage.until(is_there).await;
            let message = ours(&messages, &before).unwrap();
            assert!(message.editable(), "{what:?} {state:?}");
            let item = message.item.clone().unwrap();

            stage.accept();
            stage.handle(what.is_changed(item)).await;
            stage.all_is_stored().await;
            // Nothing of its failure is left. If it was refused it goes out at once, else it waits.
            let is_changed = |messages: &[Message]| {
                ours(messages, &after).is_some_and(|message| {
                    let is_on_its_way = message.held || state == State::Refused;
                    is_on_its_way && !message.failed_any() && !message.edited
                })
            };
            let messages = stage.until(is_changed).await;
            assert!(ours(&messages, &before).is_none(), "{what:?} {state:?}");

            if state != State::Refused {
                stage.hears([Input::Restarts, Input::Began, Input::Answered]);
            }
            let taken = stage.is_taken(AFTER).await;
            assert_eq!(taken, 1, "{what:?} {state:?}");
            // (It may have been out as it was first shown changed. Then nothing more is said.)
            if !gone_out(&messages, &after) {
                stage.until(|messages| gone_out(messages, &after)).await;
            }
        }
    }
}

/// Twice while it waits, and once more as soon as it is out.
#[tokio::test(flavor = "multi_thread")]
async fn of_several_changes_of_a_poll_the_last_is_shown() {
    let into = |item: ItemRef, text: &str| {
        let mut change = What::Poll.is_changed(item);
        if let MatrixCmd::EditPoll { question, .. } = &mut change {
            text.clone_into(question);
        }
        change
    };
    let mut stage = State::Waits.stage(What::Poll).await;
    stage.handle(What::Poll.is_sent()).await;
    let before = What::Poll.shown(BEFORE);
    let is_there = |messages: &[Message]| ours(messages, &before).is_some();
    let messages = stage.until(is_there).await;
    let item = ours(&messages, &before).unwrap().item.clone().unwrap();
    for text in [AFTER, "When?"] {
        stage.handle(into(item.clone(), text)).await;
        let shown = What::Poll.shown(text);
        let is_changed = |messages: &[Message]| ours(messages, &shown).is_some_and(|it| it.held);
        stage.until(is_changed).await;
    }
    stage.hears([Input::Restarts, Input::Began, Input::Answered]);
    let shown = What::Poll.shown("When?");
    let messages = stage.until(|messages| gone_out(messages, &shown)).await;
    let requests = stage.server.requests();
    let polls = requests.iter().filter(|it| Refused::Poll.matches(it));
    let polls: Vec<_> = polls.map(|it| it.body.contains("When?")).collect();
    assert_eq!(polls, [true]);

    // It is with the server now, and no sync has brought it. The next change is one that the others see.
    let sent = ours(&messages, &shown).unwrap().item.clone().unwrap();
    stage.handle(into(sent, "Why?")).await;
    let last = What::Poll.shown("Why?");
    let is_changed = |messages: &[Message]| ours(messages, &last).is_some_and(|it| it.edited);
    stage.until(is_changed).await;
}

/// The queue sends it as soon as it is changed, and waits for nobody. So the server may have taken it before
/// the chat is told of the change.
///
/// Nothing else is loaded of the room. Otherwise the SDK shows at once what the server has got, which is the
/// poll as it was changed.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_poll_that_is_out_before_the_chat_hears_of_its_change_stays_sent() {
    let mut stage = State::Refused.stage(What::Poll).await;
    let item = stage.is_refused_a_poll().await;
    let loaded = stage.client.event_cache().unwrap();
    loaded.clear_all_rooms().await.unwrap();
    stage.accept();
    let tells = stage.changes_the_poll(item).await;
    stage.until_the_queue_is(&[]).await;
    stage
        .until(|messages| gone_out(messages, &What::Poll.shown(BEFORE)))
        .await;
    tells.await;

    let after = What::Poll.shown(AFTER);
    stage.until(|messages| gone_out(messages, &after)).await;
    let messages = stage.comes_to_rest().await;
    assert!(gone_out(&messages, &after));
    assert_eq!(stage.sent(Refused::Poll), 2);
}

/// Or the server has refused it once more by then.
#[tokio::test(flavor = "multi_thread")]
async fn a_poll_that_is_refused_again_before_the_chat_hears_of_its_change_stays_so_and_is_not_sent_again()
 {
    let mut stage = State::Refused.stage(What::Poll).await;
    let item = stage.is_refused_a_poll().await;
    let tells = stage.changes_the_poll(item).await;
    let again = async {
        while stage.sent(Refused::Poll) < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let again = tokio::time::timeout(Duration::from_secs(15), again).await;
    again.expect("it is sent again");
    stage.until_the_queue_is(&[true]).await;
    tells.await;

    let messages = stage.comes_to_rest().await;
    let message = ours(&messages, &What::Poll.shown(AFTER)).expect("it is shown changed");
    assert!(State::Refused.is(message));
    assert!(message.send_error.is_some());
    assert_eq!(stage.sent(Refused::Poll), 2);
    stage.until_the_queue_is(&[true]).await;
}

impl Stage {
    /// Sends our poll, which the server refuses.
    async fn is_refused_a_poll(&mut self) -> ItemRef {
        self.handle(What::Poll.is_sent()).await;
        let before = What::Poll.shown(BEFORE);
        let is_refused =
            |messages: &[Message]| ours(messages, &before).is_some_and(|it| State::Refused.is(it));
        let messages = self.until(is_refused).await;
        ours(&messages, &before).unwrap().item.clone().unwrap()
    }

    /// Changes the poll `item` in the send queue, as the worker does. What this gives tells the chat of it.
    async fn changes_the_poll(&mut self, item: ItemRef) -> impl Future<Output = ()> + use<> {
        let MatrixCmd::EditPoll {
            question, answers, ..
        } = What::Poll.is_changed(item.clone())
        else {
            unreachable!()
        };
        let (block, fallback) = poll_start_block(&question, &answers, true, 1).unwrap();
        let new = to_send::New::Poll { fallback, block };
        let timeline = self.timelines.timeline(ROOM).await.unwrap();
        let went = self.timelines.went.clone();
        let change = to_send::change(&timeline, &went, &item, new.clone(), false).await;
        let Ok(to_send::Change::Waits { handle, content }) = change else {
            panic!("it is in the queue");
        };
        let failed = to_send::failure_in(&timeline, &item).await;
        let polls = self.timelines.changed_polls.clone();
        assert!(handle.edit(content).await.unwrap());
        async move { polls.is_changed(&item, &new, failed) }
    }

    /// The chat as it is once nothing new comes for a while.
    async fn comes_to_rest(&mut self) -> Vec<Message> {
        let later = said(ROOM, "$later:localhost", "@bob:localhost", "later", None);
        self.brings(later).await;
        let is_there = |messages: &[Message]| messages.iter().any(|it| it.body == "later");
        let mut messages = self.until(is_there).await;
        while tokio::time::timeout(Duration::from_millis(500), self.next())
            .await
            .is_ok()
        {
            messages = self.shown.remove(&1).unwrap_or(messages);
        }
        messages
    }

    /// The server gets something that says `text`. Says how often, and that nothing changes what it has.
    async fn is_taken(&self, text: &str) -> usize {
        let sent = |text: &str| {
            let requests = self.server.requests();
            let sent = |it: &&fake::Request| it.path.contains("/send/") && it.body.contains(text);
            requests.iter().filter(sent).count()
        };
        let comes = async {
            while sent(text) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let comes = tokio::time::timeout(Duration::from_secs(15), comes).await;
        comes.expect("it is sent");
        assert_eq!(sent("m.new_content"), 0);
        sent(text)
    }
}
