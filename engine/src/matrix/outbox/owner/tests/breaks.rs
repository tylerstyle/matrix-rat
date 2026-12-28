//! What there is when the owner breaks down.

use super::*;

/// So long that a test can look at it while it is broken.
const ONCE_A_SECOND: &[Duration] = &[Duration::from_secs(1); 3];

impl World {
    async fn all_is_well_until_it_breaks(restarts: &'static [Duration]) -> Self {
        let mut world = Self::of(Stage::new().await, PATIENCE, PAUSES, restarts).await;
        world.begin();
        world.sync_is_up();
        world.it_knows_all().await;
        world
    }

    /// Whatever the owner does next, it panics.
    async fn breaks_until(&self, shut: Shut) {
        self.clocks.panics.store(true, Ordering::SeqCst);
        self.outbox.tell(Input::Answered);
        until("it has broken down", || {
            self.outbox.why_shut() == Some(shut)
        })
        .await;
        self.clocks.panics.store(false, Ordering::SeqCst);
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

    until("it is there again", || world.outbox.why_shut().is_none()).await;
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
        world.outbox.tell(Input::Answered);
        world.stage.only_these_go(HERE, &["hello"]).await;
        world.nothing_is_on().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn after_the_last_try_the_gate_stays_shut_and_the_user_is_told_once() {
    let mut world = World::all_is_well_until_it_breaks(RESTARTS).await;
    world.breaks_until(Shut::BrokenForGood).await;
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

#[tokio::test(flavor = "multi_thread")]
async fn while_it_is_broken_the_session_can_end() {
    let mut world = World::all_is_well_until_it_breaks(ONCE_A_SECOND).await;
    world.breaks_until(Shut::Broken).await;
    world.keeper.end().await;
    // It would be there again by then.
    tokio::time::sleep(ONCE_A_SECOND[0] + QUIET).await;
    assert_eq!(world.outbox.why_shut(), Some(Shut::Over));
    assert!(world.notices().is_empty());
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
