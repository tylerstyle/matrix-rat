//! What is said of a change, by what the store has of it and what was heard of its message. The clock
//! stands still but for the waiting, so each test decides what happens in which moment.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use matrix_sdk::ruma::MilliSecondsSinceUnixEpoch;
use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
use matrix_sdk_base::store::SerializableEventContent;

use super::*;
use crate::matrix::{MatrixEventRx, MatrixEventTx, matrix_event_channel};

const ROOM: &str = "!room:localhost";
/// The message and its change, by their numbers in the queue.
const MESSAGE: &str = "message";
const CHANGE: &str = "change";
/// What the server calls the message.
const SENT: &str = "$sent:localhost";

/// What is said of a change.
#[derive(Debug, PartialEq)]
enum Said {
    Queued,
    NotSent,
    Unsure,
}

struct Seat {
    client: Client,
    went: Went,
    noted: Noted,
    /// The user has left the room.
    left: Arc<AtomicBool>,
    tells: MatrixEventTx,
    events: MatrixEventRx,
}

impl Seat {
    async fn new() -> Self {
        let nowhere = Client::builder().homeserver_url("http://127.0.0.1:1");
        let client = nowhere.build().await.unwrap();
        let (tells, events) = matrix_event_channel();
        let (went, _) = Went::listen(&client, tells.clone());
        let left = Arc::new(AtomicBool::new(false));
        let is_left = left.clone();
        let is_left = move |_: &RoomId| is_left.load(Ordering::SeqCst);
        let (noted, _) = Noted::watch(client.clone(), went.clone(), is_left);
        Self {
            client,
            went,
            noted,
            left,
            tells,
            events,
        }
    }

    fn room() -> OwnedRoomId {
        ROOM.try_into().unwrap()
    }

    /// The change stands beside the queue.
    async fn is_noted(&self) {
        let better = RoomMessageEventContent::text_plain("better");
        let kind = DependentQueuedRequestKind::EditEvent {
            new_content: SerializableEventContent::new(&better.into()).unwrap(),
            extra_content: None,
        };
        let store = self.client.state_store();
        let change = OwnedTransactionId::from(CHANGE);
        let now = MilliSecondsSinceUnixEpoch::now();
        let room = Self::room();
        let notes =
            store.save_dependent_queued_request(&room, MESSAGE.into(), change.into(), now, kind);
        notes.await.unwrap();
    }

    /// It stands there no more, and the queue does not have it either.
    async fn is_gone(&self) {
        let change = OwnedTransactionId::from(CHANGE).into();
        let room = Self::room();
        let store = self.client.state_store();
        let takes = store.remove_dependent_queued_request(&room, &change);
        assert!(takes.await.unwrap());
    }

    fn answer(&self) -> Answer {
        Answer::new(self.tells.clone(), |why| match why {
            Why::Unsure => MatrixEvent::EditUnsure(1),
            Why::Stopped | Why::Because(_) => MatrixEvent::EditNotSent {
                send: 1,
                reason: String::new(),
            },
        })
    }

    fn change() -> Beside {
        Beside {
            room: Self::room(),
            message: MESSAGE.into(),
            change: CHANGE.into(),
        }
    }

    /// It was noted in this session, or in one `before`.
    fn watches(&self, before: bool) {
        match before {
            true => self.noted.add_again(Self::change(), 1, self.answer()),
            false => self.noted.add(Self::change(), Some(1), self.answer()),
        }
    }

    fn went(&self, number: &str, sent: &str) {
        self.went.tell(number.into(), sent.try_into().unwrap());
    }

    /// Whether anything was said until now of the change.
    fn has_said(&mut self) -> bool {
        std::iter::from_fn(|| self.events.try_recv().ok())
            .any(|event| !matches!(event, MatrixEvent::MessageWent { .. }))
    }

    /// What is said within a minute.
    async fn says(&mut self) -> Option<Said> {
        let next = async {
            loop {
                match self.events.recv().await.unwrap() {
                    MatrixEvent::EditQueued(1) => return Said::Queued,
                    MatrixEvent::EditNotSent { .. } => return Said::NotSent,
                    MatrixEvent::EditUnsure(1) => return Said::Unsure,
                    MatrixEvent::MessageWent { .. } => {}
                    other => panic!("{other:?}"),
                }
            }
        };
        rt::timeout(Duration::from_secs(60), next).await.ok()
    }
}

/// The store lets go of a change a moment before it is heard that it went out, so there is a while in
/// which it is still looked for. The user changes the message again at any moment until it is said that
/// the change was dropped.
#[tokio::test(start_paused = true)]
async fn nothing_is_said_of_a_change_that_was_replaced_while_it_was_looked_for() {
    for message in [
        ItemRef::Transaction(MESSAGE.to_owned()),
        ItemRef::Event(SENT.to_owned()),
    ] {
        let mut silent = 0;
        for after in 0..60 {
            let mut seat = Seat::new().await;
            seat.is_noted().await;
            seat.watches(false);
            rt::sleep(LATER * 3).await;
            seat.went(MESSAGE, SENT);
            seat.is_gone().await;
            rt::sleep(HEARD_LOOK * after).await;
            if seat.has_said() {
                continue;
            }
            seat.noted.is_over(&message);
            assert_eq!(seat.says().await, None, "{after}");
            silent += 1;
        }
        // It is looked for at least for a second.
        assert!(silent >= HEARD_LOOKS, "{silent}");
        assert!(silent < 60, "the change was not dropped");
    }
}

