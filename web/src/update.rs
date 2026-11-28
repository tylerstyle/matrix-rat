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
}

impl Update {
    /// A new build's worker waits (installed, while this page has the old one). Told
    /// again when another, newer one waits in its place.
    pub fn waiting(&mut self) -> Step {
        self.waiting = true;
        self.told = false;
        self.next()
    }

    /// Reload was chosen in the bar.
    pub fn choose(&mut self) -> Step {
        self.chosen = true;
        self.next()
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
        if going && self.sending {
            Prompt::AfterSending
        } else if going || self.reloading {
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
        if self.taken_over {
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
}
