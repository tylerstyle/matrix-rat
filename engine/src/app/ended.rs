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
use crate::matrix::Unsent;
use crate::time::Instant;

/// After the server's first answer the worker says what its store has noted, or that it has nothing:
/// what the app knows is told together with that. It may ask the server something first, for up to 20
/// seconds. Should it say nothing for so long, the app tells its part alone.
const WORKER_IS_SILENT: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(crate) struct Ended {
    /// By account, what no store has noted, until the user could read of it
    /// ([`App::notice_is_drawn`]).
    by_account: HashMap<String, Unsent>,
    cut: Cut,
    /// When the session there is had its first answer, until the worker has said what of earlier
    /// ones is to be told.
    caught_up: Option<Instant>,
}

/// The files that sends left behind in this session, as far as nobody has read of them. The status
/// line says it of each, and a login screen that comes right then takes that away, or the next thing
/// to say does.
#[derive(Default, PartialEq)]
struct Cut {
    /// Of the sends before the last, those whose words were never on the screen.
    unread: Files,
    last: Option<CutSend>,
}

#[derive(PartialEq)]
struct CutSend {
    files: Files,
    /// What the status line says of it.
    words: String,
    /// Whether that was on the screen.
    drawn: bool,
}

impl Cut {
    /// Another send, of which the status line says `words` from now on.
    fn comes(&mut self, files: Files, words: String) {
        if let Some(before) = self.last.take().filter(|send| !send.drawn) {
            self.unread.add(before.files);
        }
        self.last = Some(CutSend {
            files,
            words,
            drawn: false,
        });
    }

    /// Of how many nobody has read, while the status line says `toast`. Words that were on the
    /// screen count as read once they are gone from there, not before: they may have come only now.
    fn lost(&self, toast: Option<&str>) -> Files {
        let mut all = self.unread;
        let unread = |send: &&CutSend| !send.drawn || toast == Some(send.words.as_str());
        if let Some(send) = self.last.as_ref().filter(unread) {
            all.add(send.files);
        }
        all
    }
}

/// Hand-written: whose accounts they are is told to nobody, nor how much it was.
impl std::fmt::Debug for Ended {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ended")
            .field("accounts", &self.by_account.len())
            .field("cut", &(self.cut != Cut::default()))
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

    /// The worker has said what its store has noted, or that it has nothing.
    pub(super) fn worker_has_told(&mut self) {
        self.caught_up = None;
    }

    /// The session is over, and counted (`App::count_what_ends`): the next one has an answer of its
    /// own to wait for.
    pub(super) fn reset_session(&mut self) {
        self.cut = Cut::default();
        self.caught_up = None;
    }
}

impl App {
    /// The user logs out, and was told what that loses: of the account whose session this is, or
    /// waits for a login again, nothing is told any more. Others that were here may come back.
    pub(super) fn forget_what_ended(&mut self) {
        let account = self.user_id.as_deref().or(self.whose_login_ended());
        if let Some(account) = account.map(str::to_owned) {
            self.ended.take(&account);
        }
        self.ended.reset_session();
    }

    /// The session is about to go with all that the app has of it: counts what is lost with it.
    pub(super) fn count_what_ends(&mut self) {
        if self.is_demo() || self.explicit_logout || self.logged_out {
            return;
        }
        let Some(me) = self.user_id.clone() else {
            return;
        };
        let toast = self.toast.as_ref().map(|(text, _)| text.as_str());
        let mut files = self.ended.cut.lost(toast);
        files.add(self.attach.end_with_the_session(&self.big_uploads));
        let written = self.reload_loses().edit;
        let lost = Unsent {
            files: files.files,
            voice: files.voice + usize::from(self.recording().is_some()),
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
        let files = self.attach.unsent_of(send, from);
        let before = self.toast.take();
        tells(self);
        match &self.toast {
            Some((words, _)) => self.ended.cut.comes(files, words.clone()),
            None => self.toast = before,
        }
    }

    /// Whether the status line says it of such a send, and that was not on the screen yet.
    pub(crate) fn cut_send_is_to_be_read(&self) -> bool {
        let send = self.ended.cut.last.as_ref().filter(|send| !send.drawn);
        let toast = self.toast.as_ref().map(|(text, _)| text);
        send.is_some_and(|send| toast == Some(&send.words))
    }

    /// A frame has shown it.
    pub(crate) fn cut_send_is_drawn(&mut self) {
        if let Some(send) = &mut self.ended.cut.last {
            send.drawn = true;
        }
    }

    /// The worker has nothing to tell: what no store has noted is all there is.
    pub(super) fn tell_what_ended(&mut self) {
        self.ended.worker_has_told();
        // (A worker that has stopped since may have told something. Then it is said with that.)
        if self.waited.is_busy() {
            return;
        }
        let Some(me) = &self.user_id else {
            return;
        };
        let unsent = self.ended.of(me);
        if !unsent.is_empty() {
            self.tell_unnoted(unsent);
        }
    }

    /// Every tick: the worker should have said something by now.
    pub(super) fn ended_tick(&mut self) {
        let is_late = |since: &Instant| since.elapsed() >= WORKER_IS_SILENT;
        if self.ended.caught_up.as_ref().is_some_and(is_late) {
            self.tell_what_ended();
        }
    }
}

#[cfg(test)]
impl App {
    /// Whether the server has answered, and nothing more is waited for that the worker could tell of
    /// earlier sessions.
    pub(crate) fn has_heard_what_ended(&self) -> bool {
        self.caught_up && self.ended.caught_up.is_none()
    }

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
