//! What the rules rest on: how the send queues of matrix-sdk behave, seen at a stand-in server.
//!
//! The rules in [`super::rules`] know nothing of the SDK, and their tests cannot say whether the
//! SDK does what they count on. That is what these tests are for. **If one of them goes red after
//! an update of the SDK, the rules have to be looked at again, and with them whoever turns the
//! switches.** To make the test fit what the SDK does now is not enough: a message may be sent too
//! early then, or never.
//!
//! What is counted on:
//!
//! - There is a switch for all rooms, and each room has its own. While the one for all is off, a
//!   room stays off that is opened for the first time, and so does what waits from before a start.
//!   One room can be switched on by itself all the same, and only that one sends.
//! - The switch for all, turned off (again), turns off a room that is on.
//! - A failure that may pass turns off the room it happened in, and no other.
//! - Behind a message that the server refused nothing goes, whatever is switched, until somebody
//!   tries that one again or throws it away.
//! - Some things that are to be sent come into being without any news: an edit of a message that
//!   was on its way when it was changed, and the second part of a file. So whether a room has
//!   something to send is asked of the store, and not worked out from the news.
//! - All else that a user writes is told on one channel for all rooms ([`ways`]). It holds a few
//!   news only, and a listener that does not keep up is told how many it missed.

use std::time::{Duration, Instant};

use matrix_sdk::send_queue::SendQueueUpdate;
use tokio::sync::broadcast::{self, error::RecvError};

use super::stage::{
    Does, ELSEWHERE, HERE, LONG, Planned, ROOMS, Stage, THERE, What, queue, server, text, until,
    what,
};
use crate::matrix::spaces::fake;
use crate::upload::tests::Scratch;

mod ways;

