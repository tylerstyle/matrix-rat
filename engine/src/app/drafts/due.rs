//! When the draft of the open conversation is stored by itself, while it is being written: after a
//! pause in typing ([`IDLE`]), and where there is none, some seconds after the first change that the
//! store was not given ([`LATEST`]). So whatever ends the app without a word, a crash, an empty
//! battery or a phone that throws the page away, takes no more than that with it.
//!
//! It is looked at with every tick ([`App::save_idle_draft`]), which comes anyway: no timer runs for
//! it. What has to be stored at once, as the conversation is left, a message sent, the page or the
//! app closed, does not come by here and waits for nothing (`saving.rs`).

use std::time::Duration;

use super::Drafts;
use crate::app::App;
use crate::time::Instant;

/// How long nothing must be typed before the draft is saved.
pub(in crate::app) const IDLE: Duration = Duration::from_secs(1);

/// How long a change waits at most for such a pause. A save is a small write, but the disk has to
/// say that it is done, on a phone, too; so not with every word. Nor is a store that refuses a draft
/// asked more often than this by somebody who types on (`RETRY_PAUSES` begins with the same).
const LATEST: Duration = Duration::from_secs(5);

/// How long the store may take to answer to a draft before it is given the next one all the same. So
/// one that got lost on the way without a word does not keep all later ones from it.
const NO_ANSWER: Duration = Duration::from_secs(30);

/// The draft of the open conversation is not as the store was last given it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Changed {
    /// When that began.
    first: Instant,
    /// When it changed last.
    last: Instant,
}

impl Drafts {
    /// The open conversation's draft changes at this moment.
    pub(super) fn changed_now(&mut self) {
        let last = Instant::now();
        let first = self.changed.map_or(last, |changed| changed.first);
        self.changed = Some(Changed { first, last });
    }

    /// Whether it is time to store it. `wait`: the pause after which it is.
    fn are_due(&self, wait: Duration) -> bool {
        self.changed.is_some_and(|changed| {
            changed.last.elapsed() >= wait || changed.first.elapsed() >= LATEST
        })
    }
}

impl App {
    /// Every tick: saves the draft once nothing was typed for `wait`, or once it has waited for that
    /// too long. Not while the store has still to answer the save before, for a slow one would be
    /// given more and more of them. What was written meanwhile goes as soon as it has answered,
    /// whatever it says, or has taken too long for that ([`NO_ANSWER`]).
    pub(in crate::app) fn save_idle_draft(&mut self, wait: Duration) {
        self.note_draft();
        if self.drafts.are_due(wait) && !self.waits_for_the_store() {
            self.save_draft();
        }
        self.retry_unsaved_drafts(wait);
    }

    /// Whether the store has the open conversation's draft to save and may still say what became
    /// of it. (Without a worker nobody will, and what is saved then is kept here: `offline.rs`.)
    fn waits_for_the_store(&self) -> bool {
        let open = self.drafts.seen.as_ref();
        let since = open.and_then(|(scope, _)| self.offline_drafts.unanswered_since(scope));
        self.worker_live() && since.is_some_and(|since| since.elapsed() < NO_ANSWER)
    }
}

#[cfg(test)]
mod tests;
