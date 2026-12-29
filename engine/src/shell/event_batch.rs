//! How a shell gives the app the worker's news: some in one go, then the screen and the user have
//! their turn, then the next. The one rule for the terminal and the browser, each with numbers of
//! its own ([`BatchLimits`]).
//!
//! A go ends after so many events, after so long, when the app says that it wants no more, or at
//! word that the worker has stopped, which is the shell's to act on ([`WorkerStop`]). It gives one
//! event at least, however slow the machine, so the news always gets on. What it leaves waits in
//! [`HeldEvents`], in its order.

use std::time::Duration;

use crate::matrix::MatrixEvent;
use crate::shell::held_events::HeldEvents;
use crate::time::Instant;

/// How much of the worker's news goes to the app in one go.
#[derive(Debug, Clone, Copy)]
pub struct BatchLimits {
    /// How many events are taken from the channel to those that wait ([`HeldEvents::take_from`]).
    /// Of what waits together, the newest of each kind of snapshot is all that the app gets.
    pub taken: usize,
    /// How many the app gets.
    pub given: usize,
    /// How long that may take. Looked at between two events: one that takes long is not cut off.
    pub time: Duration,
    /// An event that begins or ends a session goes alone, for a shell that lets go of things of
    /// its own before the app hears of it.
    pub sessions_alone: bool,
}

/// The worker has stopped. The app is not told so by the event: the shell starts a new worker, or
/// stops itself, and says what the user is to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerStop {
    /// [`MatrixEvent::WorkerCrashed`].
    Crashed,
    /// [`MatrixEvent::WorkerNeedsRestart`]: the old one has not let go of its stores.
    NeedsRestart,
}

impl WorkerStop {
    /// Whether `event` says so.
    pub fn told_by(event: &MatrixEvent) -> Option<Self> {
        if matches!(event, MatrixEvent::WorkerCrashed) {
            Some(Self::Crashed)
        } else if matches!(event, MatrixEvent::WorkerNeedsRestart) {
            Some(Self::NeedsRestart)
        } else {
            None
        }
    }
}

/// One go, from the moment it is made.
pub struct EventBatch<F> {
    limits: BatchLimits,
    began: Instant,
    given: usize,
    over: bool,
    stop: Option<WorkerStop>,
    to_app: F,
}

impl<F: FnMut(MatrixEvent) -> bool> EventBatch<F> {
    /// The time begins to count. `to_app` gives the app an event, and says whether the app wants
    /// no more after it (it quits).
    pub fn begin(limits: BatchLimits, to_app: F) -> Self {
        Self {
            limits,
            began: Instant::now(),
            given: 0,
            over: false,
            stop: None,
            to_app,
        }
    }

    /// Gives the app this event, whatever waits.
    pub fn give(&mut self, event: MatrixEvent) {
        if let Some(stop) = WorkerStop::told_by(&event) {
            self.stop = Some(stop);
            self.over = true;
            return;
        }
        self.over |= self.goes_alone(&event);
        self.given += 1;
        self.over |= (self.to_app)(event);
    }

    /// Gives the app what waits, the first first, until the go is over.
    pub fn give_held(&mut self, held: &mut HeldEvents) {
        while !self.is_over()
            && held
                .peek()
                .is_some_and(|next| self.given == 0 || !self.goes_alone(next))
            && let Some(event) = held.pop()
        {
            self.give(event);
        }
    }

    /// The end of the go: whether the worker has stopped.
    pub fn end(self) -> Option<WorkerStop> {
        self.stop
    }

    fn goes_alone(&self, event: &MatrixEvent) -> bool {
        self.limits.sessions_alone && HeldEvents::is_session_boundary(event)
    }

