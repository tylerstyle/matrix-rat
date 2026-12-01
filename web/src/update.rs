//! The top bar's update prompt (docs/WEB-PHASE-2.md §5, "The service worker"), apart from
//! the page so it is tested natively: from what the service worker and the app say, what
//! the bar shows and what the page does next.
//!
//! A new build's worker installs next to the one that runs the page and waits. The bar
//! offers "Update available, reload?"; Reload tells the waiting worker to take over, and
//! once it has taken over the page loads again, now in the new build. Never while
//! something is being sent (`App::sends_out`): the bar says the update waits, and it goes
//! on when sending is done. A worker that takes over from another tab (its Reload) is
//! followed the same way.

use std::time::Duration;

/// How often a page that stays open asks the browser for a new build, while it is
/// visible. A phone's home-screen app may stay open for weeks; a page load asks by itself.
pub const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);

/// A timer (or a return to the page) may come this much before the hour is full and still
/// count: timers drift, and the clock they are compared with is another.
const CHECK_SLACK: Duration = Duration::from_secs(60);

/// Whether the hour is over since the last time the browser was asked (`last_ms`, the
/// wall clock in milliseconds; `None`: never), at `now_ms`. The wall clock, not a timer,
/// so a device that slept in between counts the time it slept.
pub fn check_due(last_ms: Option<f64>, now_ms: f64) -> bool {
    let needed = (CHECK_EVERY - CHECK_SLACK).as_secs_f64() * 1000.0;
    last_ms.is_none_or(|last| now_ms - last >= needed)
}

/// What the bar says about an update.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Prompt {
    /// Nothing.
    #[default]
    Nothing,
    /// "Update available, reload?", with the Reload button.
    Offer,
    /// Reload was chosen (or another tab's new build took over) while something is
    /// being sent.
    AfterSending,
    /// The new build is on its way in.
    Updating,
}

impl Prompt {
    /// The bar's words.
    pub fn text(self) -> &'static str {
        match self {
            Prompt::Nothing => "",
            Prompt::Offer => "Update available, reload?",
            Prompt::AfterSending => "Updating when sending is done…",
            Prompt::Updating => "Updating…",
        }
    }

    /// The button's word, when it is shown.
    pub fn button(self) -> Option<&'static str> {
        (self == Prompt::Offer).then_some("Reload")
    }
}

/// What the page does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Nothing, now.
    Wait,
    /// Tell the waiting worker to take over.
    Activate,
    /// Load the page again.
    Reload,
}

/// What is known about an update, for this page.
#[derive(Debug, Default)]
pub struct Update {
    /// A new build's worker waits, while this page runs the old one.
    waiting: bool,
    /// Reload was chosen in the bar.
    chosen: bool,
    /// The waiting worker was told to take over.
    told: bool,
    /// A new worker took this page over (after this tab's Reload, or another tab's).
    taken_over: bool,
    /// Something is being sent.
    sending: bool,
    /// The page is loading again.
    reloading: bool,
    /// A new worker took this page over while something was being sent, and then the app
    /// stopped: the bar offers Reload again (no reload on its own after a panic), and
    /// Reload then loads the page at once.
    held_reload: bool,
}

impl Update {
    /// A new build's worker waits (installed, while this page has the old one). Told
    /// again when another, newer one waits in its place.
    pub fn waiting(&mut self) -> Step {
        self.waiting = true;
        self.told = false;
        self.held_reload = false;
        self.next()
    }

    /// The app stopped (a panic, or it quit): nothing is being sent any more, and no
    /// piece of work will say so. An update that waited for sending to end is offered
    /// again instead of going on by itself (a build that panics at every start must not
    /// reload in a loop); Reload goes ahead at once.
    pub fn stopped(&mut self) {
        let was_sending = std::mem::replace(&mut self.sending, false);
        if self.reloading || !was_sending {
            return;
        }
        self.chosen = false;
        self.told = false;
        if self.taken_over {
            self.taken_over = false;
            self.waiting = true;
            self.held_reload = true;
        }
    }

    /// Reload was chosen in the bar.
    pub fn choose(&mut self) -> Step {
        self.chosen = true;
        self.next()
    }

    /// Telling the waiting worker to take over failed (or no waiting worker was found):
    /// clear `chosen`/`told` so the bar returns to offering `Reload` unless the page is
    /// already reloading or taken over.
    pub fn activation_failed(&mut self) {
        if self.reloading || self.taken_over {
            return;
        }
        self.chosen = false;
        self.told = false;
    }

    /// A new worker controls this page now.
    pub fn taken_over(&mut self) -> Step {
        self.taken_over = true;
        self.next()
    }

