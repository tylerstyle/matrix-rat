//! What is looked up at a stand-in server's client, and that there is always an answer.

use matrix_sdk::ruma::{MilliSecondsSinceUnixEpoch, OwnedTransactionId, TransactionId, event_id};
use matrix_sdk_base::store::{ChildTransactionId, SentRequestKey};

use super::*;
use crate::matrix::outbox::stage::{Does, ELSEWHERE, HERE, LEFT, Stage, THERE, text, until};
use crate::matrix::spaces::fake;
use crate::upload::tests::Scratch;

fn id(room: &str) -> OwnedRoomId {
    room.try_into().unwrap()
}

/// Answers for each of `HERE` and `ELSEWHERE` something else, forgets `THERE`, or panics.
#[derive(Clone)]
struct People {
    panics: bool,
    /// Why a look at the members comes to nothing.
    cut_short: Option<Blocked>,
}

impl AsksForPeople for People {
    /// (Before there is anything to wait for.)
    fn queues(
        self,
        client: Client,
        rooms: Vec<OwnedRoomId>,
        everywhere: bool,
    ) -> impl Future<Output = Option<BTreeMap<OwnedRoomId, Queue>>> + Send {
        assert!(!self.panics, "on purpose");
        what_waits(client, rooms, everywhere)
    }

    async fn devices(self, _: Vec<OwnedRoomId>) -> Vec<(Vec<OwnedRoomId>, Devices)> {
        assert!(!self.panics, "on purpose");
        vec![
            (vec![id(HERE)], Devices::Known),
            (vec![id(ELSEWHERE)], Devices::Silent),
        ]
    }

    async fn members(self, _: Vec<OwnedRoomId>, _: u64, _: bool) -> Result<(), Blocked> {
        assert!(!self.panics, "on purpose");
        self.cut_short.map_or(Ok(()), Err)
    }
}

async fn asked(stage: &Stage, panics: bool, question: Question) -> Vec<Input> {
    let people = People {
        panics,
        cut_short: None,
    };
    answer(question, stage.client.clone(), people).await
}

