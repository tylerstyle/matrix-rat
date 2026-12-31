//! The app is told of each room why nothing goes out of its send queue, and where the user finds what
//! was refused ([`crate::matrix::held_up`]).

use super::not_loaded::{LONG, THREAD};
use super::*;
use crate::matrix::{HeldUp, NotSent};
use crate::picture_metadata::Metadata;
use crate::upload::tests::bytes;

impl Stage {
    /// What is told next of the room.
    async fn told(&mut self) -> Option<HeldUp> {
        let told = async {
            loop {
                match self.events.recv().await.expect("the worker goes on") {
                    MatrixEvent::QueueWaits { room_id, held_up } => {
                        assert_eq!(room_id, ROOM);
                        return held_up;
                    }
                    _ => continue,
                }
            }
        };
        let told = tokio::time::timeout(Duration::from_secs(20), told).await;
        told.expect("nothing is told")
    }

    /// Until this is told. On a busy computer it may be told before that it takes long to look up who is
    /// in the room.
    async fn until_told(&mut self, wanted: Option<HeldUp>) {
        while self.told().await != wanted {}
    }

    /// Where the user finds what was refused, once that is told. (Right after one was thrown away it is not
    /// known for a moment what is refused now.)
    async fn told_where(&mut self) -> (Option<String>, ItemRef) {
        loop {
            if let Some(HeldUp::NotSent(Some(NotSent { thread, item }))) = self.told().await {
                return (thread, item);
            }
        }
    }

    /// What the queue holds first.
    async fn first_in_the_queue(&self) -> ItemRef {
        let queue = self.client.state_store();
        let queue = queue.load_send_queue_requests(ROOM.try_into().unwrap());
        let first = queue.await.unwrap().remove(0);
        ItemRef::Transaction(first.transaction_id.to_string())
    }
}

fn in_the_thread(command: MatrixCmd) -> MatrixCmd {
    MatrixCmd::InThread {
        root: BOBS.to_owned(),
        command: Box::new(command),
    }
}

fn bobs_thread() -> Option<String> {
    Some(BOBS.to_owned())
}

/// Each is thrown away or tried again. The reason stays the same, but it is another place.
#[tokio::test(flavor = "multi_thread")]
async fn the_place_of_what_was_refused_is_told_and_that_of_the_next() {
    let mut stage = Stage::new(Refused::Message("no"), 403).await;
    stage.send("no").await;
    let first = stage.told_where().await;
    assert_eq!(first, (None, stage.first_in_the_queue().await));

    stage.opens_the_thread().await;
    stage.sends_in_the_thread("no").await;
    // (In the room, where it is.)
    stage
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: THREAD + 1,
        })
        .await;
    stage.delete(first.1.clone()).await;
    let second = stage.told_where().await;
    assert_eq!(second, (bobs_thread(), stage.first_in_the_queue().await));
    assert_ne!(second.1, first.1);
}

/// A change is marked at the message that it was for.
#[tokio::test(flavor = "multi_thread")]
async fn of_a_change_that_was_refused_the_message_is_told_that_it_was_for() {
    for refused in [Refused::Edit, Refused::Reaction, Refused::Deletion] {
        let mut stage = Stage::new(refused, 403).await;
        let event = match refused {
            Refused::Edit => {
                stage.edit_mine("changed").await;
                MINE
            }
            Refused::Reaction => {
                stage.react_to_bobs().await;
                BOBS
            }
            Refused::Deletion => {
                stage.delete(ItemRef::Event(MINE.to_owned())).await;
                MINE
            }
            Refused::Message(_) | Refused::Poll | Refused::Vote | Refused::File => unreachable!(),
        };
        let place = (None, ItemRef::Event(event.to_owned()));
        assert_eq!(stage.told_where().await, place);
    }
}

