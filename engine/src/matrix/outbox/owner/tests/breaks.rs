//! What there is when the owner breaks down.

use super::*;
use crate::wakers::now;

/// So long that a test can look at it while it is broken.
const ONCE_A_SECOND: &[Duration] = &[Duration::from_secs(1); 3];
const ONCE: &[Duration] = &[Duration::from_secs(1)];
/// Longer than any test waits for something.
const MUCH_LATER: &[Duration] = &[Duration::from_secs(600)];
const NEVER: &[Duration] = &[];

impl World {
    async fn all_is_well_until_it_breaks(restarts: &'static [Duration]) -> Self {
        let mut world = Self::of(Stage::new().await, PATIENCE, PAUSES, restarts).await;
        world.begin();
        world.sync_is_up();
        world.it_knows_all().await;
        world
    }

    /// The owner panics with the next sync, and each time it begins, until this is so.
    async fn breaks_until(&self, shut: Shut) {
        self.panics.store(true, Ordering::SeqCst);
        self.outbox.tell(Input::Began);
        let is_broken = || self.outbox.why_shut() == Some(shut);
        until("it has broken down", is_broken).await;
        self.panics.store(false, Ordering::SeqCst);
    }

    /// A look is under way, and does not come to its end.
    async fn is_looked_at_for_long(&self) {
        let looks = &self.people.looks;
        looks.held.store(true, Ordering::SeqCst);
        self.stage.write(HERE, "hello").await;
        let is_under_way = || looks.under_way.load(Ordering::SeqCst) == 1;
        until("it is looked at", is_under_way).await;
    }

    /// How the gate was each time a look was given up.
    fn given_up(&self) -> Vec<Option<Shut>> {
        self.people.given_up.lock().unwrap().clone()
    }

    async fn is_there_again(&self) {
        until("it is there again", || self.outbox.why_shut().is_none()).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_panic_shuts_the_gate_and_what_waits_goes_later_and_once() {
    let mut world = World::all_is_well_until_it_breaks(ONCE_A_SECOND).await;
    let answers = world.stage.holds("on its way");
    world.stage.write(HERE, "on its way").await;
    until("it is on its way", || world.stage.has_come("on its way")).await;
    world.stage.write(HERE, "behind it").await;
    world.breaks_until(Shut::Broken).await;
    assert!(!world.stage.is_on(HERE));
    answers.add_permits(1);
    world.stage.write(THERE, "written meanwhile").await;
    world.only_these_go(HERE, &["on its way"]).await;
    assert!(world.stage.asked(THERE).is_empty());

    world.is_there_again().await;
    world.outbox.tell(Input::Answered);
    let all = ["on its way", "behind it"];
    world.stage.only_these_go(HERE, &all).await;
    let other = ["written meanwhile"];
    world.stage.only_these_go(THERE, &other).await;
    world.nothing_is_on().await;
    assert!(world.notices().is_empty());
}

/// Paused before it broke down, or while it was broken.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_that_begins_anew_knows_of_the_pause() {
    for before in [true, false] {
        let world = World::all_is_well_until_it_breaks(ONCE_A_SECOND).await;
        if before {
            world.keeper.pause();
            world.it_was_heard().await;
        }
        world.breaks_until(Shut::Broken).await;
        if !before {
            world.keeper.pause();
        }
        let is_paused = || world.outbox.why_shut() == Some(Shut::Paused);
        until("it is there again", is_paused).await;
        world.stage.write(HERE, "hello").await;
        world.outbox.tell(Input::Answered);
        world.only_these_go(HERE, &[]).await;
        world.keeper.resume();
        world.it_was_heard().await;
        // The answer that came in the pause does not count.
        world.only_these_go(HERE, &[]).await;
        world.outbox.tell(Input::Answered);
        world.stage.only_these_go(HERE, &["hello"]).await;
        world.nothing_is_on().await;
    }
}

/// Whoever was asked for the members by a number does nothing when the same number comes again.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_that_begins_anew_asks_by_numbers_that_nobody_has_heard() {
    let world = World::all_is_well_until_it_breaks(ONCE_A_SECOND).await;
    let mut before = world.outage();
    for words in ["the first", "the second", "the third"] {
        world.stage.write(HERE, words).await;
        until("it went", || world.stage.has_come(words)).await;
        world.breaks_until(Shut::Broken).await;
        world.is_there_again().await;
        world.sync_is_up();
        let is_later = || world.outage() > before;
        until("it counts on", is_later).await;
        world.it_knows_all().await;
        before = world.outage();
    }
    let members = world.people.members.lock().unwrap().clone();
    assert_eq!(members.len(), 3, "each owner asks for itself");
    assert!(members.is_sorted_by(|one, next| one.number < next.number));
}

