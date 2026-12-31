//! A message of ours is changed before the server has it: while it waits, after a try that failed, and once
//! the server has refused it. The change takes its place in the send queue, and the server gets it as if it
//! had been written so.
//!
//! The chat shows a text changed at once. A poll it goes on showing as it was until a sync brings it, as the
//! timeline of the SDK takes in only the change of a text (matrix-sdk-ui 0.21.0, `replace_local_echo`).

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

    /// What the chat shows before the change.
    fn shown(self) -> String {
        match self {
            Self::Text => BEFORE.to_owned(),
            Self::Poll => format!("📊 {BEFORE} (here / there)"),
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
async fn whatever_the_server_does_not_have_yet_can_be_changed_and_is_sent_so() {
    for what in [What::Text, What::Poll] {
        for state in [State::Waits, State::TriedAgain, State::Refused] {
            let mut stage = state.stage(what).await;
            stage.handle(what.is_sent()).await;
            let before = what.shown();
            let is_there =
                |messages: &[Message]| ours(messages, &before).is_some_and(|it| state.is(it));
            let messages = stage.until(is_there).await;
            let message = ours(&messages, &before).unwrap();
            assert!(message.editable(), "{what:?} {state:?}");
            let item = message.item.clone().unwrap();

            stage.accept();
            stage.handle(what.is_changed(item)).await;
            stage.all_is_stored().await;
            if what == What::Text {
                // Nothing of its failure is left. If it was refused it goes out at once, else it waits.
                let is_changed = |messages: &[Message]| {
                    ours(messages, AFTER).is_some_and(|message| {
                        let is_on_its_way = message.held || state == State::Refused;
                        is_on_its_way && !message.failed_any() && !message.edited
                    })
                };
                let messages = stage.until(is_changed).await;
                assert!(ours(&messages, BEFORE).is_none(), "{state:?}");
            }

            if state != State::Refused {
                stage.hears([Input::Restarts, Input::Began, Input::Answered]);
            }
            let taken = stage.is_taken(AFTER).await;
            assert_eq!(taken, 1, "{what:?} {state:?}");
        }
    }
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
