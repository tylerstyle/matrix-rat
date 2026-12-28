//! Somebody comes back to the app, where something has failed a moment before. This is told as the
//! session loop does it.

use super::*;
use crate::matrix::{sync_has_ended, sync_runs};

const LONG_PAUSES: &[Duration] = &[Duration::from_secs(600)];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Back {
    /// From a pause of the app.
    Resumed,
    /// To an app whose sync is started anew.
    Nudged,
}

impl World {
    async fn goes_away(&self, back: Back) {
        if back == Back::Resumed {
            self.keeper.pause();
        }
        self.it_was_heard().await;
        self.list.send_replace(false);
    }

    fn is_back(&self, back: Back) {
        match back {
            Back::Resumed => self.keeper.resume(),
            Back::Nudged => self.outbox.tell(Input::Restarts),
        }
        self.outbox.try_all();
        self.outbox.tell(Input::Restarts);
        self.outbox.tell(Input::Began);
    }

    /// What is written in [`HERE`] now fails. Says how often the server was asked for it.
    async fn fails(&self, words: &'static str) -> usize {
        self.stage.plan(words, Does::Busy);
        self.stage.write(HERE, words).await;
        let failed = || self.stage.has_come(words) && !self.stage.is_on(HERE);
        until("it failed", failed).await;
        tokio::time::sleep(QUIET).await;
        self.stage.asked(HERE).len()
    }
}

/// The sync has answered since the failure, so for the rules that is one of the room by itself, with a
/// pause that has nothing to do with the sync. Who comes back does not wait for the rest of it, but
/// for all that is waited for after an outage.
#[tokio::test(flavor = "multi_thread")]
async fn what_failed_before_waits_only_for_the_sync_and_the_people_once_somebody_is_back() {
    for back in [Back::Resumed, Back::Nudged] {
        let mut world = World::new(PATIENCE, LONG_PAUSES).await;
        let answers = Arc::new(Semaphore::new(1));
        world.people.answers = Some(answers.clone());
        world.begin();
        world.sync_is_up();
        world.it_knows_all().await;
        let tries = world.fails("busy").await;
        world.stage.takes_all();
        world.outbox.tell(Input::Answered);
        world.goes_away(back).await;
        let asked = world.asked();

        world.is_back(back);
        tokio::time::sleep(QUIET).await;
        assert_eq!(world.asked(), asked, "{back:?}: no sync has answered yet");
        world.outbox.tell(Input::Answered);
        world.list.send_replace(true);
        let are_asked_for = || world.asked() == (asked.0 + 1, asked.1 + 1);
        until("its people are asked for", are_asked_for).await;
        tokio::time::sleep(QUIET).await;
        assert_eq!(world.stage.asked(HERE).len(), tries, "{back:?}");
        answers.add_permits(1);
        until("it went", || world.stage.asked(HERE).len() == tries + 1).await;
        world.nothing_is_on().await;
    }
}

/// Neither if it was refused at once, nor if it had failed before.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_server_refused_is_not_tried_again_when_somebody_is_back() {
    for back in [Back::Resumed, Back::Nudged] {
        for failed_before in [false, true] {
            let world = World::all_is_well().await;
            let mut tries = 0;
            if failed_before {
                tries = world.fails("no").await;
            }
            world.stage.plan("no", Does::Refuses);
            if failed_before {
                tokio::time::sleep(PAUSES[0]).await;
                world.outbox.tell(Input::Answered);
            } else {
                world.stage.write(HERE, "no").await;
            }
            until("it is refused", || {
                world.stage.asked(HERE).len() == tries + 1
            })
            .await;
            world.nothing_is_on().await;
            world.goes_away(back).await;

            world.is_back(back);
            world.outbox.tell(Input::Answered);
            world.list.send_replace(true);
            world.it_was_heard().await;
            // Something else goes meanwhile.
            world.stage.write(THERE, "hello").await;
            world.stage.only_these_go(THERE, &["hello"]).await;
            assert_eq!(world.stage.asked(HERE).len(), tries + 1, "{back:?}");
            world.nothing_is_on().await;
        }
    }
}

/// The session loop takes an answer for one of a sync only once the state of that says it runs. The
/// next answer may be half a minute away.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_was_there_before_the_sync_was_said_to_run_counts_then() {
    let mut world = World::new(PATIENCE, PAUSES).await;
    world.begin();
    world.stage.write(HERE, "hello").await;
    let mut retry = sync_retry::Retry::default();
    retry.started();
    world.outbox.tell(Input::Restarts);
    world.outbox.tell(Input::Began);
    world.list.send_replace(true);
    sync_runs(&mut retry, &world.outbox);
    world.only_these_go(HERE, &[]).await;
    retry.answered(Instant::now());
    sync_runs(&mut retry, &world.outbox);
    world.stage.only_these_go(HERE, &["hello"]).await;
    world.nothing_is_on().await;
    // The loop may have told of the same answer already.
    let before = (world.outage(), world.asked());
    sync_runs(&mut retry, &world.outbox);
    world.it_was_heard().await;
    assert_eq!((world.outage(), world.asked()), before);
}

/// Nothing goes from then on. The loop may see the end of one when the next has begun already, and the
/// first answer of that counts all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_that_has_ended_is_an_outage_until_the_next_one_answers() {
    let world = World::all_is_well().await;
    sync_has_ended(&world.outbox);
    world.it_was_heard().await;
    world.stage.write(HERE, "hello").await;
    world.only_these_go(HERE, &[]).await;
    world.outbox.tell(Input::Restarts);
    world.outbox.tell(Input::Began);
    sync_has_ended(&world.outbox);
    world.outbox.tell(Input::Answered);
    world.stage.only_these_go(HERE, &["hello"]).await;
    world.nothing_is_on().await;
}
