//! More news than the SDK's channel holds. That is nothing out of the ordinary: it holds 32, and each
//! message brings two. (How many are missed in a burst, `sdk_tests` shows.) What was missed is found by
//! looking.

use super::*;
use crate::matrix::outbox::stage::{ELSEWHERE, What, queue};

/// More than the channel holds.
const MANY: usize = 40;

fn numbered(n: usize) -> Vec<String> {
    (0..n).map(|n| format!("message {n}")).collect()
}

impl World {
    async fn writes_all(&self, room: &str, words: &[String]) {
        for words in words {
            self.stage.write(room, words).await;
        }
    }

    async fn all_go(&self, room: &str, words: &[String]) {
        let words: Vec<_> = words.iter().map(String::as_str).collect();
        self.stage.only_these_go(room, &words).await;
    }
}

/// How many looks 200 messages take if each look lasts as long as what goes on beside it. One finds
/// what waits everywhere, as news were lost. The next is for what was heard during that one, and then
/// all is known. A third begins as the first message has gone, and a fourth sees that nothing is left.
const LOOKS: usize = 4;

#[tokio::test(flavor = "multi_thread")]
async fn a_burst_in_five_rooms_is_as_many_looks_as_there_are_times_to_look() {
    let world = World::all_is_well().await;
    let looks = &world.people.looks;
    let before = looks.count();
    let count = || {
        let (all, everywhere) = looks.count();
        (all - before.0, everywhere - before.1)
    };
    let hold = |is_held| looks.held.store(is_held, Ordering::SeqCst);
    let words = numbered(MANY);
    let answers = world.stage.holds("message 0");
    hold(true);
    world.stands_still().await;
    for room in ROOMS {
        world.writes_all(room, &words).await;
    }
    world.goes_on();
    world.it_was_heard().await;
    assert_eq!(
        count(),
        (1, 1),
        "news were lost, or it would not look everywhere"
    );
    hold(false);
    let is_on_its_way = |room| !world.stage.asked(room).is_empty();
    until("every room is on", || ROOMS.into_iter().all(is_on_its_way)).await;
    hold(true);
    answers.add_permits(ROOMS.len());
    let words: Vec<_> = words.iter().map(String::as_str).collect();
    for room in ROOMS {
        world.stage.only_these_go(room, &words).await;
    }
    hold(false);
    world.nothing_is_on().await;
    let (all, everywhere) = count();
    println!("200 messages: {all} looks, {everywhere} of them everywhere");
    assert!(all <= LOOKS, "{all}");
    assert_eq!(looks.at_once.load(Ordering::SeqCst), 1);
}

/// With all of it at once, and the looks as fast as they are.
#[tokio::test(flavor = "multi_thread")]
async fn a_burst_in_five_rooms_goes_once_and_in_order() {
    let world = World::all_is_well().await;
    let words = numbered(MANY);
    let writes = ROOMS.map(|room| {
        let (queue, words) = (queue(&world.stage.client, room), words.clone());
        async move {
            for words in &words {
                queue.send(text(words)).await.unwrap();
            }
        }
    });
    futures::future::join_all(writes).await;
    for room in ROOMS {
        world.all_go(room, &words).await;
    }
    world.nothing_is_on().await;
    assert_eq!(world.people.looks.at_once.load(Ordering::SeqCst), 1);
}

/// Ten gaps while a look is under way: one more look for every room, and not ten.
#[tokio::test(flavor = "multi_thread")]
async fn however_much_is_missed_one_look_everywhere_is_under_way_and_one_due() {
    let mut world = World::new(PATIENCE, PAUSES).await;
    let looks = world.people.looks.clone();
    looks.held.store(true, Ordering::SeqCst);
    world.begin();
    until("the first look is under way", || looks.count() == (1, 1)).await;
    let words = numbered(10 * MANY);
    for words in words.chunks(MANY) {
        world.stands_still().await;
        world.writes_all(HERE, words).await;
        world.goes_on();
        world.it_was_heard().await;
    }
    assert_eq!(looks.count(), (1, 1), "one at a time");
    looks.held.store(false, Ordering::SeqCst);
    until("the second look", || looks.count().0 == 2).await;
    tokio::time::sleep(QUIET).await;
    assert_eq!(looks.count(), (2, 2));
    world.sync_is_up();
    world.all_go(HERE, &words).await;
    world.nothing_is_on().await;
}

/// The owner was busy, and hears of both at once. Of an answer that came before the failure the message
/// would have to wait for the next one.
#[tokio::test(flavor = "multi_thread")]
async fn a_failure_is_heard_before_the_answer_that_came_after_it() {
    let mut world = World::all_is_well().await;
    let tries = world
        .nobody_hears_what_becomes_of("busy", Does::Busy, What::Fails)
        .await;
    world.stage.takes_all();
    world.outbox.tell(Input::Answered);
    world.goes_on();
    until("it went", || world.stage.asked(HERE).len() == tries + 1).await;
    world.nothing_is_on().await;
}

/// The SDK has turned the room off, and the rules believe it is on. The look sees that. As nobody knows
/// how often it has failed, the room waits as after many failures.
#[tokio::test(flavor = "multi_thread")]
async fn a_failure_that_nobody_heard_of_is_found_by_looking() {
    const PAUSES: &[Duration] = &[Duration::from_millis(10), Duration::from_secs(4)];
    let mut world = World::all_is_well_with(PAUSES).await;
    let tries = world
        .nobody_hears_what_becomes_of("busy", Does::Busy, What::Fails)
        .await;
    assert!(!world.stage.is_on(HERE), "the SDK did that");
    world.stage.takes_all();
    let many = numbered(MANY);
    world.writes_all(ELSEWHERE, &many).await;
    world.goes_on();
    world.all_go(ELSEWHERE, &many).await;
    world.outbox.tell(Input::Answered);
    tokio::time::sleep(QUIET).await;
    assert_eq!(world.stage.asked(HERE).len(), tries);
    until("it went", || world.stage.asked(HERE).len() == tries + 1).await;
    world.nothing_is_on().await;
}

/// The room is still on in the SDK, and nothing goes there. The look finds what was refused at the head
/// of the queue.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_that_nobody_heard_of_is_found_by_looking() {
    let mut world = World::all_is_well().await;
    world
        .nobody_hears_what_becomes_of("refused", Does::Refuses, What::Refused)
        .await;
    assert!(world.stage.is_on(HERE), "the SDK leaves it on");
    let many = numbered(MANY);
    world.writes_all(ELSEWHERE, &many).await;
    world.goes_on();
    world.all_go(ELSEWHERE, &many).await;
    world.nothing_is_on().await;
    world.stage.write(HERE, "behind it").await;
    world.only_these_go(HERE, &["on its way", "refused"]).await;
}

impl World {
    /// Two messages are written in [`HERE`]. The second has `word` in it, and the server `does` this
    /// with it while the owner stands still. It is up to the test to let it go on, and before that to
    /// bring so many other news that this one is lost. Says how often the server was asked to take something in the room.
    async fn nobody_hears_what_becomes_of(
        &mut self,
        word: &'static str,
        does: Does,
        ends: What,
    ) -> usize {
        let answers = self.stage.holds("on its way");
        self.stage.plan(word, does);
        self.stage.write(HERE, "on its way").await;
        self.stage.write(HERE, word).await;
        until("it is on its way", || self.stage.has_come("on its way")).await;
        // Whatever was told until now is about the writing.
        self.it_was_heard().await;
        self.stands_still().await;
        answers.add_permits(1);
        while self.stage.told(HERE).await.0 != ends {}
        self.stage.asked(HERE).len()
    }
}
