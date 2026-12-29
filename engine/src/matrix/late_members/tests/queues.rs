//! With the owner of the send queues at work: when it has the list of a room fetched.

use futures::stream::{self, StreamExt as _};
use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
use tokio::sync::watch;

use super::*;
use crate::matrix::matrix_event_channel;
use crate::matrix::outbox::{Input, Keeper, Manner, People};

fn only_us(_: usize) -> fake::Reply {
    fake::Reply::Json(list(&[(fake::ME, "join")]))
}

/// The owner for the queues of the room's client, which has heard nothing of the sync yet. A room waits
/// for that for `patience`.
async fn owner(room: &Room, late: &LateMembers, patience: Duration) -> Keeper {
    owner_behind(&watch::Sender::new(false), room, late, patience).await
}

async fn owner_behind(
    fence: &watch::Sender<bool>,
    room: &Room,
    late: &LateMembers,
    patience: Duration,
) -> Keeper {
    let client = room.client();
    let (events, fence) = (matrix_event_channel().0, fence.subscribe());
    let mut keeper = Keeper::new(client.clone(), fence, events, Manner::new(patience, &[])).await;
    let (devices, left) = Default::default();
    let people = People {
        client: client.clone(),
        devices: Default::default(),
        door: Door::new(keeper.outbox(), late.clone(), devices, left),
    };
    keeper.begin(client, people, || {
        stream::iter([true]).chain(stream::pending())
    });
    keeper
}