    fn is_over(&self) -> bool {
        self.over
            || self.given >= self.limits.given
            || self.given > 0 && self.began.elapsed() >= self.limits.time
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::given::GivenClock;

    const LIMITS: BatchLimits = BatchLimits {
        taken: 64,
        given: 32,
        time: Duration::from_millis(5),
        sessions_alone: false,
    };

    fn news(name: &str) -> MatrixEvent {
        MatrixEvent::ActionFailed(name.to_owned())
    }

    /// What the app got, in words.
    fn word(event: &MatrixEvent) -> String {
        match event {
            MatrixEvent::ActionFailed(name) => name.clone(),
            other => format!("{other:?}"),
        }
    }

    fn waiting(events: impl IntoIterator<Item = MatrixEvent>) -> HeldEvents {
        let mut held = HeldEvents::default();
        for event in events {
            held.push(event);
        }
        held
    }

    /// One go over what waits: what the app got, and whether the worker had stopped.
    fn go(limits: BatchLimits, held: &mut HeldEvents) -> (Vec<String>, Option<WorkerStop>) {
        let mut got = Vec::new();
        let mut batch = EventBatch::begin(limits, |event| {
            got.push(word(&event));
            false
        });
        batch.give_held(held);
        let stop = batch.end();
        (got, stop)
    }

    #[test]
    fn a_go_gives_so_many_events_and_the_rest_waits_in_its_order() {
        let _clock = GivenClock::start();
        let mut held = waiting((0..40).map(|n| news(&n.to_string())));
        let (first, stop) = go(LIMITS, &mut held);
        assert_eq!(first, (0..32).map(|n| n.to_string()).collect::<Vec<_>>());
        assert_eq!((held.len(), stop), (8, None));
        let (rest, _) = go(LIMITS, &mut held);
        assert_eq!(rest, (32..40).map(|n| n.to_string()).collect::<Vec<_>>());
        assert!(go(LIMITS, &mut held).0.is_empty());
    }

    #[test]
    fn a_go_ends_when_its_time_is_over_but_gives_one_event_at_least() {
        let clock = GivenClock::start();
        let mut held = waiting(["a", "b", "c", "d"].map(news));
        let mut given = 0;
        let mut batch = EventBatch::begin(LIMITS, |_| {
            clock.pass(Duration::from_millis(3));
            given += 1;
            false
        });
        batch.give_held(&mut held);
        assert_eq!(batch.end(), None);
        assert_eq!((given, held.len()), (2, 2));

        // The time was over before the first: the shell took long to fetch them.
        let mut given = 0;
        let mut batch = EventBatch::begin(LIMITS, |_| {
            given += 1;
            false
        });
        clock.pass(Duration::from_secs(1));
        batch.give_held(&mut held);
        assert_eq!(batch.end(), None);
        assert_eq!((given, held.len()), (1, 1));
    }

    #[test]
    fn what_begins_or_ends_a_session_goes_alone_where_the_shell_asks_for_it() {
        let _clock = GivenClock::start();
        let events = || {
            [
                news("before"),
                news("just before"),
                MatrixEvent::LoggedOut,
                MatrixEvent::NeedLogin { reason: None },
                news("after"),
            ]
        };
        let alone = BatchLimits {
            sessions_alone: true,
            ..LIMITS
        };
        let mut held = waiting(events());
        let goes: Vec<usize> = std::iter::from_fn(|| {
            let got = go(alone, &mut held).0.len();
            (got > 0).then_some(got)
        })
        .collect();
        assert_eq!(goes, [2, 1, 1, 1]);

        // The other shell gives them with the rest.
        assert_eq!(go(LIMITS, &mut waiting(events())).0.len(), 5);
    }

    /// Also one that begins a session, given before what waits.
    #[test]
    fn nothing_follows_an_event_that_goes_alone() {
        let mut held = waiting([news("after")]);
        let mut given = 0;
        let mut batch = EventBatch::begin(
            BatchLimits {
                sessions_alone: true,
                ..LIMITS
            },
            |_| {
                given += 1;
                false
            },
        );
        batch.give(MatrixEvent::SessionRestarting);
        batch.give_held(&mut held);
        assert_eq!(batch.end(), None);
        assert_eq!((given, held.len()), (1, 1));
    }

    #[test]
    fn the_shell_is_told_that_the_worker_stopped_and_the_app_is_not() {
        let _clock = GivenClock::start();
        for (event, stop) in [
            (MatrixEvent::WorkerCrashed, WorkerStop::Crashed),
            (MatrixEvent::WorkerNeedsRestart, WorkerStop::NeedsRestart),
        ] {
            let mut held = waiting([news("last words"), event, news("after")]);
            assert_eq!(
                go(LIMITS, &mut held),
                (vec!["last words".to_owned()], Some(stop))
            );
            assert_eq!(held.len(), 1, "what came after waits");
        }
    }

    #[test]
    fn an_app_that_quits_gets_no_more() {
        let _clock = GivenClock::start();
        let mut held = waiting(["quit", "after"].map(news));
        let mut batch = EventBatch::begin(LIMITS, |event| word(&event) == "quit");
        batch.give_held(&mut held);
        assert_eq!(batch.end(), None);
        assert_eq!(held.len(), 1);
    }

    #[test]
    fn what_is_taken_from_the_channel_waits_behind_the_older_and_a_newer_snapshot_replaces_its_like()
     {
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let mut held = waiting([news("older"), MatrixEvent::Rooms(Vec::new())]);
        for event in [news("a"), MatrixEvent::Rooms(Vec::new()), news("b")] {
            tx.send(event).unwrap();
        }
        held.take_from(&mut rx, 2);
        assert_eq!(held.len(), 3, "older, the rooms once, a");
        held.take_from(&mut rx, 2);
        assert_eq!(held.len(), 4, "b too, and no more is there");
    }
}
