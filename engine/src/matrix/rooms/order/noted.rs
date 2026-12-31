//! A change of a message that is just being sent: the SDK makes it out of what its cache or the server
//! has of that message, and drops it if it gets nothing. The user hears of that.
//!
//! The room is one of which the cache has nothing yet. The SDK does not put there what it has sent, and
//! asks the server.

use super::*;

const NOT_SENT: &str = "Could not edit: the message you changed could not be loaded";

/// What is said of a change.
#[derive(Debug, PartialEq)]
enum Said {
    Noted(u64),
    Queued(u64),
    NotSent(u64, String),
    Unsure(u64),
    /// Of a poll.
    Failed(String),
}

impl Stage {
    /// At a server that has `none` of the messages it is asked for, or has them all.
    async fn quiet_room(none: bool) -> Self {
        let stage = Self::new().await;
        stage.forgets.store(none, Ordering::SeqCst);
        stage
    }

    /// Hands over `message`, which the server has then and does not answer. Says its number.
    async fn is_sending(&mut self, message: MatrixCmd) -> ItemRef {
        self.does(message).await;
        self.took(1).await;
        let queue = self.timelines.client.get_room(THERE.try_into().unwrap());
        let (waiting, _) = queue.unwrap().send_queue().subscribe().await.unwrap();
        assert_eq!(waiting.len(), 1);
        ItemRef::Transaction(waiting[0].transaction_id.to_string())
    }

    async fn does(&mut self, command: MatrixCmd) {
        self.timelines.handle_in_session(command).await;
        self.timelines.settle_builds().await;
    }

    async fn next_said(&mut self) -> Said {
        let next = async {
            loop {
                return match self.events.recv().await.expect("the lanes go on") {
                    MatrixEvent::EditNoted(send) => Said::Noted(send),
                    MatrixEvent::EditQueued(send) => Said::Queued(send),
                    MatrixEvent::EditNotSent { send, reason } => Said::NotSent(send, reason),
                    MatrixEvent::EditUnsure(send) => Said::Unsure(send),
                    MatrixEvent::ActionFailed(why) => Said::Failed(why),
                    _ => continue,
                };
            }
        };
        let next = tokio::time::timeout(Duration::from_secs(20), next).await;
        next.expect("nothing is said of the change")
    }

    /// Nothing more is said, also a while later.
    async fn nothing_said(&mut self) {
        let long = Duration::from_secs(4);
        let said = tokio::time::timeout(long, async {
            loop {
                match self.events.recv().await {
                    Some(
                        event @ (MatrixEvent::EditQueued(_)
                        | MatrixEvent::EditNotSent { .. }
                        | MatrixEvent::EditUnsure(_)
                        | MatrixEvent::ActionFailed(_)
                        | MatrixEvent::AloneUnsure(_)),
                    ) => return event,
                    Some(_) => {}
                    None => std::future::pending().await,
                }
            }
        });
        if let Ok(said) = said.await {
            panic!("{said:?}");
        }
    }
}

fn message() -> MatrixCmd {
    MatrixCmd::Send {
        send: 1,
        room_id: THERE.to_owned(),
        message: text(HELD_BACK),
        reply_to: None,
    }
}

fn change(send: u64, item: &ItemRef) -> MatrixCmd {
    MatrixCmd::Edit {
        send,
        room_id: THERE.to_owned(),
        item: item.clone(),
        message: text("better"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_the_sdk_drops_is_told_as_not_sent() {
    let mut stage = Stage::quiet_room(true).await;
    let item = stage.is_sending(message()).await;
    stage.does(change(7, &item)).await;
    assert_eq!(stage.next_said().await, Said::Noted(7));
    stage.permits.add_permits(1);
    let dropped = Said::NotSent(7, NOT_SENT.to_owned());
    assert_eq!(stage.next_said().await, dropped);
    stage.nothing_said().await;
    assert_eq!(stage.taken.lock().unwrap().len(), 1, "it did not go out");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_a_message_that_is_being_sent_goes_out_after_it() {
    let mut stage = Stage::quiet_room(false).await;
    let item = stage.is_sending(message()).await;
    stage.does(change(7, &item)).await;
    assert_eq!(stage.next_said().await, Said::Noted(7));
    stage.permits.add_permits(1);
    assert_eq!(stage.next_said().await, Said::Queued(7));
    let taken = stage.took(2).await;
    assert_eq!(taken[1]["m.new_content"]["body"], "better");
    stage.nothing_said().await;
}

/// The SDK takes the later one. Of the earlier one there is nothing to say.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_last_change_of_a_message_that_is_being_sent_is_told() {
    let mut stage = Stage::quiet_room(true).await;
    let item = stage.is_sending(message()).await;
    stage.does(change(7, &item)).await;
    stage.does(change(8, &item)).await;
    assert_eq!(stage.next_said().await, Said::Noted(7));
    assert_eq!(stage.next_said().await, Said::Noted(8));
    stage.permits.add_permits(1);
    let dropped = Said::NotSent(8, NOT_SENT.to_owned());
    assert_eq!(stage.next_said().await, dropped);
    stage.nothing_said().await;
}

/// The end of the session says nothing of it either: the store has it.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_said_of_a_change_whose_message_was_deleted_or_whose_session_ends() {
    for deleted in [true, false] {
        let mut stage = Stage::quiet_room(true).await;
        let item = stage.is_sending(message()).await;
        stage.does(change(7, &item)).await;
        assert_eq!(stage.next_said().await, Said::Noted(7));
        if deleted {
            let deletes = MatrixCmd::Redact {
                room_id: THERE.to_owned(),
                item,
                reason: None,
            };
            stage.does(deletes).await;
        } else {
            stage.timelines.stop().await;
        }
        // (Until the deletion is noted, too.)
        tokio::time::sleep(Duration::from_millis(300)).await;
        stage.permits.add_permits(1);
        stage.nothing_said().await;
    }
}

/// The app keeps no text of a poll. So there is only the sentence.
#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_change_of_a_poll_is_told_too() {
    let mut stage = Stage::quiet_room(true).await;
    let sends = MatrixCmd::SendPoll {
        room_id: THERE.to_owned(),
        question: HELD_BACK.to_owned(),
        answers: vec!["here".to_owned(), "there".to_owned()],
        disclosed: true,
        max_selections: 1,
    };
    let item = stage.is_sending(sends).await;
    let change = MatrixCmd::EditPoll {
        room_id: THERE.to_owned(),
        item,
        question: "Where?".to_owned(),
        answers: vec!["here".to_owned(), "there".to_owned()],
        disclosed: true,
        max_selections: 1,
    };
    stage.does(change).await;
    // (Until it is noted.)
    tokio::time::sleep(Duration::from_millis(300)).await;
    stage.permits.add_permits(1);
    let why = "Could not edit poll: the message you changed could not be loaded";
    assert_eq!(stage.next_said().await, Said::Failed(why.to_owned()));
}