async fn until(what: &str, there: impl Fn() -> bool) {
    for _ in 0..2000 {
        if there() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Something is written in the room, and goes out through its queue.
async fn a_message_goes(server: &fake::Server, room: &Room) {
    let before = sent_as(server, "m.room.encrypted");
    let hello = RoomMessageEventContent::text_plain("hello");
    room.send_queue().send(hello.into()).await.unwrap();
    until("the message", || {
        sent_as(server, "m.room.encrypted") > before
    })
    .await;
}

/// What goes through the queue of a room and what goes past it ask by the numbers of one session. With
/// a number of its own for one of the two, the higher one would silence the other in the outages after.
#[tokio::test(flavor = "multi_thread")]
async fn the_queue_and_the_door_have_the_list_fetched_once_between_them_in_each_outage() {
    for queue_first in [true, false] {
        let (server, room, late) = stage(true, 1, only_us).await;
        let mut keeper = owner(&room, &late, Duration::ZERO).await;
        let outbox = keeper.outbox();
        let nothing = (Default::default(), Default::default());
        let door = Door::new(outbox.clone(), late.clone(), nothing.0, nothing.1);
        for outage in 1..4 {
            for through_the_queue in [queue_first, !queue_first, queue_first] {
                if through_the_queue {
                    a_message_goes(&server, &room).await;
                } else {
                    let limit = Duration::from_secs(20);
                    assert_eq!(door.before_direct(&room, limit).await, Ok(()));
                    // As the SDK does before it encrypts anything.
                    about_to_send(&room).await;
                }
                let lists = lists_asked_for(&server);
                assert_eq!(lists, 1 + outage, "the queue first: {queue_first}");
            }
            let before = outbox.session().borrow().list_no();
            outbox.tell(Input::Slept);
            let is_new = || outbox.session().borrow().list_no() > before;
            until("the next outage", is_new).await;
        }
        keeper.end().await;
    }
}

/// Everybody can read what is said there.
#[tokio::test(flavor = "multi_thread")]
async fn before_a_message_that_is_not_encrypted_nobody_asks_who_is_there() {
    let (server, room, late) = stage(false, 1, only_us).await;
    room.update_room_info(|mut info| {
        info.mark_encryption_state_synced();
        (info, RoomInfoNotableUpdateReasons::empty())
    })
    .await;
    room.mark_members_missing();
    let mut keeper = owner(&room, &late, Duration::ZERO).await;
    let hello = RoomMessageEventContent::text_plain("hello");
    room.send_queue().send(hello.into()).await.unwrap();
    until("the message", || sent_as(&server, "m.room.message") == 1).await;
    assert_eq!(lists_asked_for(&server), 1);
    keeper.end().await;
}

/// Every list but the first is on its way until there is a permit.
async fn with_slow_lists(way: &Arc<Semaphore>) -> (fake::Server, Room, LateMembers) {
    let way = way.clone();
    let lists = move |n| match n {
        0 => only_us(n),
        _ => fake::Reply::Held(way.clone(), list(&[(fake::ME, "join")])),
    };
    stage(true, 1, lists).await
}

/// The room does not go on without its list, for which the SDK would ask then, nor wait until the time
/// of the first question is over. The fence is one that nobody else has noticed.
#[tokio::test(flavor = "multi_thread")]
async fn a_look_that_a_pause_or_the_write_fence_cuts_short_is_had_again() {
    let runs = [false, true].map(async |pauses| {
        let way = Arc::new(Semaphore::new(0));
        let (server, room, late) = with_slow_lists(&way).await;
        let fence = watch::Sender::new(false);
        let mut keeper = owner_behind(&fence, &room, &late, Duration::ZERO).await;
        let hello = RoomMessageEventContent::text_plain("hello");
        room.send_queue().send(hello.into()).await.unwrap();
        until("the question", || lists_asked_for(&server) == 2).await;
        if pauses {
            keeper.pause();
        } else {
            fence.send_replace(true);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(lists_asked_for(&server), 2);
        if pauses {
            keeper.resume();
        } else {
            fence.send_replace(false);
        }
        let since = Instant::now();
        until("the next one", || lists_asked_for(&server) == 3).await;
        assert!(since.elapsed() < Duration::from_secs(2), "pauses: {pauses}");
        assert!(!room.send_queue().is_enabled(), "pauses: {pauses}");
        // (One may be taken for the answer that nobody waits for any more.)
        way.add_permits(2);
        until("the message", || sent_as(&server, "m.room.encrypted") == 1).await;
        assert_eq!(lists_asked_for(&server), 3, "pauses: {pauses}");
        keeper.end().await;
    });
    futures::future::join_all(runs).await;
}

/// A room waits for a list for a few seconds, and what goes out then for the same one: a server that
/// takes long is asked once, and nobody waits longer than it takes.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_takes_longer_than_the_room_waits_is_asked_for_once() {
    let way = Arc::new(Semaphore::new(0));
    let (server, room, late) = with_slow_lists(&way).await;
    let mut keeper = owner(&room, &late, Duration::ZERO).await;
    let hello = RoomMessageEventContent::text_plain("hello");
    room.send_queue().send(hello.into()).await.unwrap();
    until("the question", || lists_asked_for(&server) == 2).await;
    let goes = room.send_queue();
    until("the room goes on", || goes.is_enabled()).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(sent_as(&server, "m.room.encrypted"), 0);
    // (For one more request there would be no answer.)
    way.add_permits(1);
    until("the message", || sent_as(&server, "m.room.encrypted") == 1).await;
    assert_eq!(lists_asked_for(&server), 2);
    keeper.end().await;
}

/// The computer slept, and the sync does not answer since. What is written then goes after a while all
/// the same, and to whoever came meanwhile. That takes one list, for everything that is written; also
/// if something is written while the room is still being seen to, which here takes longer than anybody
/// waits for it.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_sleep_without_an_answer_the_list_is_fetched_once() {
    const PATIENCE: Duration = Duration::from_millis(700);
    let runs = [false, true].map(async |takes_long| {
        let (server, room, late) = stage(true, 1, only_us).await;
        let mut keeper = owner(&room, &late, PATIENCE).await;
        let outbox = keeper.outbox();
        outbox.tell(Input::Began);
        outbox.tell(Input::Answered);
        let session = outbox.session();
        until("the sync", || !session.borrow().is_blind()).await;
        a_message_goes(&server, &room).await;
        assert_eq!(lists_asked_for(&server), 1, "all is well");

        let slept = Instant::now();
        outbox.tell(Input::Slept);
        until("the word of it", || session.borrow().is_blind()).await;
        if takes_long {
            late.hold_next(Duration::from_secs(6));
        }
        a_message_goes(&server, &room).await;
        assert!(slept.elapsed() >= PATIENCE, "it did not wait for the sync");
        a_message_goes(&server, &room).await;
        if takes_long {
            let took = slept.elapsed();
            assert_eq!(lists_asked_for(&server), 1, "after {took:?}");
            tokio::time::sleep(Duration::from_secs(7).saturating_sub(slept.elapsed())).await;
        }
        for _ in 0..2 {
            a_message_goes(&server, &room).await;
            assert_eq!(lists_asked_for(&server), 2, "takes long: {takes_long}");
        }
        keeper.end().await;
    });
    futures::future::join_all(runs).await;
}
