//! For the tests of whoever has to do with the [`Outbox`]: a session in the hands of the test, and an
//! owner at work.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::stream::{self, StreamExt as _};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::sync::watch;

use super::Input;
use super::gate::Gate;
use super::handle::{Keeper, Manner, Outbox, Shared};
use super::looks::People;
use super::owner::{Told, tell_of_the_session};
use super::reasons::{Reasons, tell_of_the_rooms};
use super::rules::Rules;
use super::rules::session::Session;
use crate::matrix::{MatrixEventRx, MatrixEventTx, matrix_event_channel};
use crate::time::Instant;

impl Keeper {
    /// For the queues of a client whose sync is up, with a room list that is up to date. What is sent
    /// waits only for these `people`, and after a failure for the `pauses`.
    pub(in crate::matrix) async fn at_work(
        people: People,
        pauses: &'static [Duration],
        events: MatrixEventTx,
    ) -> Self {
        Self::with_patience(people, Duration::ZERO, pauses, events).await
    }

    /// The same, but in an outage it waits as long as `patience` before it tries all the same.
    pub(in crate::matrix) async fn with_patience(
        people: People,
        patience: Duration,
        pauses: &'static [Duration],
        events: MatrixEventTx,
    ) -> Self {
        let client = people.client.clone();
        let fence = watch::channel(false).1;
        let manner = Manner::new(patience, pauses);
        let mut keeper = Self::new(client.clone(), fence, events, manner).await;
        // Before the owner begins, so that it hears of them first. The sync's answer ends an outage,
        // and whoever was asked for in the outage would be asked for once more.
        let outbox = keeper.outbox();
        outbox.tell(Input::Began);
        outbox.tell(Input::Answered);
        keeper.begin(client, people, || {
            stream::iter([true]).chain(stream::pending())
        });
        keeper
    }
}

impl Manner {
    /// The owner takes this much longer for each of its turns, and hears of nothing meanwhile.
    pub(in crate::matrix) fn that_takes(mut self, long: Duration) -> Self {
        if !long.is_zero() {
            let clock = self.clock;
            self.clock = Arc::new(move || {
                std::thread::sleep(long);
                clock()
            });
        }
        self
    }
}

/// A session of which the test says what happens in it.
///
/// The gate and the rules are the real ones. There is no task between them: what the test does is taken
/// in before it goes on, so that it can say what somebody who waits hears of, and when. No switch of a
/// queue is turned.
pub(in crate::matrix) struct ByHand {
    gate: Arc<Gate>,
    known: Arc<Known>,
    outbox: Outbox,
    told: Mutex<UnboundedReceiver<Told>>,
    /// Nobody reads them.
    _events: MatrixEventRx,
}

/// What the owner knows, which is here the test.
struct Known {
    rules: Mutex<Rules>,
    session: watch::Sender<Session>,
    reasons: watch::Sender<Reasons>,
    fence: watch::Receiver<bool>,
    /// The computer slept, and it has not noticed yet.
    has_slept: AtomicBool,
    /// It comes to nothing any more.
    is_stuck: AtomicBool,
    /// It breaks down over the next thing that it hears of.
    breaks: AtomicBool,
}

impl Known {
    fn hears(&self, input: Input) {
        let mut rules = self.rules.lock().unwrap();
        let now = Instant::now();
        rules.hear(input, now);
        tell_of_the_session(&self.session, &rules);
        tell_of_the_rooms(&self.reasons, &rules, now, *self.fence.borrow());
    }

    /// What [`Outbox::catches_up`] says.
    fn catches_up(&self) -> Option<bool> {
        if self.is_stuck.load(Ordering::SeqCst) {
            return None;
        }
        if self.breaks.swap(false, Ordering::SeqCst) {
            return Some(false);
        }
        if self.has_slept.swap(false, Ordering::SeqCst) {
            self.hears(Input::Slept);
        }
        Some(true)
    }
}

