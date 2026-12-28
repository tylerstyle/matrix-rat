//! Second tries of what goes out past the send queue: a forwarded message, the end of a poll.
//!
//! A message in the queue is tried again by the queue, with the number (the transaction id) that
//! it had, and the server takes it once however often it comes. What goes out directly is tried
//! again by the user. The first try may be at the server although it failed here, so the second has
//! the same number, and so has every one after it, until the server has taken one or has clearly
//! refused it. Then nothing is left open: whoever forwards a message once more wants it there
//! twice, and gets a new number.
//!
//! A number stays here while it is used. So nothing has to be told of a second try that comes to an
//! end on its way to the server, wherever that is. (Forwarded once more while the second try is
//! still under way, the message is there only once.)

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
    /// `attempt` came to an end. While it is `open` the server may have it.
    pub(super) fn ended(&mut self, attempt: Attempt, open: bool) {
        if !open {
            // (Another try of the same that is open still has another number.)
            self.0.retain(|(kept, _)| kept.number != attempt.number);
            return;
        }
        self.0
            .retain(|(kept, at)| kept.send != attempt.send && at.elapsed() < KEPT);
        if self.0.len() >= MOST {
            self.0.pop_front();
        }
        self.0.push_back((attempt, Instant::now()));
    }

    /// The number of the last try to `send` this, if that one is still open.
    pub(super) fn number_for(&self, send: &DirectSend) -> Option<String> {
        let mut open = self.0.iter().filter(|(_, at)| at.elapsed() < KEPT);
        let (attempt, _) = open.find(|(kept, _)| kept.send == *send)?;
        Some(attempt.number.clone())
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
    fn every_further_try_has_the_number_of_the_first_until_one_is_over() {
        let mut open = DirectRetries::default();
        open.ended(attempt("$1", "one"), true);
        open.ended(attempt("$2", "two"), true);
        assert_eq!(open.number_for(&forward("$3")), None);
        // A second try that comes to nothing on its way tells nobody.
        for _ in 0..2 {
            assert_eq!(open.number_for(&forward("$1")).as_deref(), Some("one"));
        }
        // Forwarded twice at once, and the other of the two is through.
        open.ended(attempt("$1", "another"), false);
        assert_eq!(open.number_for(&forward("$1")).as_deref(), Some("one"));
        open.ended(attempt("$1", "one"), false);
        assert_eq!(open.number_for(&forward("$1")), None);
        assert_eq!(open.number_for(&forward("$2")).as_deref(), Some("two"));
    }

    #[test]
    fn a_try_is_remembered_for_ten_minutes() {
        let clock = GivenClock::start();
        let mut open = DirectRetries::default();
        open.ended(attempt("$1", "one"), true);
        clock.pass(KEPT - Duration::from_secs(1));
        open.ended(attempt("$2", "two"), true);
        clock.pass(Duration::from_secs(1));
        assert_eq!(open.number_for(&forward("$1")), None);
        assert_eq!(open.number_for(&forward("$2")).as_deref(), Some("two"));
    }

    #[test]
    fn of_too_many_open_tries_the_oldest_is_forgotten() {
        let mut open = DirectRetries::default();
        for n in 0..=MOST {
            open.ended(attempt(&format!("${n}"), &n.to_string()), true);
        }
        // The same once more takes the place of the first.
        open.ended(attempt("$1", "again"), true);
        assert_eq!(open.0.len(), MOST);
        assert_eq!(open.number_for(&forward("$0")), None);
        assert_eq!(open.number_for(&forward("$1")).as_deref(), Some("again"));
    }
}