    /// Whether something is being sent, after each piece of the app's work.
    pub fn sending(&mut self, sending: bool) -> Step {
        if self.sending == sending {
            return Step::Wait;
        }
        self.sending = sending;
        self.next()
    }

    /// What the bar says now.
    pub fn prompt(&self) -> Prompt {
        let going = self.chosen || self.taken_over;
        // Once the page loads again it says so, whatever starts to be sent meanwhile.
        if self.reloading {
            Prompt::Updating
        } else if going && self.sending {
            Prompt::AfterSending
        } else if going {
            Prompt::Updating
        } else if self.waiting {
            Prompt::Offer
        } else {
            Prompt::Nothing
        }
    }

    /// Nothing happens while something is being sent; then a page that was taken over
    /// loads again, once, and a chosen update is started, once per waiting worker.
    fn next(&mut self) -> Step {
        if self.reloading || self.sending {
            return Step::Wait;
        }
        if self.taken_over || (self.chosen && self.held_reload) {
            self.reloading = true;
            return Step::Reload;
        }
        if self.chosen && self.waiting && !self.told {
            self.told = true;
            return Step::Activate;
        }
        Step::Wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_said_without_an_update() {
        let mut update = Update::default();
        assert_eq!(update.prompt(), Prompt::Nothing);
        assert_eq!(update.sending(true), Step::Wait);
        assert_eq!(update.sending(false), Step::Wait);
        assert_eq!(update.prompt(), Prompt::Nothing);
        assert_eq!(Prompt::Nothing.text(), "");
        assert_eq!(Prompt::Nothing.button(), None);
    }

    #[test]
    fn a_waiting_worker_is_offered_and_takes_over_only_when_chosen() {
        let mut update = Update::default();
        assert_eq!(update.waiting(), Step::Wait);
        assert_eq!(update.prompt(), Prompt::Offer);
        assert_eq!(update.prompt().text(), "Update available, reload?");
        assert_eq!(update.prompt().button(), Some("Reload"));
        // The app's work goes on: nothing happens by itself.
        assert_eq!(update.sending(false), Step::Wait);
        assert_eq!(update.prompt(), Prompt::Offer);

        assert_eq!(update.choose(), Step::Activate);
        assert_eq!(update.prompt(), Prompt::Updating);
        assert_eq!(update.prompt().button(), None);
        // Told once: a second click changes nothing.
        assert_eq!(update.choose(), Step::Wait);
        assert_eq!(update.taken_over(), Step::Reload);
        assert_eq!(update.prompt(), Prompt::Updating);
        // Loaded again once.
        assert_eq!(update.taken_over(), Step::Wait);
    }

    #[test]
    fn while_sending_the_update_waits_until_sending_is_done() {
        let mut update = Update::default();
        assert_eq!(update.sending(true), Step::Wait);
        assert_eq!(update.waiting(), Step::Wait);
        assert_eq!(update.prompt(), Prompt::Offer);
        assert_eq!(update.choose(), Step::Wait);
        assert_eq!(update.prompt(), Prompt::AfterSending);
        assert_eq!(update.prompt().text(), "Updating when sending is done…");
        assert_eq!(update.prompt().button(), None);
        // Still sending: still waiting.
        assert_eq!(update.sending(true), Step::Wait);
        assert_eq!(update.sending(false), Step::Activate);
        assert_eq!(update.prompt(), Prompt::Updating);
        assert_eq!(update.taken_over(), Step::Reload);
    }

    #[test]
    fn sending_again_before_the_take_over_holds_the_reload() {
        let mut update = Update::default();
        update.waiting();
        assert_eq!(update.choose(), Step::Activate);
        // A send starts before the new worker has taken over.
        assert_eq!(update.sending(true), Step::Wait);
        assert_eq!(update.taken_over(), Step::Wait);
        assert_eq!(update.prompt(), Prompt::AfterSending);
        assert_eq!(update.sending(false), Step::Reload);
    }

    #[test]
    fn another_tabs_update_is_followed_when_sending_is_done() {
        // Not offered here, not chosen here: another tab's Reload.
        let mut update = Update::default();
        assert_eq!(update.sending(true), Step::Wait);
        assert_eq!(update.taken_over(), Step::Wait);
        assert_eq!(update.prompt(), Prompt::AfterSending);
        assert_eq!(update.sending(false), Step::Reload);
        assert_eq!(update.prompt(), Prompt::Updating);

        let mut idle = Update::default();
        assert_eq!(idle.taken_over(), Step::Reload);
    }

    #[test]
    fn a_newer_waiting_worker_is_told_again() {
        let mut update = Update::default();
        update.waiting();
        assert_eq!(update.choose(), Step::Activate);
        // The one told was replaced by a newer build before it took over.
        assert_eq!(update.waiting(), Step::Activate);
        assert_eq!(update.prompt(), Prompt::Updating);
    }

    #[test]
    fn a_send_after_the_reload_began_does_not_bring_back_the_wait() {
        let mut update = Update::default();
        update.waiting();
        update.choose();
        assert_eq!(update.taken_over(), Step::Reload);
        // The page is loading again; something starts to be sent meanwhile.
        assert_eq!(update.sending(true), Step::Wait);
        assert_eq!(update.prompt(), Prompt::Updating);
        assert_eq!(update.sending(false), Step::Wait);
        assert_eq!(update.prompt(), Prompt::Updating);
    }

    #[test]
    fn the_hourly_check_is_due_after_the_hour_less_a_little_slack() {
        const MINUTE: f64 = 60_000.0;
        // Never asked: due.
        assert!(check_due(None, 1_000.0));
        let last = 5_000_000.0;
        assert!(!check_due(Some(last), last));
        assert!(!check_due(Some(last), last + 58.0 * MINUTE));
        // A timer that drifts a little early still counts.
        assert!(check_due(Some(last), last + 59.0 * MINUTE));
        assert!(check_due(Some(last), last + 60.0 * MINUTE));
        // A device that slept for a day.
        assert!(check_due(Some(last), last + 24.0 * 60.0 * MINUTE));
        // A clock set back is not due: the next hour of the new time counts.
        assert!(!check_due(Some(last), last - 10.0 * MINUTE));
    }

    #[test]
    fn a_stop_while_sending_offers_a_chosen_update_again() {
        let mut update = Update::default();
        update.sending(true);
        update.waiting();
        assert_eq!(update.choose(), Step::Wait);
        assert_eq!(update.prompt(), Prompt::AfterSending);
        // The app panics: nothing will say that sending is over.
        update.stopped();
        assert_eq!(update.prompt(), Prompt::Offer);
        assert_eq!(update.prompt().button(), Some("Reload"));
        // Reload now goes ahead at once, and the page loads again once.
        assert_eq!(update.choose(), Step::Activate);
        assert_eq!(update.taken_over(), Step::Reload);
        assert_eq!(update.taken_over(), Step::Wait);
    }

    #[test]
    fn a_stop_while_another_tabs_update_waits_does_not_reload_by_itself() {
        let mut update = Update::default();
        update.sending(true);
        assert_eq!(update.taken_over(), Step::Wait);
        assert_eq!(update.prompt(), Prompt::AfterSending);
        // No reload on its own after a panic: a build that panics at start would loop.
        update.stopped();
        assert_eq!(update.prompt(), Prompt::Offer);
        // The worker already controls the page: Reload loads it, there is nothing to tell.
        assert_eq!(update.choose(), Step::Reload);
        assert_eq!(update.prompt(), Prompt::Updating);
        assert_eq!(update.choose(), Step::Wait);
    }

    #[test]
    fn a_stop_clears_sending_whatever_was_waiting() {
        let mut update = Update::default();
        update.sending(true);
        update.stopped();
        assert_eq!(update.prompt(), Prompt::Nothing);
        // An update found afterwards is offered and goes ahead on Reload.
        assert_eq!(update.waiting(), Step::Wait);
        assert_eq!(update.choose(), Step::Activate);

        // With an update waiting (not chosen) it stays offered.
        let mut offered = Update::default();
        offered.sending(true);
        offered.waiting();
        offered.stopped();
        assert_eq!(offered.prompt(), Prompt::Offer);
        assert_eq!(offered.choose(), Step::Activate);
    }

    #[test]
    fn a_stop_leaves_an_update_that_is_going_ahead_alone() {
        let mut update = Update::default();
        update.waiting();
        assert_eq!(update.choose(), Step::Activate);
        update.stopped();
        assert_eq!(update.prompt(), Prompt::Updating);
        assert_eq!(update.taken_over(), Step::Reload);
        update.stopped();
        assert_eq!(update.prompt(), Prompt::Updating);
    }

    #[test]
    fn activation_failed_returns_to_offer_unless_already_reloading_or_taken_over() {
        let mut update = Update::default();
        update.waiting();
        assert_eq!(update.choose(), Step::Activate);
        assert_eq!(update.prompt(), Prompt::Updating);

        // Failure resets prompt back to Offer so the user can retry Reload.
        update.activation_failed();
        assert_eq!(update.prompt(), Prompt::Offer);
        assert_eq!(update.prompt().button(), Some("Reload"));
        assert_eq!(update.choose(), Step::Activate);

        // Once taken over / reloading, activation_failed is a no-op.
        assert_eq!(update.taken_over(), Step::Reload);
        update.activation_failed();
        assert_eq!(update.prompt(), Prompt::Updating);
    }
}
