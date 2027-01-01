//! A message of ours is changed before the server has it: while it waits, after a try that failed, and once
//! the server has refused it. The change takes its place in the send queue. The chat shows it changed at
//! once, and the server gets it as if it had been written so.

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

impl Stage {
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
