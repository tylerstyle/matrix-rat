//! The searches that wait for a pause in typing before the worker is asked: for messages, for
//! people, and for rooms of a directory. The shell waits for the first of them
//! ([`App::search_deadline`]) and then lets the app look at each ([`App::tick_searches`]).

use super::App;
use crate::time::Instant;

impl App {
    /// When the first of the searches is due.
    pub fn search_deadline(&self) -> Option<Instant> {
        [
            self.global_search_deadline(),
            self.user_search_deadline(),
            self.dir_search_deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Asks the worker for those that are due.
    pub fn tick_searches(&mut self) {
        self.tick_global_search();
        self.tick_user_search();
        self.tick_dir_search();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::app::Modal;
    use crate::app::global_search::GlobalSearch;
    use crate::time::given::GivenClock;

    /// How many searches still wait.
    fn waiting(app: &App) -> usize {
        let messages =
            matches!(&app.modal, Some(Modal::GlobalSearch(search)) if search.pending_at.is_some());
        [
            messages,
            app.user_search_debounce.is_some(),
            app.dir_search_debounce.is_some(),
        ]
        .into_iter()
        .filter(|waits| *waits)
        .count()
    }

    #[test]
    fn the_shell_waits_for_the_search_that_is_due_first_and_the_others_wait_on() {
        let clock = GivenClock::start();
        let mut app = App::demo();
        assert_eq!(app.search_deadline(), None);

        // Typed one after the other, the one for messages with a shorter wait than the others.
        app.dir_search_debounce = Some(Instant::now());
        clock.pass(Duration::from_millis(100));
        app.user_search_debounce = Some(Instant::now());
        let mut messages = GlobalSearch::new(1);
        messages.pending_at = Some(Instant::now());
        app.modal = Some(Modal::GlobalSearch(messages));
        assert_eq!(waiting(&app), 3);

        for left in [2, 1, 0] {
            let due = app.search_deadline().expect("a search waits");
            let wait = due.saturating_duration_since(Instant::now());
            assert!(!wait.is_zero());
            clock.pass(wait - Duration::from_millis(1));
            app.tick_searches();
            assert_eq!(waiting(&app), left + 1, "not before its time");
            clock.pass(Duration::from_millis(1));
            app.tick_searches();
            assert_eq!(waiting(&app), left);
        }
        assert_eq!(app.search_deadline(), None);
    }
}