/// What goes out past the queues asks the gate, and then what is known of the session. Once the gate is
/// open again, that must not be what the owner knew that broke down.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_that_begins_anew_says_what_it_knows_before_anybody_is_let_through() {
    let world = World::all_is_well_until_it_breaks(ONCE_A_SECOND).await;
    let before = world.outage();
    let (session, outbox) = (world.outbox.session(), world.outbox.clone());
    let (tells, is_looked_at) = tokio::sync::oneshot::channel();
    let looks = tokio::task::spawn_blocking(move || {
        // As long as somebody looks at it, nothing new can be said of the session.
        let seen = session.borrow();
        tells.send(()).unwrap();
        let since = Instant::now();
        while outbox.why_shut().is_none() && since.elapsed() < LONG {
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(ONCE_A_SECOND[0] + QUIET);
        let how = outbox.why_shut();
        drop(seen);
        how
    });
    is_looked_at.await.unwrap();
    world.breaks_until(Shut::Broken).await;
    assert_eq!(looks.await.unwrap(), Some(Shut::Broken));
    world.is_there_again().await;
    assert!(world.outage() > before);
}

/// To give up what is being looked up takes a moment, and nothing is to go in it.
#[tokio::test(flavor = "multi_thread")]
async fn the_gate_is_shut_before_the_looks_are_given_up() {
    for _ in 0..20 {
        let world = World::all_is_well_until_it_breaks(ONCE).await;
        world.is_looked_at_for_long().await;
        world.breaks_until(Shut::Broken).await;
        until("the look is given up", || !world.given_up().is_empty()).await;
        assert_eq!(world.given_up(), [Some(Shut::Broken)]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_that_worked_for_a_while_has_all_its_tries_again() {
    let world = World::all_is_well_until_it_breaks(ONCE).await;
    for _ in 0..2 {
        world.breaks_until(Shut::Broken).await;
        world.is_there_again().await;
        // (It reads the clock as it begins.)
        world.it_was_heard().await;
        world.time_goes_on(TASK_STEADY_RESET, TASK_STEADY_RESET);
    }
    world.breaks_until(Shut::Broken).await;
    world.is_there_again().await;
    world.breaks_until(Shut::BrokenForGood).await;
}

/// It has five tries after the first time.
#[tokio::test(flavor = "multi_thread")]
async fn after_the_last_try_the_gate_stays_shut_and_the_user_is_told_once() {
    assert_eq!(Manner::new(PATIENCE, PAUSES).restarts.len(), 5);
    assert_eq!(RESTARTS.len(), 5);
    let mut world = World::all_is_well_until_it_breaks(RESTARTS).await;
    let before = world.listens.load(Ordering::SeqCst);
    world.breaks_until(Shut::BrokenForGood).await;
    assert_eq!(world.listens.load(Ordering::SeqCst) - before, 6);
    world.stage.write(HERE, "hello").await;
    world.outbox.tell(Input::Answered);
    world.keeper.pause();
    world.keeper.resume();
    world.only_these_go(HERE, &[]).await;
    assert_eq!(world.outbox.why_shut(), Some(Shut::BrokenForGood));
    assert_eq!(world.stage.stored(HERE).await, 1, "it is kept");
    assert_eq!(world.notices(), [NOTHING_GOES]);
    world.keeper.end().await;
    assert_eq!(world.outbox.why_shut(), Some(Shut::Over));
    assert!(world.notices().is_empty());
}

/// Whatever became of its task: the next one who has something to tell finds out.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_that_is_gone_without_a_word_is_noticed() {
    let mut world = World::all_is_well_until_it_breaks(RESTARTS).await;
    world.keeper.loses_its_owner().await;
    assert!(world.notices().is_empty());
    world.outbox.tell(Input::Answered);
    world.outbox.tell(Input::Answered);
    assert_eq!(world.outbox.why_shut(), Some(Shut::BrokenForGood));
    assert_eq!(world.notices(), [NOTHING_GOES]);
}

/// Whoever ends the session gives the owner a second, and says in the log if that was not enough. An
/// owner that is broken needs none of it.
#[tokio::test(flavor = "multi_thread")]
async fn while_it_is_broken_the_session_ends_at_once() {
    let mut world = World::all_is_well_until_it_breaks(ONCE_A_SECOND).await;
    world.breaks_until(Shut::Broken).await;
    let begins = Instant::now();
    world.keeper.end().await;
    assert!(begins.elapsed() < Duration::from_millis(500));
    // It would be there again by then.
    tokio::time::sleep(ONCE_A_SECOND[0] + QUIET).await;
    assert_eq!(world.outbox.why_shut(), Some(Shut::Over));
    assert!(world.notices().is_empty());
}

/// The end is told while the owner is in the middle of the turn before the one that breaks it.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_that_breaks_down_as_the_session_ends_does_not_hold_it_up() {
    let mut world = World::all_is_well_until_it_breaks(ONCE_A_SECOND).await;
    world.stands_still().await;
    world.panics.store(true, Ordering::SeqCst);
    world.outbox.tell(Input::Began);
    let begins = Instant::now();
    let (keeper, clocks) = (&mut world.keeper, &world.clocks);
    futures::join!(keeper.end(), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        clocks.holds.store(false, Ordering::SeqCst);
    });
    assert!(begins.elapsed() < Duration::from_millis(500));
    assert_eq!(world.outbox.why_shut(), Some(Shut::Over));
    assert!(world.notices().is_empty());
}