async fn queue_in(stage: &Stage, room: &str) -> Queue {
    let store = stage.client.state_store();
    queue_of(store, &id(room)).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn what_lies_in_a_queue_is_what_the_sdk_would_do_with_it() {
    let mut stage = Stage::new().await;
    assert_eq!(queue_in(&stage, HERE).await, Queue::Empty);
    stage.plan("refused", Does::Refuses);
    let refused = stage.write(HERE, "refused").await;
    stage.write(HERE, "behind it").await;
    assert_eq!(queue_in(&stage, HERE).await, Queue::Ready);
    stage.switch(HERE, true);
    stage.all_told(HERE, 3).await;
    assert_eq!(queue_in(&stage, HERE).await, Queue::Blocked);
    stage.switch(HERE, false);
    refused.abort().await.unwrap();
    assert_eq!(queue_in(&stage, HERE).await, Queue::Ready);
}

/// The rooms that were asked for, and the others only if they were to be found, too. One that the
/// client does not know (or the user is not in) is not named at all.
#[tokio::test(flavor = "multi_thread")]
async fn other_rooms_are_named_only_when_they_are_asked_for() {
    let stage = Stage::new().await;
    stage.write(THERE, "there").await;
    assert!(stage.client.get_room(&id(LEFT)).is_some());
    let rooms = vec![id(HERE), id(LEFT), id("!nobody:localhost")];
    for everywhere in [false, true] {
        let question = Question::Waiting {
            number: 7,
            rooms: rooms.clone(),
            on: vec![],
            everywhere,
        };
        let answers = asked(&stage, false, question).await;
        let [
            Input::Waiting {
                number: 7,
                found: Some(found),
                still,
            },
        ] = answers.as_slice()
        else {
            panic!("{answers:?}");
        };
        let mut expected = BTreeMap::from([(id(HERE), Queue::Empty)]);
        if everywhere {
            expected.insert(id(THERE), Queue::Ready);
        }
        assert!(*found == expected && still.is_empty());
    }
}

/// Something that is to be done after another message, as the store has it: `sent` says that the
/// other one is with the server.
async fn depends(stage: &Stage, kind: DependentQueuedRequestKind, sent: bool) {
    let store = stage.client.state_store();
    let room = id(HERE);
    let parent: OwnedTransactionId = TransactionId::new();
    let (own, now) = (ChildTransactionId::new(), MilliSecondsSinceUnixEpoch::now());
    let saves = store.save_dependent_queued_request(&room, &parent, own, now, kind);
    saves.await.unwrap();
    if sent {
        let key = SentRequestKey::Event {
            event_id: event_id!("$sent:localhost").to_owned(),
            event: matrix_sdk::ruma::serde::Raw::from_json_string("{}".to_owned()).unwrap(),
            event_type: "m.room.message".to_owned(),
        };
        let marks = store.mark_dependent_queued_requests_as_ready(&room, &parent, key);
        assert_eq!(marks.await.unwrap(), 1);
    }
}

#[tokio::test]
async fn what_is_to_come_after_another_counts_once_that_is_sent() {
    let reacts = || DependentQueuedRequestKind::ReactEvent {
        key: "yes".to_owned(),
    };
    let deletes = || DependentQueuedRequestKind::RedactEventWithReason { reason: None };
    // What it was to come after is not there and was never sent: nothing will ever become of it.
    for (kind, sent, queue) in [
        (reacts(), true, Queue::Ready),
        (reacts(), false, Queue::Empty),
        // The SDK does that by itself. It stays there if it failed.
        (deletes(), true, Queue::Empty),
        (deletes(), false, Queue::Empty),
    ] {
        let stage = Stage::new().await;
        depends(&stage, kind.clone(), sent).await;
        assert_eq!(
            queue_in(&stage, HERE).await,
            queue,
            "{kind:?}, sent: {sent}"
        );
    }
}

/// The SDK sends it before the message that was refused, which holds up only what was written after it.
#[tokio::test(flavor = "multi_thread")]
async fn what_became_ready_counts_also_where_a_message_was_refused() {
    let mut stage = Stage::new().await;
    stage.plan("refused", Does::Refuses);
    stage.write(HERE, "refused").await;
    stage.switch(HERE, true);
    stage.all_told(HERE, 2).await;
    stage.switch(HERE, false);
    assert_eq!(queue_in(&stage, HERE).await, Queue::Blocked);
    let reacts = DependentQueuedRequestKind::ReactEvent {
        key: "yes".to_owned(),
    };
    depends(&stage, reacts, true).await;
    assert_eq!(queue_in(&stage, HERE).await, Queue::Ready);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edit_of_a_message_that_was_on_its_way_counts_once_that_is_sent() {
    let mut stage = Stage::new().await;
    let answers = stage.holds("first words");
    let message = stage.write(HERE, "first words").await;
    stage.switch(HERE, true);
    until("it is on its way", || stage.has_come("first words")).await;
    message.edit(text("better ones")).await.unwrap();
    stage.switch(HERE, false);
    answers.add_permits(1);
    // Written, changed, sent.
    stage.all_told(HERE, 3).await;
    assert_eq!(queue_in(&stage, HERE).await, Queue::Ready);
}

#[tokio::test(flavor = "multi_thread")]
async fn that_a_look_came_to_nothing_is_an_answer_too() {
    let scratch = Scratch::new("closed-stores");
    let mut stage = Stage::new().await;
    let looks = |on: &[OwnedRoomId]| Question::Waiting {
        number: 7,
        rooms: vec![id(HERE)],
        on: on.to_vec(),
        everywhere: true,
    };
    let is_nothing = |answers: &[Input]| {
        let [
            Input::Waiting {
                number: 7,
                found: None,
                still,
            },
        ] = answers
        else {
            panic!("{answers:?}");
        };
        // What becomes of those the owner sees for itself.
        assert!(*still == [id(HERE)]);
    };
    is_nothing(&asked(&stage, true, looks(&[id(HERE)])).await);

    // The store cannot be read.
    let client = fake::client_with_databases(&stage.server, &scratch.0.join("stores")).await;
    client.pause().await.unwrap();
    stage.client = client;
    is_nothing(&asked(&stage, false, looks(&[id(HERE)])).await);
}

#[tokio::test]
async fn whoever_asks_for_people_may_panic_or_forget_a_room() {
    let stage = Stage::new().await;
    let rooms = vec![id(HERE), id(THERE), id(ELSEWHERE)];
    for panics in [false, true] {
        let question = Question::Devices {
            number: 3,
            rooms: rooms.clone(),
        };
        let mut told = BTreeMap::new();
        for answer in asked(&stage, panics, question).await {
            let Input::Devices {
                number: 3,
                rooms,
                answer,
            } = answer
            else {
                panic!("{answer:?}");
            };
            assert!(!rooms.is_empty());
            for room in rooms {
                assert!(told.insert(room, answer).is_none());
            }
        }
        let expected = if panics {
            [Devices::LeftOut; 3]
        } else {
            [Devices::Known, Devices::LeftOut, Devices::Silent]
        };
        assert!(told == rooms.iter().cloned().zip(expected).collect());

        let question = Question::Members {
            number: 4,
            rooms: rooms.clone(),
            blind: false,
        };
        let answers = asked(&stage, panics, question).await;
        let [Input::Members { number: 4, rooms }] = answers.as_slice() else {
            panic!("{answers:?}");
        };
        assert_eq!(rooms.len(), 3);
    }
}

/// Of the fence nobody else may have heard. After everything else the members are asked for by a new
/// number anyway, and an answer that has them asked for at once could go round and round.
#[tokio::test]
async fn a_look_that_was_cut_short_is_no_answer_and_only_the_fence_has_it_had_again() {
    let stage = Stage::new().await;
    for why in [
        Blocked::Over,
        Blocked::Broken,
        Blocked::Fenced,
        Blocked::Paused,
        Blocked::NotReady,
    ] {
        let people = People {
            panics: false,
            cut_short: Some(why),
        };
        let question = Question::Members {
            number: 4,
            rooms: vec![id(HERE)],
            blind: false,
        };
        let answers = answer(question, stage.client.clone(), people).await;
        match answers.as_slice() {
            [Input::MembersUnsure] => assert_eq!(why, Blocked::Fenced),
            [] => assert_ne!(why, Blocked::Fenced),
            other => panic!("{why:?}: {other:?}"),
        }
    }
}
