//! What goes with a session that the server has ended, and that the next one does not bring back:
//! files and voice messages that were not sent, and changes of messages. Nobody could be asked
//! before, so the user hears it after the next login of the same account, once: how much it was and
//! of what kind, never what or where.
//!
//! The store of that session keeps the numbers until then, with those of what waited in its send
//! queue (`matrix::waited`), and all of it is told in one sentence (`app::waited`). Where they could
//! not be noted there, for want of a worker or of a store that opens, they stay here for as long as
//! the app runs.

use std::collections::HashMap;
use std::time::Duration;

use super::App;
use super::attach::lost::Files;
use crate::matrix::{Unsent, Waited};
use crate::time::Instant;

/// So long after the server's first answer the worker may still say what its store has noted: then
/// both are told together.
const TOLD_BY_THE_STORE: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(crate) struct Ended {
    /// By account, what no store has noted, until the user could read of it
    /// ([`App::notice_is_drawn`]).
    by_account: HashMap<String, Unsent>,
    /// The files that a send left behind, or several one right after the other, and the words on the
    /// status line that say so. A login screen that comes right then takes these away before anybody
    /// has read them.
    cut: Option<(Files, String)>,
    /// When the session there is had its first answer.
    caught_up: Option<Instant>,
}

/// Hand-written: whose accounts they are is told to nobody, nor how much it was.
impl std::fmt::Debug for Ended {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ended")
            .field("accounts", &self.by_account.len())
            .field("cut", &self.cut.is_some())
            .field("caught_up", &self.caught_up.is_some())
            .finish()
    }
}

impl Ended {
    /// What is to be told of `account`, as far as no store has it.
    pub(super) fn of(&self, account: &str) -> Unsent {
        self.by_account.get(account).copied().unwrap_or_default()
    }

    /// It was on the screen, or somebody else sees to it.
    pub(super) fn take(&mut self, account: &str) -> Unsent {
        self.by_account.remove(account).unwrap_or_default()
    }

    /// The server's first answer is there.
    pub(super) fn caught_up(&mut self) {
        self.caught_up = Some(Instant::now());
    }

    /// The session is over, and counted (`App::count_what_ends`): the next one has an answer of its
    /// own to wait for.
    pub(super) fn reset_session(&mut self) {
        self.cut = None;
        self.caught_up = None;
    }

    /// The user logs out, and was told what that loses.
    pub(super) fn forget(&mut self) {
        *self = Self::default();
    }
}

impl App {
    /// The session is about to go with all that the app has of it: counts what is lost with it.
    pub(super) fn count_what_ends(&mut self) {
        if self.is_demo() || self.explicit_logout || self.logged_out {
            return;
        }
        let Some(me) = self.user_id.clone() else {
            return;
        };
        let cut = self.ended.cut.take();
        let cut = cut.filter(|(_, said)| self.says(said));
        let cut = cut.map_or(Files::default(), |(files, _)| files);
        let here = self.attach.end_with_the_session(&self.big_uploads);
        let written = self.reload_loses().edit;
        let lost = Unsent {
            files: here.files + cut.files,
            voice: here.voice + cut.voice + usize::from(self.recording().is_some()),
            changes: self.edits.count() + usize::from(written),
            ..Unsent::default()
        };
        if !lost.is_empty() {
            self.ended.by_account.entry(me).or_default().add(&lost);
        }
    }

    /// The worker says that `send` went only in part, and `tells` puts that on the status line: its
    /// files from the one at `from` on were not sent, and are not in the message box again. (Nothing
    /// is said where they are, as the worker crashes, or where the user has left their room.)
    pub(super) fn send_is_cut(&mut self, send: u64, from: usize, tells: impl FnOnce(&mut Self)) {
        let mut files = self.attach.unsent_of(send, from);
        let before = self.toast.take();
        tells(self);
        let Some((said, _)) = &self.toast else {
            self.toast = before;
            return;
        };
        // Of another such send that may have been said only a moment ago.
        if let Some((earlier, words)) = self.ended.cut.take()
            && before.is_some_and(|(text, _)| text == words)
        {
            files.files += earlier.files;
            files.voice += earlier.voice;
        }
        self.ended.cut = Some((files, said.clone()));
    }

    /// Whether the status line says `words`.
    fn says(&self, words: &str) -> bool {
        self.toast.as_ref().is_some_and(|(text, _)| text == words)
    }

    /// Every tick: what no store has noted is told once the worker had time to tell the rest.
    pub(super) fn ended_tick(&mut self) {
        let is_time = |since: &Instant| since.elapsed() >= TOLD_BY_THE_STORE;
        if !self.ended.caught_up.as_ref().is_some_and(is_time) || self.waited.is_busy() {
            return;
        }
        self.ended.caught_up = None;
        let Some(me) = self.user_id.clone() else {
            return;
        };
        let unsent = self.ended.of(&me);
        if !unsent.is_empty() {
            let waited = Waited {
                unsent,
                ..Waited::default()
            };
            self.tell_what_ended(waited);
        }
    }
}

#[cfg(test)]
impl App {
    /// A file waits in the message box of `room`, as if the user had attached it.
    pub(crate) fn puts_a_file_in_the_box(&mut self, room: &str) {
        let file = crate::upload::Chosen {
            source: crate::files::Source::Bytes {
                name: "notes.txt".to_owned(),
                mime: String::new(),
                data: std::sync::Arc::from(&b"abc"[..]),
                video: None,
                small: None,
            },
            name: "notes.txt".to_owned(),
            size: 3,
        };
        let waiting = self.attach.pending.entry((room.to_owned(), None));
        waiting.or_default().push(file);
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(Ended {
    by_account,
    cut,
    caught_up,
});

#[cfg(test)]
mod tests;
