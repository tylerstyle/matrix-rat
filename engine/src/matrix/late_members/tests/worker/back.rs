//! Somebody comes back to the app, where a message has failed a moment before.

use super::*;

/// No test waits for this one.
static PAUSE: [Duration; 1] = [Duration::from_secs(600)];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Back {
    /// The app was paused.
    Resumed,
    /// It was not, but the sync had failed.
    ResumedWhileItFails,
    /// The sync had failed, and was to be tried again after a while.
    WhileItFails,
    /// The network was gone, and the sync goes on as if nothing had been.
    WhileItRuns,
}

impl Stage {
    /// Bob is in the room, and has his devices asked for only after an outage.
    async fn with_bob(&self) -> (MatrixHandle, MatrixEventRx) {
        self.turns.came.store(true, Ordering::SeqCst);
        self.turns.late_lists.store(true, Ordering::SeqCst);
        let app = app_that_pauses(&self.root, Duration::from_secs(600), &PAUSE);
        let (handle, events) = self.opens_the_room(app).await;
        self.writes_until_nobody_is_asked_for(&handle).await;
        (handle, events)
    }

    /// The sync answers once more. (There are two, that of the rooms and that of the keys, and an
    /// answer may be on its way already.)
    async fn the_sync_answers(&self) {
        let syncs = || {
            let asked = self.server.requests();
            let syncs = |request: &&fake::Request| request.path.ends_with("/sync");
            asked.iter().filter(syncs).count()
        };
        let before = syncs();
        self.until("the answers", || syncs() > before + 4).await;
    }

    async fn goes_away_and_comes(
        &self,
        back: Back,
        handle: &MatrixHandle,
        events: &mut MatrixEventRx,
    ) {
        match back {
            Back::Resumed => {
                handle.send(MatrixCmd::PauseSync);
                tokio::time::sleep(Duration::from_millis(500)).await;
                handle.send(MatrixCmd::ResumeSync);
            }
            Back::ResumedWhileItFails | Back::WhileItFails => {
                self.turns.down.store(true, Ordering::SeqCst);
                while events.try_recv().is_ok() {}
                wait_for(events, "the failure", |e| {
                    matches!(e, MatrixEvent::SyncTrouble(_))
                })
                .await;
                self.turns.down.store(false, Ordering::SeqCst);
                handle.send(match back {
                    Back::ResumedWhileItFails => MatrixCmd::ResumeSync,
                    Back::Resumed | Back::WhileItFails | Back::WhileItRuns => MatrixCmd::NudgeSync,
                });
            }
            Back::WhileItRuns => {
                handle.send(MatrixCmd::NetworkGone);
                handle.send(MatrixCmd::NudgeSync);
            }
        }
    }
}

const WAYS: [Back; 4] = [
    Back::Resumed,
    Back::ResumedWhileItFails,
    Back::WhileItFails,
    Back::WhileItRuns,
];

/// The sync has answered since the failure, so that is one of the room, with a pause of its own. Who
/// comes back does not wait for the rest of it, but bob's devices and the list of the members are asked
/// for first, as after any outage.
#[tokio::test(flavor = "multi_thread")]
async fn what_failed_just_before_goes_when_somebody_comes_back() {
    let runs = WAYS.map(async |back| {
        let stage = Stage::new(&format!("back-{back:?}"), Tells::ByTheCountAlone).await;
        let (handle, mut events) = stage.with_bob().await;
        stage.write_in_vain(&handle).await;
        stage.the_sync_answers().await;
        stage.turns.refuses.store(false, Ordering::SeqCst);
        let from = stage.server.requests().len();
        stage.goes_away_and_comes(back, &handle, &mut events).await;
        stage.lists_before_the_message(from).await;
        let asked = stage.server.requests();
        let message = from + asked[from..].iter().position(is_message).unwrap();
        assert!(
            asked[from..message].iter().any(is_for_bobs_devices),
            "{back:?}"
        );
        stop(handle, events).await;
    });
    join_all(runs).await;
}

/// Somebody comes back, and more than once, just as the sync is started anew after a failure. It is not
/// started once more then, and its answers count: whoever writes now does not wait for another sync.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_comes_back_while_the_sync_begins_holds_no_message_up() {
    let runs = (0..8).map(async |n| {
        let stage = Stage::new(&format!("begins-{n}"), Tells::ByTheCountAlone).await;
        let (handle, mut events) = stage.with_bob().await;
        stage.turns.down.store(true, Ordering::SeqCst);
        while events.try_recv().is_ok() {}
        wait_for(&mut events, "the failure", |e| {
            matches!(e, MatrixEvent::SyncTrouble(_))
        })
        .await;
        stage.turns.down.store(false, Ordering::SeqCst);
        for _ in 0..50 {
            handle.send(MatrixCmd::NudgeSync);
            handle.send(MatrixCmd::ResumeSync);
        }
        let from = stage.server.requests().len();
        write(&handle);
        stage.lists_before_the_message(from).await;
        stop(handle, events).await;
    });
    join_all(runs).await;
}

/// Nothing waited meanwhile. Bob may have a new device all the same, and the server need not say so at
/// once: his devices are asked for with the first message after each return, and not with the next.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_message_after_each_return_has_the_devices_asked_for() {
    let runs = WAYS.map(async |back| {
        let stage = Stage::new(&format!("first-{back:?}"), Tells::ByTheCountAlone).await;
        let (handle, mut events) = stage.with_bob().await;
        for _ in 0..2 {
            stage.goes_away_and_comes(back, &handle, &mut events).await;
            for is_first in [true, false] {
                let from = stage.server.requests().len();
                write(&handle);
                stage.lists_before_the_message(from).await;
                let asked = stage.server.requests();
                let message = from + asked[from..].iter().position(is_message).unwrap();
                let is_asked_for = asked[from..message].iter().any(is_for_bobs_devices);
                assert_eq!(is_asked_for, is_first, "{back:?}");
            }
        }
        stop(handle, events).await;
    });
    join_all(runs).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_was_refused_is_not_tried_again_when_somebody_comes_back() {
    let runs = WAYS.map(async |back| {
        let stage = Stage::new(&format!("refused-{back:?}"), Tells::ByTheCountAlone).await;
        let (handle, mut events) = stage.with_bob().await;
        let from = stage.server.requests().len();
        stage.turns.forbids.store(true, Ordering::SeqCst);
        write(&handle);
        stage.lists_before_the_message(from).await;
        stage.turns.forbids.store(false, Ordering::SeqCst);
        stage.the_sync_answers().await;
        let tries = || {
            let asked = stage.server.requests();
            asked[from..]
                .iter()
                .filter(|request| is_message(request))
                .count()
        };
        assert_eq!(tries(), 1);
        stage.goes_away_and_comes(back, &handle, &mut events).await;
        stage.the_sync_answers().await;
        // As long as what failed takes to go.
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(tries(), 1, "{back:?}");
        stop(handle, events).await;
    });
    join_all(runs).await;
}
