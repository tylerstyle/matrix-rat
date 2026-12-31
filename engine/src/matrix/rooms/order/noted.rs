//! A change of a message that is just being sent: the SDK makes it out of what its cache or the server
//! has of that message, and drops it if it gets nothing. The user hears of that.
//!
//! The room is one of which the cache has nothing yet. The SDK does not put there what it has sent, and
//! asks the server.

use matrix_sdk::send_queue::LocalEchoContent;

use super::*;
use crate::matrix::NotedEdit;
use crate::matrix::rooms::noted::Noted;
use crate::rt;

const NOT_SENT: &str = "Could not edit: the message you changed could not be loaded";

/// What the user throws away as it could not be sent.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Thrown {
    Change,
    ChangeOfAPoll,
    /// And not the change of the same message, which goes out.
    Reaction,
}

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
        self.is_sending_in(THERE, message).await
    }

    async fn is_sending_in(&mut self, room: &str, message: MatrixCmd) -> ItemRef {
        self.does(message).await;
        self.took(1).await;
        let queue = self.timelines.client.get_room(room.try_into().unwrap());
        let (waiting, _) = queue.unwrap().send_queue().subscribe().await.unwrap();
        assert_eq!(waiting.len(), 1);
        ItemRef::Transaction(waiting[0].transaction_id.to_string())
    }

    async fn does(&mut self, command: MatrixCmd) {
        self.timelines.handle_in_session(command).await;
        self.timelines.settle_builds().await;
    }

    /// The change `send` is noted beside the queue. Says what the app hears of it.
    async fn notes(&mut self, send: u64) -> NotedEdit {
        let noted = async {
            loop {
                if let MatrixEvent::EditNoted(edit) = self.events.recv().await.unwrap() {
                    return edit;
                }
            }
        };
        let noted = tokio::time::timeout(Duration::from_secs(20), noted).await;
        let noted = noted.expect("it is not noted");
        assert_eq!(noted.send, send);
        noted
    }

    /// The next session begins, with what the store has. The queue sends as before.
    fn begins_anew(&mut self) {
        let client = self.timelines.client.clone();
        let left = crate::matrix::left::LeftRooms::default();
        (self.timelines, self.events, self._watches) = live_timelines_of(client, &left);
    }

    /// Nobody looks what becomes of the changes until the returned future is polled.
    fn watches_later(&mut self) -> impl Future<Output = ()> + Send + 'static {
        let (client, went) = (self.timelines.client.clone(), self.timelines.went.clone());
        let (noted, watches) = Noted::to_watch(client, went, |_| false);
        self.timelines.noted = noted;
        watches
    }

    /// Something in the send queue of [`ROOM`] was refused.
    async fn is_refused(&self) {
        let room = self.timelines.client.get_room(ROOM.try_into().unwrap());
        let queue = room.unwrap().send_queue();
        let looks = async {
            loop {
                let (waiting, _) = queue.subscribe().await.unwrap();
                let is_refused = waiting.iter().any(|it| {
                    let content = &it.content;
                    matches!(content, LocalEchoContent::Event { send_error, .. } if send_error.is_some())
                });
                if is_refused {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let refused = tokio::time::timeout(Duration::from_secs(20), looks).await;
        refused.expect("nothing was refused");
    }

    /// Nothing is noted beside the queue any more.
    async fn nothing_is_noted(&self) {
        let store = self.timelines.client.state_store();
        let looks = async {
            loop {
                let noted = store.load_dependent_queued_requests(THERE.try_into().unwrap());
                if noted.await.unwrap().is_empty() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let gone = tokio::time::timeout(Duration::from_secs(20), looks).await;
        gone.expect("it is noted still");
    }

    async fn next_said(&mut self) -> Said {
        let next = async {
            loop {
                return match self.events.recv().await.expect("the lanes go on") {
                    MatrixEvent::EditNoted(edit) => Said::Noted(edit.send),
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

fn poll(room: &str) -> MatrixCmd {
    MatrixCmd::SendPoll {
        room_id: room.to_owned(),
        question: HELD_BACK.to_owned(),
        answers: vec!["here".to_owned(), "there".to_owned()],
        disclosed: true,
        max_selections: 1,
    }
}

fn change_of_poll(room: &str, item: &ItemRef, question: &str) -> MatrixCmd {
    MatrixCmd::EditPoll {
        room_id: room.to_owned(),
        item: item.clone(),
        question: question.to_owned(),
        answers: vec!["here".to_owned(), "there".to_owned()],
        disclosed: true,
        max_selections: 1,
    }
}

fn message() -> MatrixCmd {
    message_in(THERE)
}

fn message_in(room: &str) -> MatrixCmd {
    MatrixCmd::Send {
        send: 1,
        room_id: room.to_owned(),
        message: text(HELD_BACK),
        reply_to: None,
    }
}

fn change(send: u64, item: &ItemRef) -> MatrixCmd {
    change_in(THERE, send, item, "better")
}

fn change_in(room: &str, send: u64, item: &ItemRef, new: &str) -> MatrixCmd {
    MatrixCmd::Edit {
        send,
        room_id: room.to_owned(),
        item: item.clone(),
        message: text(new),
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
            while stage.timelines.actions.join_next().await.is_some() {}
        } else {
            stage.timelines.stop().await;
        }
        stage.permits.add_permits(1);
        stage.nothing_said().await;
    }
}

/// It got into the queue as soon as its message was out, and was refused. A chat that is opened then
/// shows that, and the user is faster than whoever looks from time to time what became of the change.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_said_of_a_change_that_the_user_throws_away() {
    for thrown in [Thrown::Change, Thrown::ChangeOfAPoll, Thrown::Reaction] {
        // (In this room the app has messages. So it has this one too, once it is out.)
        let mut stage = Stage::quiet_room(false).await;
        let watches = stage.watches_later();
        let message = match thrown {
            Thrown::Change | Thrown::Reaction => message_in(ROOM),
            Thrown::ChangeOfAPoll => poll(ROOM),
        };
        let item = stage.is_sending_in(ROOM, message).await;
        stage
            .does(match thrown {
                Thrown::Change => change_in(ROOM, 7, &item, REFUSED),
                Thrown::ChangeOfAPoll => change_of_poll(ROOM, &item, REFUSED),
                Thrown::Reaction => change_in(ROOM, 7, &item, "better"),
            })
            .await;
        let is_noted = stage.timelines.all_queued_so_far(ROOM);
        is_noted.await.unwrap();
        stage.permits.add_permits(1);
        let sent = ItemRef::Event("$sent1:localhost".to_owned());
        if thrown == Thrown::Reaction {
            stage.took(2).await;
            let reacts = MatrixCmd::ToggleReaction {
                room_id: ROOM.to_owned(),
                item: sent.clone(),
                key: REFUSED.to_owned(),
                shortcode: None,
            };
            stage.does(reacts).await;
        }
        stage.is_refused().await;
        // The chat is opened anew.
        stage.timelines.cache.clear();
        let discards = MatrixCmd::Discard {
            room_id: ROOM.to_owned(),
            item: sent,
        };
        stage.does(discards).await;
        while stage.timelines.actions.join_next().await.is_some() {}
        rt::spawn(watches);
        if thrown == Thrown::Reaction {
            assert_eq!(stage.next_said().await, Said::Noted(7));
            assert_eq!(stage.next_said().await, Said::Queued(7));
        }
        stage.nothing_said().await;
    }
}

/// What waits in it goes with the room. (The app forgets the words as well.)
#[tokio::test(flavor = "multi_thread")]
async fn a_change_in_a_room_that_the_user_has_left_is_not_told_as_dropped() {
    let mut stage = Stage::quiet_room(true).await;
    let item = stage.is_sending(message()).await;
    stage.does(change(7, &item)).await;
    stage.notes(7).await;
    stage.timelines.left.mark(THERE.try_into().unwrap());
    stage.permits.add_permits(1);
    assert_eq!(stage.next_said().await, Said::Queued(7));
    stage.nothing_said().await;
}

/// The app keeps no text of a poll. So there is only the sentence.
#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_change_of_a_poll_is_told_too() {
    let mut stage = Stage::quiet_room(true).await;
    let item = stage.is_sending(poll(THERE)).await;
    stage.does(change_of_poll(THERE, &item, "Where?")).await;
    // It is noted then.
    let is_done = stage.timelines.all_queued_so_far(THERE);
    is_done.await.unwrap();
    stage.permits.add_permits(1);
    let why = "Could not edit poll: the message you changed could not be loaded";
    assert_eq!(stage.next_said().await, Said::Failed(why.to_owned()));
}

/// The session ends while the message is on its way, by a crash for example, and nobody says what
/// becomes of the change. The next one is asked, and the SDK goes on with it there.
#[tokio::test(flavor = "multi_thread")]
async fn the_next_session_tells_what_became_of_a_change_that_was_noted_before() {
    for dropped in [true, false] {
        let mut stage = Stage::quiet_room(dropped).await;
        let item = stage.is_sending(message()).await;
        stage.does(change(7, &item)).await;
        let noted = stage.notes(7).await;
        stage.begins_anew();
        stage.does(MatrixCmd::WatchEdits(vec![noted])).await;
        stage.permits.add_permits(1);
        let said = match dropped {
            true => Said::NotSent(7, NOT_SENT.to_owned()),
            false => Said::Queued(7),
        };
        assert_eq!(stage.next_said().await, said);
        stage.nothing_said().await;
        stage.took(if dropped { 1 } else { 2 }).await;
    }
}

/// All of it happens between two sessions, and nobody hears whether the change went out.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_nobody_heard_of_is_told_as_unsure() {
    let mut stage = Stage::quiet_room(true).await;
    let item = stage.is_sending(message()).await;
    stage.does(change(7, &item)).await;
    let noted = stage.notes(7).await;
    stage.timelines.stop().await;
    stage.permits.add_permits(1);
    stage.nothing_is_noted().await;
    stage.begins_anew();
    let nowhere = NotedEdit {
        send: 8,
        room_id: "no room".to_owned(),
        ..noted.clone()
    };
    stage
        .does(MatrixCmd::WatchEdits(vec![nowhere, noted]))
        .await;
    assert_eq!(stage.next_said().await, Said::Unsure(8));
    assert_eq!(stage.next_said().await, Said::Unsure(7));
    stage.nothing_said().await;
}