/// A room can stand still for hours while others go on, and [`Went`] keeps the last few hundred.
#[tokio::test(start_paused = true)]
async fn that_its_message_went_out_is_known_as_long_as_the_change_waits() {
    for replaced in [false, true] {
        let mut seat = Seat::new().await;
        seat.is_noted().await;
        seat.watches(false);
        seat.went(MESSAGE, SENT);
        rt::sleep(LATER * 3).await;
        for n in 0..1000 {
            seat.went(&n.to_string(), &format!("${n}:localhost"));
        }
        if replaced {
            seat.noted.is_over(&ItemRef::Event(SENT.to_owned()));
        }
        seat.is_gone().await;
        let said = (!replaced).then_some(Said::NotSent);
        assert_eq!(seat.says().await, said);
    }
}

/// The session in which the change was noted is over, and the one after it is asked.
#[tokio::test(start_paused = true)]
async fn what_became_of_a_change_is_found_out_in_the_next_session() {
    type Happens = fn(&Seat);
    // What was heard since this session began, and what is said once the change is gone: if it was there
    // at the start, and if it was not.
    let all: [(Happens, Said, Said); 3] = [
        (|_| {}, Said::Queued, Said::Unsure),
        (
            |seat| seat.went(MESSAGE, SENT),
            Said::NotSent,
            Said::NotSent,
        ),
        (
            |seat| seat.went(CHANGE, "$changed:localhost"),
            Said::Queued,
            Said::Queued,
        ),
    ];
    for (happens, if_there, if_not) in all {
        for (is_there, said) in [(true, if_there), (false, if_not)] {
            let mut seat = Seat::new().await;
            if is_there {
                seat.is_noted().await;
            }
            seat.watches(true);
            rt::sleep(SOON * 3).await;
            happens(&seat);
            if is_there {
                seat.is_gone().await;
            }
            assert_eq!(seat.says().await, Some(said), "{is_there}");
            assert_eq!(seat.says().await, None, "it is said once");
        }
    }
}

/// The message went out right before the end of that session, and only the store knows it.
#[tokio::test(start_paused = true)]
async fn a_change_whose_message_went_out_in_the_session_before_can_be_dropped_too() {
    let mut seat = Seat::new().await;
    seat.is_noted().await;
    let hello = RoomMessageEventContent::text_plain("hello");
    let arrived = SentRequestKey::Event {
        event_id: SENT.try_into().unwrap(),
        event: matrix_sdk::ruma::serde::Raw::new(&hello.into()).unwrap(),
        event_type: "m.room.message".to_owned(),
    };
    let room = Seat::room();
    let store = seat.client.state_store();
    let marks = store.mark_dependent_queued_requests_as_ready(&room, MESSAGE.into(), arrived);
    assert_eq!(marks.await.unwrap(), 1);
    seat.watches(true);
    rt::sleep(SOON * 3).await;
    seat.is_gone().await;
    assert_eq!(seat.says().await, Some(Said::NotSent));
}

/// The app asks at the start of each session, and one may begin twice for it.
#[tokio::test(start_paused = true)]
async fn whoever_asks_twice_is_told_once() {
    let mut seat = Seat::new().await;
    seat.watches(true);
    seat.watches(true);
    assert_eq!(seat.says().await, Some(Said::Unsure));
    assert_eq!(seat.says().await, None);
}

/// What it was seen to be is not forgotten by that.
#[tokio::test(start_paused = true)]
async fn whoever_asks_again_is_told_what_was_seen_since_the_first_time() {
    let mut seat = Seat::new().await;
    seat.is_noted().await;
    seat.watches(true);
    seat.went(MESSAGE, SENT);
    rt::sleep(LATER * 3).await;
    // (Nobody else knows any more that its message went out.)
    for n in 0..1000 {
        seat.went(&n.to_string(), &format!("${n}:localhost"));
    }
    seat.is_gone().await;
    seat.watches(true);
    assert_eq!(seat.says().await, Some(Said::NotSent));
    assert_eq!(seat.says().await, None);
}

/// The room is left and forgotten, and what waited there with it, also if the message was out already.
#[tokio::test(start_paused = true)]
async fn a_change_in_a_room_that_was_left_was_not_dropped() {
    // Of a poll nothing is said at all, as the app keeps no words of it.
    for (send, said) in [(Some(1), Some(Said::Queued)), (None, None)] {
        let mut seat = Seat::new().await;
        seat.is_noted().await;
        seat.noted.add(Seat::change(), send, seat.answer());
        seat.went(MESSAGE, SENT);
        rt::sleep(LATER * 3).await;
        seat.left.store(true, Ordering::SeqCst);
        seat.is_gone().await;
        assert_eq!(seat.says().await, said);
        assert_eq!(seat.says().await, None);
    }
}

/// The user keeps a message that was to be deleted, and the app asks for the change of it once more.
#[tokio::test(start_paused = true)]
async fn a_change_is_waited_for_if_its_message_was_not_deleted_after_all() {
    let mut seat = Seat::new().await;
    seat.is_noted().await;
    seat.went(MESSAGE, SENT);
    seat.noted
        .is_deleted(&ItemRef::Transaction(MESSAGE.to_owned()));
    seat.watches(true);
    seat.went(CHANGE, "$changed");
    seat.is_gone().await;
    assert_eq!(seat.says().await, Some(Said::Queued));
}

/// The user deletes a message while the change of it is just being written.
#[tokio::test(start_paused = true)]
async fn a_change_of_a_message_that_is_deleted_already_is_not_waited_for() {
    for message in [
        ItemRef::Transaction(MESSAGE.to_owned()),
        ItemRef::Event(SENT.to_owned()),
    ] {
        let mut seat = Seat::new().await;
        seat.is_noted().await;
        seat.went(MESSAGE, SENT);
        seat.noted.is_deleted(&message);
        seat.watches(false);
        seat.is_gone().await;
        assert_eq!(seat.says().await, None);
    }
}