/// Also when the owner has just broken down, and its looks are being given up.
#[tokio::test(flavor = "multi_thread")]
async fn the_session_ends_only_when_nobody_has_the_store_any_more() {
    let mut world = World::all_is_well_until_it_breaks(ONCE_A_SECOND).await;
    world
        .people
        .looks
        .lets_go_slowly
        .store(true, Ordering::SeqCst);
    world.is_looked_at_for_long().await;
    world.breaks_until(Shut::Broken).await;
    assert!(world.given_up().is_empty(), "the look is still there");
    world.keeper.end().await;
    assert_eq!(world.given_up(), [Some(Shut::Over)]);
}

#[test]
fn the_clock_alone_wakes_the_owner_only_so_often() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut pace = Pace::new(start);
    let last = u64::from(ROW);
    for n in 1..last {
        pace.turns(at(n), true);
        assert_eq!(pace.slows(Some(at(n + 1))), Some(at(n + 1)), "turn {n}");
    }
    pace.turns(at(last), true);
    assert_eq!(pace.slows(Some(at(last + 1))), Some(at(last + 50)));
    assert_eq!(pace.slows(Some(at(last + 700))), Some(at(last + 700)));
    assert_eq!(pace.slows(None), None);
    // It stays slow while that goes on, and is as before once something is heard.
    pace.turns(at(last + 50), true);
    assert_eq!(pace.slows(Some(at(last + 51))), Some(at(last + 100)));
    pace.turns(at(last + 51), false);
    assert_eq!(pace.slows(Some(at(last + 52))), Some(at(last + 52)));
}

/// Nobody is to go by what it knew before then.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_has_the_owner_catch_up_hears_of_it_when_it_breaks_down_over_that() {
    const AT_ONCE: &[Duration] = &[Duration::from_millis(1); 50];
    let world = World::all_is_well_until_it_breaks(AT_ONCE).await;
    // (It may hear of something else first and break down over that. Then the next one answers.)
    for _ in AT_ONCE {
        world.clocks.breaks.store(true, Ordering::SeqCst);
        if !world.outbox.catches_up().await {
            assert!(world.outbox.catches_up().await, "the next one is there");
            return;
        }
    }
    panic!("it did not break down over that");
}

/// What was told before is known by then, and nobody waits for an owner that does not come back.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_has_the_owner_catch_up_waits_for_the_next_one_but_not_for_none() {
    let mut world = World::all_is_well_until_it_breaks(ONCE_A_SECOND).await;
    let before = world.outage();
    world.stands_still().await;
    world.outbox.tell(Input::NoAnswer);
    let outbox = world.outbox.clone();
    let mut catches_up = Box::pin(outbox.catches_up());
    let waited = tokio::time::timeout(QUIET, catches_up.as_mut()).await;
    assert!(waited.is_err(), "it has not come to it yet");
    assert_eq!(world.outage(), before);
    world.goes_on();
    assert!(catches_up.await);
    assert_eq!(world.outage(), before + 1);

    world.breaks_until(Shut::Broken).await;
    let mut catches_up = Box::pin(outbox.catches_up());
    let answer = now(catches_up.as_mut()).await;
    assert!(answer.is_none(), "there is none at the moment");
    assert!(catches_up.await);
    assert_eq!(outbox.why_shut(), None, "the next one has answered");

    world.keeper.loses_its_owner().await;
    assert!(!outbox.catches_up().await);
    assert_eq!(outbox.why_shut(), Some(Shut::BrokenForGood));
}

/// Nobody knows any more why something waits: neither until there is another owner that has looked, nor
/// after the last one.
#[tokio::test(flavor = "multi_thread")]
async fn no_reason_is_told_of_what_waits_while_there_is_no_owner() {
    for (restarts, shut) in [(MUCH_LATER, Shut::Broken), (NEVER, Shut::BrokenForGood)] {
        let world = World::all_is_well_until_it_breaks(restarts).await;
        let mut here = world.outbox.reason_in(HERE.try_into().unwrap());
        let mut everywhere = world.outbox.all_reasons();
        world.stage.plan("bad", Does::Refuses);
        world.stage.write(HERE, "bad").await;
        let is_told = async {
            while here.now().is_none() || everywhere.now().is_empty() {
                here.changed().await;
            }
        };
        let is_told = tokio::time::timeout(LONG, is_told).await;
        is_told.expect("no reason is told");
        world.breaks_until(shut).await;
        let is_over = async {
            while here.now().is_some() {
                here.changed().await;
            }
        };
        let is_over = tokio::time::timeout(LONG, is_over).await;
        is_over.expect("the reason is told still");
        assert!(everywhere.now().is_empty());
        assert_eq!(world.outbox.why_shut(), Some(shut));
    }
}
