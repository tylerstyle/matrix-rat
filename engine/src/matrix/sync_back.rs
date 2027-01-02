//! When the sync is back, for those who ask the server by themselves.
//!
//! A window that is open learns much of what it shows by asking the server, and its task in the
//! worker asks again only now and then. What it could not learn without a connection would be missing
//! long after the connection is there. So whoever runs such a task holds a [`SyncBack`], which the
//! session's loop tells, and the task waits for its [`Returns`] as well as for the clock.

use std::future::pending;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

use crate::rt;
use crate::time::Instant;

/// However often the connection comes and goes, a return of it has the same question asked only this
/// often.
const AT_MOST_EVERY: Duration = Duration::from_secs(10);

/// Every copy tells the same.
#[derive(Clone, Default)]
pub(super) struct SyncBack {
    /// How often it was.
    times: Arc<watch::Sender<u64>>,
}

impl SyncBack {
    /// The sync gets answers again, after none came for a while or it was started anew.
    pub(super) fn tell(&self) {
        self.times
            .send_modify(|times| *times = times.wrapping_add(1));
    }

    /// Hears of it each time from now on.
    pub(super) fn returns(&self) -> Returns {
        Returns {
            told: self.times.subscribe(),
            is_due: false,
            not_before: None,
            at_most_every: AT_MOST_EVERY,
        }
    }
}

/// For one who asks the server again and again: when to ask once more, as the sync is back.
pub(super) struct Returns {
    told: watch::Receiver<u64>,
    /// It is back, and nothing was asked since.
    is_due: bool,
    /// The last question for a return was not long enough ago until then.
    not_before: Option<Instant>,
    at_most_every: Duration,
}

impl Returns {
    /// The server is asked now, for whatever reason. A return that came before needs no question of
    /// its own any more.
    pub(super) fn asks_now(&mut self) {
        self.told.borrow_and_update();
        self.is_due = false;
    }

    /// Ends as the sync is back, also if that was since [`Self::asks_now`]. Where the last question
    /// for a return is less than [`AT_MOST_EVERY`] ago, it ends when that time is over. (It may be
    /// dropped at any point: what it waited for is not lost.)
    pub(super) async fn next(&mut self) {
        if !self.is_due && self.told.changed().await.is_err() {
            // The session is over.
            pending::<()>().await;
        }
        self.is_due = true;
        if let Some(at) = self.not_before {
            rt::sleep_until(at).await;
        }
        // Whatever came while it was held back goes with this one. (What comes from here on does not:
        // it is there for the next wait.)
        self.told.borrow_and_update();
        self.is_due = false;
        self.not_before = Some(Instant::now() + self.at_most_every);
    }

    /// With a shorter time between two questions.
    #[cfg(test)]
    pub(super) fn at_most_every(mut self, time: Duration) -> Self {
        self.at_most_every = time;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Longer than a busy machine takes from one line of a test to the next.
    const HELD_BACK: Duration = Duration::from_secs(2);

    /// Whether it is told now, and not only after a wait.
    async fn told(returns: &mut Returns) -> bool {
        let now = Duration::from_millis(50);
        tokio::time::timeout(now, returns.next()).await.is_ok()
    }

    /// Each return is told once, also one that comes while the server is being asked. One from
    /// before the last question is not.
    #[tokio::test]
    async fn a_return_of_the_sync_is_told_once_unless_something_was_asked_since() {
        let sync = SyncBack::default();
        sync.tell();
        let mut returns = sync.returns().at_most_every(Duration::ZERO);
        assert!(!told(&mut returns).await, "it was before anybody waited");
        sync.clone().tell();
        sync.tell();
        assert!(told(&mut returns).await);
        assert!(!told(&mut returns).await, "two at once are one");
        sync.tell();
        returns.asks_now();
        assert!(!told(&mut returns).await, "something was asked after it");
        sync.tell();
        assert!(told(&mut returns).await);
    }

    /// Where the connection comes and goes, the first return is told at once, and all that follow
    /// soon in one, when the time is over. Who stops waiting meanwhile, as in a `select!`, loses
    /// nothing.
    #[tokio::test]
    async fn a_connection_that_comes_and_goes_has_nothing_asked_more_often_than_now_and_then() {
        let sync = SyncBack::default();
        let mut returns = sync.returns().at_most_every(HELD_BACK);
        sync.tell();
        let first = Instant::now();
        assert!(told(&mut returns).await, "the first one waits for nothing");
        for _ in 0..3 {
            sync.tell();
            assert!(!told(&mut returns).await);
        }
        let next = tokio::time::timeout(HELD_BACK * 10, returns.next()).await;
        next.expect("what was held back is told all the same");
        assert!(first.elapsed() >= HELD_BACK);
        // (Were one left, it would be held back again, and come after that.)
        let another = tokio::time::timeout(HELD_BACK * 2, returns.next()).await;
        assert!(another.is_err(), "three are one");
        sync.tell();
        assert!(told(&mut returns).await, "one that comes later is told");
    }

    /// The end of the session is no return.
    #[tokio::test]
    async fn nothing_is_told_once_the_session_is_over() {
        let mut returns = SyncBack::default().returns();
        assert!(!told(&mut returns).await);
    }
}