/// Also not when the SDK is told to go on where something waits, or when it is switched off again.
#[tokio::test(flavor = "multi_thread")]
async fn with_the_switch_for_all_off_nothing_is_sent_and_nothing_begins_by_itself() {
    let stage = Stage::new().await;
    stage.write(HERE, "here").await;
    stage.write(THERE, "there").await;
    let all = stage.client.send_queue();
    all.respawn_tasks_for_rooms_with_unsent_requests().await;
    all.set_enabled(false).await;
    for room in [HERE, THERE] {
        stage.only_these_go(room, &[]).await;
        assert!(!stage.is_on(room));
    }
    // (They would have gone.)
    all.set_enabled(true).await;
    stage.only_these_go(HERE, &["here"]).await;
    stage.only_these_go(THERE, &["there"]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_room_that_is_switched_on_sends_while_all_others_stay_off() {
    let mut stage = Stage::new().await;
    stage.write(HERE, "one").await;
    stage.write(THERE, "one there").await;
    assert_eq!(stage.told(HERE).await.0, What::New);
    assert_eq!(stage.told(THERE).await.0, What::New);
    stage.switch(HERE, true);
    assert_eq!(stage.told(HERE).await.0, What::Sent);
    // It stays on for what is written then.
    stage.write(HERE, "two").await;
    assert_eq!(stage.all_told(HERE, 2).await, [What::New, What::Sent]);
    // Nobody had opened this one yet.
    stage.write(ELSEWHERE, "one elsewhere").await;

    stage.only_these_go(HERE, &["one", "two"]).await;
    stage.only_these_go(THERE, &[]).await;
    stage.only_these_go(ELSEWHERE, &[]).await;
    assert!(!stage.client.send_queue().is_enabled(), "it is off for all");
    assert!(stage.is_on(HERE) && !stage.is_on(THERE) && !stage.is_on(ELSEWHERE));
}

/// The rooms are known from the store then, and nobody has opened any of them.
#[tokio::test(flavor = "multi_thread")]
async fn what_waits_from_before_a_start_goes_only_in_the_room_that_is_switched_on() {
    let scratch = Scratch::new("waits-over-a-start");
    let stores = scratch.0.join("stores");
    let planned = Planned::default();
    let server = server(vec![], planned.clone()).await;
    let client = fake::client_with_databases(&server, &stores).await;
    client.send_queue().set_enabled(false).await;
    for room in [HERE, THERE] {
        queue(&client, room).send(text("before")).await.unwrap();
    }
    drop(client);

    let client = fake::client_with_databases(&server, &stores).await;
    let mut stage = Stage::of(server, client, planned).await;
    let store = stage.client.state_store();
    let waiting = store.load_rooms_with_unsent_requests().await.unwrap();
    assert_eq!(waiting.len(), 2);
    stage.only_these_go(HERE, &[]).await;
    stage.switch(HERE, true);
    assert_eq!(stage.told(HERE).await.0, What::Sent);
    stage.only_these_go(HERE, &["before"]).await;
    stage.only_these_go(THERE, &[]).await;
}

/// What is on its way arrives all the same.
#[tokio::test(flavor = "multi_thread")]
async fn the_switch_for_all_turns_off_a_room_that_is_on() {
    let mut stage = Stage::new().await;
    let answers = stage.holds("on its way");
    stage.switch(HERE, true);
    stage.write(HERE, "on its way").await;
    stage.write(HERE, "behind it").await;
    until("one is on its way", || stage.has_come("on its way")).await;
    stage.client.send_queue().set_enabled(false).await;
    assert!(!stage.is_on(HERE));

    answers.add_permits(1);
    let told = stage.all_told(HERE, 3).await;
    assert_eq!(told, [What::New, What::New, What::Sent]);
    stage.only_these_go(HERE, &["on its way"]).await;
    stage.switch(HERE, true);
    stage
        .only_these_go(HERE, &["on its way", "behind it"])
        .await;
}

/// The SDK tries by itself first, and then turns the room off. What it does not touch is whether
/// the others are on.
#[tokio::test(flavor = "multi_thread")]
async fn a_failure_that_may_pass_turns_off_that_room_alone_and_it_goes_on_when_it_is_on_again() {
    let mut stage = Stage::new().await;
    stage.plan("fails", Does::Busy);
    stage.write(THERE, "waits there").await;
    assert_eq!(stage.told(THERE).await.0, What::New);
    let number = stage.write(HERE, "fails").await.transaction_id().to_owned();
    stage.write(HERE, "behind it").await;
    assert_eq!(stage.all_told(HERE, 2).await, [What::New, What::New]);
    stage.switch(ELSEWHERE, true);
    stage.switch(HERE, true);
    assert_eq!(stage.told(HERE).await, (What::Fails, number.clone()));
    assert!(!stage.is_on(HERE) && !stage.is_on(THERE));
    assert!(stage.is_on(ELSEWHERE));
    stage.write(ELSEWHERE, "goes elsewhere").await;
    let told = stage.all_told(ELSEWHERE, 2).await;
    assert_eq!(told, [What::New, What::Sent]);

    let tries = stage.asked(HERE);
    assert!(tries.iter().all(|words| words == "fails"), "{tries:?}");
    stage.takes_all();
    stage.only_these_go(HERE, &vec!["fails"; tries.len()]).await;
    assert_eq!(stage.also_told().await, [], "it does not go on by itself");
    stage.switch(HERE, true);
    assert_eq!(stage.told(HERE).await, (What::Sent, number));
    assert_eq!(stage.told(HERE).await.0, What::Sent);
    let mut all = vec!["fails"; tries.len() + 1];
    all.push("behind it");
    stage.only_these_go(HERE, &all).await;
    stage.only_these_go(THERE, &[]).await;
    println!("a failure that may pass: {} tries of the SDK", tries.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn behind_a_refused_message_nothing_goes_until_it_is_tried_again_or_thrown_away() {
    for again in [true, false] {
        let mut stage = Stage::new().await;
        stage.plan("refused", Does::Refuses);
        let refused = stage.write(HERE, "refused").await;
        stage.write(HERE, "behind it").await;
        stage.switch(HERE, true);
        let told = stage.all_told(HERE, 3).await;
        assert_eq!(told, [What::New, What::New, What::Refused]);
        // The room is on all the while, also for what is written later, and being switched off and
        // on does not help it on.
        assert!(stage.is_on(HERE));
        stage.write(HERE, "later").await;
        stage.only_these_go(HERE, &["refused"]).await;
        stage.switch(HERE, false);
        stage.switch(HERE, true);
        stage.only_these_go(HERE, &["refused"]).await;
        assert_eq!(stage.also_told().await, [What::New]);

        stage.takes_all();
        let mut all = vec!["refused"];
        if again {
            refused.unwedge().await.unwrap();
            assert_eq!(stage.told(HERE).await.0, What::Again);
            assert_eq!(stage.told(HERE).await.0, What::Sent);
            all.push("refused");
        } else {
            assert!(refused.abort().await.unwrap());
            assert_eq!(stage.told(HERE).await.0, What::Cancelled);
        }
        assert_eq!(stage.all_told(HERE, 2).await, [What::Sent, What::Sent]);
        all.extend(["behind it", "later"]);
        stage.only_these_go(HERE, &all).await;
    }
}

/// The news of the change came while the message was on its way. That the change is a message of its
/// own now, which waits, is not told.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_is_told_when_a_change_of_a_message_on_its_way_is_to_be_sent_by_itself() {
    let mut stage = Stage::new().await;
    let answers = stage.holds("first words");
    stage.switch(HERE, true);
    let message = stage.write(HERE, "first words").await;
    until("it is on its way", || stage.has_come("first words")).await;
    assert!(message.edit(text("better ones")).await.unwrap());
    stage.switch(HERE, false);
    let told = stage.all_told(HERE, 2).await;
    assert_eq!(told, [What::New, What::Replaced]);

    let number = message.transaction_id().to_owned();
    answers.add_permits(1);
    assert_eq!(stage.told(HERE).await, (What::Sent, number.clone()));
    assert_eq!(stage.also_told().await, []);
    assert_eq!(stage.stored(HERE).await, 1, "the change waits");
    stage.only_these_go(HERE, &["first words"]).await;

    // It has a number that nobody has heard of.
    stage.switch(HERE, true);
    let (sent, its_number) = stage.told(HERE).await;
    assert_eq!(sent, What::Sent);
    assert_ne!(its_number, number);
    stage
        .only_these_go(HERE, &["first words", "better ones"])
        .await;
}

/// The small version goes first, then the file itself, then the message about them. Only the room's
/// own channel tells of the first step.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_is_told_when_the_second_part_of_a_file_is_to_be_sent() {
    let mut stage = Stage::new().await;
    let answers = stage.holds("the small version");
    let (_, mut own) = stage.queue(HERE).subscribe().await.unwrap();
    stage.switch(HERE, true);
    stage.sends_picture(HERE).await;
    until("it is on its way", || stage.has_come("the small version")).await;
    stage.switch(HERE, false);
    assert_eq!(stage.told(HERE).await.0, What::New);

    answers.add_permits(1);
    assert_eq!(stage.also_told().await, []);
    assert_eq!(stage.stored(HERE).await, 1, "the file itself waits");
    assert!(!stage.has_come("the whole file"));

    stage.switch(HERE, true);
    let told = stage.all_told(HERE, 2).await;
    assert_eq!(told, [What::Replaced, What::Sent]);
    stage.only_these_go(HERE, &["picture.png"]).await;
    let mut also = Vec::new();
    while let Ok(update) = own.try_recv() {
        also.push(what(&update));
    }
    let uploads = also.iter().filter(|what| **what == What::Uploaded);
    assert_eq!(uploads.count(), 2, "{also:?}");
}

/// How many of the news a listener heard, how many it missed, and in how many gaps.
#[derive(Debug, Default)]
struct Heard {
    all: usize,
    missed: usize,
    gaps: usize,
}

/// Listens until `n` were told, and does something else for the time `busy` after each.
async fn hears(mut news: broadcast::Receiver<SendQueueUpdate>, n: usize, busy: Duration) -> Heard {
    let mut heard = Heard::default();
    let listens = async {
        while heard.all + heard.missed < n {
            match news.recv().await {
                Ok(_) => heard.all += 1,
                Err(RecvError::Lagged(missed)) => {
                    heard.missed += usize::try_from(missed).unwrap();
                    heard.gaps += 1;
                }
                Err(RecvError::Closed) => break,
            }
            if !busy.is_zero() {
                tokio::time::sleep(busy).await;
            }
        }
    };
    let _ = tokio::time::timeout(LONG, listens).await;
    heard
}

/// The channel holds 32. Whoever hears of a gap has to ask the store what waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_listener_that_does_not_keep_up_with_a_burst_is_told_how_much_it_missed() {
    const EACH: usize = 40;
    const ALL: usize = EACH * ROOMS.len();
    let stage = Stage::new().await;
    let listen = |busy| {
        let news = stage.client.send_queue().subscribe();
        tokio::spawn(hears(news, 2 * ALL, busy))
    };
    let quick = listen(Duration::ZERO);
    let slow = listen(Duration::from_millis(1));
    let mut asleep = stage.client.send_queue().subscribe();

    let started = Instant::now();
    let writing = ROOMS.map(|room| {
        let queue = stage.queue(room);
        tokio::spawn(async move {
            for n in 0..EACH {
                queue.send(text(&format!("{n}"))).await.unwrap();
            }
        })
    });
    for writes in writing {
        writes.await.unwrap();
    }
    let written = started.elapsed();
    let missed = asleep.recv().await;
    let expected = u64::try_from(ALL - 32).unwrap();
    assert!(
        matches!(missed, Err(RecvError::Lagged(n)) if n == expected),
        "{missed:?}"
    );
    let mut kept = 0;
    while asleep.try_recv().is_ok() {
        kept += 1;
    }
    assert_eq!(kept, 32, "it goes on with the latest");

    let started = Instant::now();
    for room in ROOMS {
        stage.switch(room, true);
    }
    let all_went = || ROOMS.iter().all(|room| stage.asked(room).len() == EACH);
    until("all are sent", all_went).await;
    let sent = started.elapsed();
    for (who, listener) in [("one that only listens", quick), ("busy for 1 ms", slow)] {
        let heard = listener.await.unwrap();
        println!("{ALL} messages, written in {written:?}, sent in {sent:?}: {who}: {heard:?}");
        let told = heard.all + heard.missed;
        assert_eq!(told, 2 * ALL, "one when written, one when sent");
    }
}
