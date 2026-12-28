//! Second tries of what goes out past the send queue: a forwarded message, the end of a poll.
//!
//! A message in the queue is tried again by the queue, with the number (the transaction id) that
//! it had, and the server takes it once however often it comes. What goes out directly is tried
//! again by the user. If no answer came to the first try, it may be there already, so the second
//! has the same number. If the server answered, there is nothing left open: whoever forwards a
//! message once more then wants it there twice, and gets a new number.

use std::collections::VecDeque;
use std::time::Duration;

use crate::matrix::{Attempt, DirectSend};
use crate::time::Instant;

/// How many tries are remembered at most.
const MOST: usize = 64;
/// How long one is remembered. After that the same is meant anew, not a second try.
const KEPT: Duration = Duration::from_secs(10 * 60);

/// The tries of which nobody knows whether the server has them, oldest first.
#[derive(Default)]
pub(super) struct DirectRetries(VecDeque<(Attempt, Instant)>);

impl DirectRetries {
    /// The server may have `attempt`.
    pub(super) fn remember(&mut self, attempt: Attempt) {
        self.0.retain(|(kept, _)| kept.send != attempt.send);
        if self.0.len() >= MOST {
            self.0.pop_front();
        }
        self.0.push_back((attempt, Instant::now()));
    }

    /// The number of the last try to `send` this, if that one is still open. It is forgotten with
    /// that: the worker says so if it is open again.
    pub(super) fn number_for(&mut self, send: &DirectSend) -> Option<String> {
        self.0.retain(|(_, at)| at.elapsed() < KEPT);
        let at = self.0.iter().position(|(kept, _)| kept.send == *send)?;
        self.0.remove(at).map(|(attempt, _)| attempt.number)
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

/// Without the times. (The ids in it keep themselves out of the text.)
impl std::fmt::Debug for DirectRetries {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let tries = self.0.iter().map(|(attempt, _)| attempt);
        f.debug_list().entries(tries).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::given::GivenClock;

    fn forward(event_id: &str) -> DirectSend {
        DirectSend::Forward {
            from_room_id: "!a:example.org".to_owned(),
            event_id: event_id.to_owned(),
            to_room_id: "!b:example.org".to_owned(),
        }
    }

    fn attempt(event_id: &str, number: &str) -> Attempt {
        Attempt {
            send: forward(event_id),
            number: number.to_owned(),
        }
    }

    #[test]
    fn a_second_try_has_the_number_of_the_first_and_what_comes_after_it_has_none() {
        let mut open = DirectRetries::default();
        open.remember(attempt("$1", "one"));
        open.remember(attempt("$2", "two"));
        assert_eq!(open.number_for(&forward("$3")), None);
        assert_eq!(open.number_for(&forward("$1")).as_deref(), Some("one"));
        assert_eq!(open.number_for(&forward("$1")), None);
        assert_eq!(open.number_for(&forward("$2")).as_deref(), Some("two"));
    }

    #[test]
    fn a_try_is_remembered_for_ten_minutes() {
        let clock = GivenClock::start();
        let mut open = DirectRetries::default();
        open.remember(attempt("$1", "one"));
        clock.pass(KEPT - Duration::from_secs(1));
        open.remember(attempt("$2", "two"));
        clock.pass(Duration::from_secs(1));
        assert_eq!(open.number_for(&forward("$1")), None);
        assert_eq!(open.number_for(&forward("$2")).as_deref(), Some("two"));
    }

    #[test]
    fn of_too_many_open_tries_the_oldest_is_forgotten() {
        let mut open = DirectRetries::default();
        for n in 0..=MOST {
            open.remember(attempt(&format!("${n}"), &n.to_string()));
        }
        // The same once more takes the place of the first.
        open.remember(attempt("$1", "again"));
        assert_eq!(open.0.len(), MOST);
        assert_eq!(open.number_for(&forward("$0")), None);
        assert_eq!(open.number_for(&forward("$1")).as_deref(), Some("again"));
    }
}
