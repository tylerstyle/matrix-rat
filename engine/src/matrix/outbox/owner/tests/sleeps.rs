//! A computer that slept, and what looks like one.

use super::*;

const A_MINUTE: Duration = Duration::from_secs(60);

impl World {
    /// The session loop has a timer that comes in `wait`. Says when that is.
    fn the_loop_waits(&self, wait: Duration) -> Option<Instant> {
        let now = Instant::now() + *self.clocks.measured.lock().unwrap();
        self.keeper.wakes_at(Some(now + wait));
        Some(now + wait)
    }

    /// Two messages: they wait for an answer of the sync, and then go. Says how many outages that
    /// were for the owner.
    async fn two_messages_wait_for_an_answer(&self) -> u64 {
        let before = self.outage();
        let words = ["one", "two"];
        for words in words {
            self.stage.write(HERE, words).await;
        }
        self.only_these_go(HERE, &[]).await;
        self.outbox.tell(Input::Answered);
        self.stage.only_these_go(HERE, &words).await;
        self.nothing_is_on().await;
        self.outage() - before
    }
}

/// One sleep is two of them: from then on nothing is known, and then the sync answers again.
const ONE_SLEEP: u64 = 2;

/// On Linux: the clock that measures stood still.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_right_after_a_sleep_waits_for_an_answer_and_for_devices() {
    let world = World::all_is_well().await;
    world.stage.write(THERE, "before it").await;
    world.stage.only_these_go(THERE, &["before it"]).await;
    let asked = world.asked();
    world.time_goes_on(Duration::ZERO, A_MINUTE);
    let outages = world.two_messages_wait_for_an_answer().await;
    assert_eq!(outages, ONE_SLEEP);
    assert_eq!(world.asked(), (asked.0 + 1, asked.1 + 1));
}

/// Whoever sends past the queues asks what is known of the session, and that alone wakes nobody.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_has_the_owner_catch_up_sees_a_sleep_that_nobody_told_of() {
    let world = World::all_is_well().await;
    let before = world.outage();
    assert!(world.outbox.catches_up().await);
    assert_eq!(world.outage(), before, "nothing has happened");
    world.time_goes_on(Duration::ZERO, A_MINUTE);
    assert_eq!(world.outage(), before, "nobody could know of it yet");
    assert!(world.outbox.catches_up().await);
    assert_eq!(world.outage(), before + 1);
    assert!(world.outbox.catches_up().await);
    assert_eq!(world.outage(), before + 1, "it is one sleep");
}

/// Then the sync is there again, and nobody has to wait for the next answer.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_is_the_first_thing_after_a_sleep_ends_it() {
    let world = World::all_is_well().await;
    let before = world.outage();
    world.time_goes_on(Duration::ZERO, A_MINUTE);
    world.outbox.tell(Input::Answered);
    world.stage.write(HERE, "hello").await;
    world.stage.only_these_go(HERE, &["hello"]).await;
    world.nothing_is_on().await;
    assert_eq!(world.outage(), before + ONE_SLEEP);
}

/// Elsewhere both clocks go on, and the loop's timer is overdue. The loop has not seen that yet, also
/// not when the second message comes: it is one sleep.
#[tokio::test(flavor = "multi_thread")]
async fn an_overdue_timer_of_the_session_loop_is_a_sleep_and_only_one() {
    let world = World::all_is_well().await;
    world.the_loop_waits(Duration::from_secs(40));
    world.time_goes_on(A_MINUTE, A_MINUTE);
    let outages = world.two_messages_wait_for_an_answer().await;
    assert_eq!(outages, ONE_SLEEP);
    // The next timer, and the next sleep.
    world.the_loop_waits(Duration::from_secs(40));
    world.time_goes_on(A_MINUTE, A_MINUTE);
    let before = world.outage();
    world.it_was_heard().await;
    assert_eq!(world.outage(), before + 1);
}

/// Nothing has happened since then but that the loop's own timers come, one after the other. It has
/// set the next one by the time that the owner hears of it.
#[tokio::test(flavor = "multi_thread")]
async fn the_session_loop_tells_of_a_timer_that_came_too_late_and_that_is_one_sleep() {
    let world = World::all_is_well().await;
    let before = world.outage();
    let timers = [40, 41, 50].map(|wait| world.the_loop_waits(Duration::from_secs(wait)));
    world.keeper.wakes_at(None);
    let come = || timers.iter().for_each(|due| world.keeper.timer_comes(*due));
    come();
    world.it_was_heard().await;
    assert_eq!(world.outage(), before, "they are in time");
    world.time_goes_on(A_MINUTE, A_MINUTE);
    world.it_was_heard().await;
    assert_eq!(world.outage(), before, "nobody could know of it yet");
    come();
    world.it_was_heard().await;
    assert_eq!(world.outage(), before + 1);
}

/// The loop has no timer while the app is paused. That it goes on is an outage by itself, and not one
/// more because of the time. Nor does a timer count that was due before that.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_pause_is_no_sleep() {
    let mut outages = Vec::new();
    for how_long in [Duration::ZERO, A_MINUTE] {
        let world = World::all_is_well().await;
        let before = world.outage();
        let due = world.the_loop_waits(Duration::from_secs(40));
        world.keeper.pause();
        world.time_goes_on(how_long, how_long);
        world.keeper.resume();
        world.keeper.wakes_at(due);
        world.keeper.timer_comes(due);
        world.it_was_heard().await;
        world.two_messages_wait_for_an_answer().await;
        outages.push(world.outage() - before);
    }
    assert_eq!(outages, [2, 2]);
}

/// The loop takes its timer back while the fence is up, but it may not have come to that.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_time_behind_the_fence_is_no_sleep() {
    let world = World::all_is_well().await;
    let before = world.outage();
    world.the_loop_waits(Duration::from_secs(40));
    world.fence.send_replace(true);
    world.it_was_heard().await;
    world.time_goes_on(A_MINUTE, A_MINUTE);
    world.it_was_heard().await;
    world.fence.send_replace(false);
    world.it_was_heard().await;
    assert_eq!(world.outage(), before);
    // It goes on from here.
    world.the_loop_waits(Duration::from_secs(40));
    world.time_goes_on(A_MINUTE, A_MINUTE);
    world.it_was_heard().await;
    assert_eq!(world.outage(), before + 1);
}

#[test]
fn what_counts_as_a_sleep() {
    let (at, wall) = (Instant::now(), SystemTime::now());
    let s = Duration::from_secs;
    // How far the two clocks went, in seconds, and in how many the loop's timer was due.
    for (measured, on_the_wall, timer, slept) in [
        (30, 30, None, false),
        (30, 35, None, false),
        (30, 36, None, true),
        // Somebody set the clock back.
        (30, 0, None, false),
        // The loop is a little late, as it may be when there is much to do.
        (30, 30, Some(27), false),
        (30, 30, Some(26), true),
        (30, 30, Some(31), false),
    ] {
        let mut nap = Nap::new(at, wall);
        let timer = timer.map(|due| at + s(due));
        let is_over = nap.is_over(at + s(measured), wall + s(on_the_wall), timer);
        assert_eq!(is_over, slept, "{measured} {on_the_wall} {timer:?}");
        // By the next turn that is known, also while the loop has not set a new timer.
        let (now, wall) = (at + s(measured + 1), wall + s(on_the_wall + 1));
        assert!(!nap.is_over(now, wall, timer.filter(|_| slept)));
    }
}
