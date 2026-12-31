//! Somebody comes back to the app, where something has failed a moment before. This is told as the
//! session loop does it.

use super::*;
use crate::matrix::outbox::SyncSeen;
use crate::matrix::sync_start_stop::SyncStarted;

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

/// What the session loop comes to, one after the other.
#[derive(Clone, Copy, Debug)]
enum Sees {
    /// A sync is started. (By a task of its own, so the loop may see the end of the one before later.)
    Begins,
    /// An answer, and whether the state says by then that a sync runs.
    Answer {
        runs: bool,
    },
    Runs,
    Ends,
}

impl World {
    /// The loop stops the sync, and then sees this.
    async fn restarts_and(&self, seen: &[Sees]) -> SyncSeen {
        let started = SyncStarted::telling(self.outbox.clone());
        let mut sync = SyncSeen::new(self.outbox.clone(), started.clone());
        started.begins();
        self.outbox.tell(Input::Restarts);
        for what in seen {
            match what {
                Sees::Begins => started.begins(),
                Sees::Answer { runs } => sync.has_answered(*runs),
                Sees::Runs => sync.runs(),
                Sees::Ends => sync.has_ended(),
            }
        }
        self.it_was_heard().await;
        sync
    }
}

/// The state may say only after the first answer that the sync runs, and the next answer may be half a
/// minute away. But what came before the sync began was of another one.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_from_before_the_sync_was_said_to_run_counts_then_if_it_is_of_that_sync() {
    use Sees::{Answer, Begins, Ends, Runs};

    let early = Answer { runs: false };
    for (seen, is_back) in [
        (&[Begins, early, Runs][..], true),
        (&[Begins, Runs], false),
        (&[Begins, Runs, Answer { runs: true }], true),
        // While the sync before is being stopped.
        (&[early, Begins, Runs], false),
        (&[early, Ends, Begins, Runs], false),
        (&[Ends, early, Begins, Runs], false),
        (&[early, Begins, Ends, Runs], false),
        (&[early, Begins, early, Runs], true),
        // Its end is seen only when the next one has answered.
        (&[Begins, early, Ends, Runs], true),
        (&[Begins, Ends, early, Runs], true),
        // It fails before it was seen to run, and the next one has not answered yet.
        (&[Begins, early, Ends, Begins, Runs], false),
    ] {
        let world = World::all_is_well().await;
        let _sync = world.restarts_and(seen).await;
        let session = world.outbox.session();
        assert_eq!(!session.borrow().is_blind(), is_back, "{seen:?}");
        world.stage.write(HERE, "hello").await;
        let goes: &[&str] = if is_back { &["hello"] } else { &[] };
        world.stage.only_these_go(HERE, goes).await;
        world.nothing_is_on().await;
    }
}

/// That the sync runs is seen once more, or the next answer comes at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_word_of_the_same_answer_changes_nothing() {
    let world = World::all_is_well().await;
    let early = Sees::Answer { runs: false };
    let seen = [Sees::Begins, early, Sees::Runs];
    let mut sync = world.restarts_and(&seen).await;
    let before = (world.outage(), world.asked());
    sync.runs();
    sync.has_answered(true);
    world.it_was_heard().await;
    assert_eq!((world.outage(), world.asked()), before);
}

/// Nobody can tell of which sync it was, so the sync counts as being back. The room list is asked anew
/// when a sync begins, and says that it is out of date until that one has answered.
#[tokio::test(flavor = "multi_thread")]
async fn after_an_answer_of_the_sync_before_that_came_too_late_the_room_list_holds_what_waits() {
    let world = World::all_is_well().await;
    world.list.send_replace(false);
    let seen = [Sees::Begins, Sees::Runs, Sees::Answer { runs: true }];
    let _sync = world.restarts_and(&seen).await;
    world.stage.write(HERE, "hello").await;
    world.only_these_go(HERE, &[]).await;
    assert!(world.outbox.session().borrow().is_blind());
    world.list.send_replace(true);
    world.stage.only_these_go(HERE, &["hello"]).await;
    world.nothing_is_on().await;
}

/// Nothing goes from then on. The loop may see the end of one when the next has begun already, and the
/// first answer of that counts all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_that_has_ended_is_an_outage_until_the_next_one_answers() {
    let world = World::all_is_well().await;
    let started = SyncStarted::telling(world.outbox.clone());
    let mut sync = SyncSeen::new(world.outbox.clone(), started.clone());
    sync.has_ended();
    world.it_was_heard().await;
    world.stage.write(HERE, "hello").await;
    world.only_these_go(HERE, &[]).await;
    started.begins();
    sync.has_ended();
    sync.has_answered(true);
    world.stage.only_these_go(HERE, &["hello"]).await;
    world.nothing_is_on().await;
}