impl ByHand {
    /// At its start, so nothing is known yet, and that holds whoever sends for `patience`. The test
    /// moves the write `fence`.
    pub(in crate::matrix) fn new(fence: &watch::Sender<bool>, patience: Duration) -> Self {
        let gate = Arc::new(Gate::of_nobody(fence.subscribe()));
        let rules = Rules::new(Instant::now(), patience, &[]);
        let (session, sees) = watch::channel(rules.session().clone());
        let (reasons, hears) = watch::channel(Reasons::default());
        let (tells, told) = unbounded_channel();
        let (events_tx, events) = matrix_event_channel();
        let known = Arc::new(Known {
            rules: Mutex::new(rules),
            session,
            reasons,
            fence: fence.subscribe(),
            has_slept: AtomicBool::new(false),
            is_stuck: AtomicBool::new(false),
            breaks: AtomicBool::new(false),
        });
        let catches_up = known.clone();
        let shared = Shared {
            gate: gate.clone(),
            session: sees,
            reasons: hears,
            owner: Some((tells, events_tx)),
            by_hand: Some(Arc::new(move || catches_up.catches_up())),
        };
        Self {
            gate,
            known,
            outbox: Outbox(Arc::new(shared)),
            told: Mutex::new(told),
            _events: events,
        }
    }

    /// One in which nobody waits, and whose fence stays down.
    pub(in crate::matrix) fn quick() -> Self {
        Self::new(&watch::Sender::new(false), Duration::ZERO)
    }

    pub(in crate::matrix) fn outbox(&self) -> Outbox {
        self.outbox.clone()
    }

    pub(in crate::matrix) fn hears(&self, input: Input) {
        self.known.hears(input);
    }

    /// The computer slept, and nothing has happened since. The owner notices with the next thing that
    /// it hears of.
    pub(in crate::matrix) fn has_slept(&self) {
        self.known.has_slept.store(true, Ordering::SeqCst);
    }

    /// The owner breaks down over the next thing that it hears of, and the next one is there at once.
    pub(in crate::matrix) fn breaks_over_the_next_thing(&self) {
        self.known.breaks.store(true, Ordering::SeqCst);
    }

    /// Whether the owner comes to nothing any more, however long somebody waits for it.
    pub(in crate::matrix) fn is_stuck(&self, stuck: bool) {
        self.known.is_stuck.store(stuck, Ordering::SeqCst);
    }

    /// The sync answers: at the start, or after an outage.
    pub(in crate::matrix) fn comes_back(&self) {
        self.hears(Input::Restarts);
        self.hears(Input::Began);
        self.hears(Input::Answered);
    }

    pub(in crate::matrix) fn pause(&self) {
        self.gate.pause();
        self.hears(Input::Paused);
    }

    /// The page goes on, and the sync with it: it is started, and has not answered yet.
    pub(in crate::matrix) fn resume(&self) {
        self.goes_on_and_nobody_heard_yet();
        self.hears(Input::Resumed);
        self.hears(Input::Restarts);
        self.hears(Input::Began);
    }

    /// The moment in which the owner has opened the gate after a pause, and has not told yet what that
    /// means for the session.
    pub(in crate::matrix) fn goes_on_and_nobody_heard_yet(&self) {
        if let Some(number) = self.gate.pause_number() {
            assert!(self.gate.resume(number));
        }
    }

    pub(in crate::matrix) fn ends(&self) {
        self.gate.ends();
        self.hears(Input::Over);
    }

    /// The owner has broken down, and will be there again.
    pub(in crate::matrix) fn breaks(&self) {
        self.gate.breaks();
    }

    pub(in crate::matrix) fn is_mended(&self) {
        self.gate.is_mended();
    }

    pub(in crate::matrix) fn breaks_for_good(&self) {
        self.gate.breaks_for_good();
    }

    /// What the owner was told since this was asked last.
    pub(in crate::matrix) fn was_told(&self) -> Vec<Input> {
        let mut told = self.told.lock().unwrap();
        let mut all = Vec::new();
        while let Ok(told) = told.try_recv() {
            if let Told::Input(input) = told {
                all.push(input);
            }
        }
        all
    }
}