/// The SDK takes a message for deleted as soon as the user has said so. But this one is still there, and
/// waits for the user to try it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_jump_leads_to_a_message_whose_deletion_was_refused() {
    let mut stage = Stage::new(Refused::Deletion, 403).await;
    stage.delete(ItemRef::Event(MINE.to_owned())).await;
    let (_, refused) = stage.told_where().await;
    stage.opens_the_thread().await;
    let ItemRef::Event(event_id) = refused else {
        panic!("{refused:?}")
    };
    let jumps = MatrixCmd::OpenEvent {
        room_id: ROOM.to_owned(),
        event_id,
        thread_root: None,
        generation: THREAD + 1,
    };
    stage.handle(jumps).await;
    let shown = async {
        loop {
            match stage.events.recv().await.expect("the worker goes on") {
                MatrixEvent::JumpFailed { reason, .. } => panic!("{reason}"),
                MatrixEvent::Timeline {
                    generation,
                    messages,
                    ..
                } if generation == THREAD + 1 => {
                    let mine = message_of(&messages, MINE);
                    if mine.is_some_and(|message| message.delete_error.is_some()) {
                        break;
                    }
                }
                _ => continue,
            }
        }
    };
    let shown = tokio::time::timeout(Duration::from_secs(20), shown).await;
    shown.expect("the message is not shown");
}

#[tokio::test(flavor = "multi_thread")]
async fn of_a_change_in_a_thread_that_was_refused_the_thread_is_told() {
    let mut stage = Stage::new(Refused::Edit, 403).await;
    stage.opens_the_thread().await;
    stage.sends_in_the_thread("in there").await;
    let messages = stage
        .until_in(THREAD, |messages| gone_out(messages, "in there"))
        .await;
    let sent = messages.iter().find(|message| message.body == "in there");
    let item = sent.unwrap().item.clone().unwrap();
    let edits = MatrixCmd::Edit {
        send: 0,
        room_id: ROOM.to_owned(),
        item,
        message: text_of("changed"),
    };
    stage.handle(in_the_thread(edits)).await;
    let (thread, item) = stage.told_where().await;
    assert_eq!(thread, bobs_thread());
    assert!(matches!(item, ItemRef::Event(_)));
}

/// It is refused before there is a message. The user knows it by that all the same.
#[tokio::test(flavor = "multi_thread")]
async fn of_a_file_that_was_refused_its_message_and_thread_are_told() {
    for in_a_thread in [false, true] {
        let mut stage = Stage::new(Refused::File, 403).await;
        let sends = MatrixCmd::SendFiles {
            metadata: Metadata::Keep,
            send: 1,
            room_id: ROOM.to_owned(),
            files: vec![bytes("notes.txt", "text/plain", b"notes").into()],
            caption: None,
            reply_to: None,
            noted: Vec::new(),
        };
        let mut generation = 1;
        if in_a_thread {
            stage.opens_the_thread().await;
            generation = THREAD;
            stage.handle(in_the_thread(sends)).await;
        } else {
            stage.handle(sends).await;
        }
        let (thread, item) = stage.told_where().await;
        assert_eq!(thread, in_a_thread.then(bobs_thread).flatten());
        // It is what the chat shows it by. (That it was not sent comes there by a way of its own.)
        stage.edit_mine("changed").await;
        let is_shown = |messages: &[Message]| {
            let mut all = messages.iter();
            let it = all.find(|message| message.item.as_ref() == Some(&item));
            it.is_some_and(|message| message.state == SendState::Failed)
        };
        stage.until_in(generation, is_shown).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_app_is_told_that_there_is_no_connection_and_when_that_is_over() {
    let mut stage = Stage::with_patience(Refused::Edit, 0, LONG).await;
    stage.hears([Input::NetworkGone]);
    stage.send("hello").await;
    stage.until_told(Some(HeldUp::NoConnection)).await;
    stage.hears([Input::Restarts, Input::Began, Input::Answered]);
    stage.until_told(None).await;
    stage.until(|messages| gone_out(messages, "hello")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_app_is_told_that_something_is_tried_again() {
    let mut stage = Stage::new(Refused::Message("first"), 503).await;
    stage.send("first").await;
    stage.until_told(Some(HeldUp::TriesAgain)).await;
}
