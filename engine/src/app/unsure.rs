//! What may have been sent, or not. The session ended, or the worker crashed, while something was
//! being written into the send queue, and that took too long to wait for: it is there or it is not,
//! and goes out with the next session if it is. So it is given back as if it had not been sent, and
//! the user is told to look before sending it again.

use super::{App, drafts};

pub(super) const MAYBE_SENT: &str =
    "It is not known whether this was sent. Look before you send it again";
/// What is said to be unsure after a crash, of a text, a file or a change.
pub(super) const LAST_MESSAGE: &str = "your last message";

/// [`MAYBE_SENT`] of `what`.
pub(super) fn maybe_sent(what: &str) -> String {
    format!("It is not known whether {what} was sent. Look before you send it again")
}

impl App {
    pub(super) fn on_text_unsure(&mut self, send: u64) {
        let hand = drafts::Hand::Text(send);
        // While the worker crashes, the crash's rescue gives it back with the others.
        if self.worker_crashing {
            let known = self.drafts.is_out(hand);
            self.unsure_after_crash(known, LAST_MESSAGE);
        } else {
            self.give_draft_back(hand, MAYBE_SENT);
        }
    }

    /// For `what` ("your vote"), of which nothing is kept here.
    pub(super) fn on_alone_unsure(&mut self, what: &'static str) {
        if self.worker_crashing {
            self.unsure_after_crash(true, what);
        } else if !self.logged_out {
            self.show_toast(maybe_sent(what));
        }
    }

    /// The end came while the file at `from` was put into the send queue: whether it is there is
    /// not known, and those after it are not. All of them are dealt with as not sent, and the
    /// user is told to look first.
    pub(super) fn on_files_unsure(&mut self, send: u64, from: usize) {
        if self.worker_crashing {
            let known = self.attach.is_out(send);
            self.unsure_after_crash(known, LAST_MESSAGE);
        }
        if from == 0 {
            return self.files_back(send, MAYBE_SENT);
        }
        self.files_partly_back(send, from, from.saturating_add(1), |unsent, count| {
            if unsent == 1 {
                format!(
                    "It is not known whether the last of {count} files was sent. Look before you \
                     attach it again"
                )
            } else {
                format!(
                    "{unsent} of {count} files were not sent, but the first of them may have been. \
                     Look before you attach them again"
                )
            }
        });
    }

    /// `what` may have gone as the worker crashed, which is said with the crash. Not if it is not
    /// `known` here any more, nor to somebody who has logged out.
    pub(super) fn unsure_after_crash(&mut self, known: bool, what: &'static str) {
        if known && !self.logged_out {
            self.crash_unsure.push(what);
        }
    }

    /// What to say after a crash, if something that was being sent then may have gone. Said once.
    pub(super) fn take_crash_unsure(&mut self) -> Option<String> {
        match std::mem::take(&mut self.crash_unsure).as_slice() {
            [] => None,
            [what] => Some(format!(
                "It is not known whether {what} was sent: look before you send it again"
            )),
            more => Some(format!(
                "It is not known whether the last {} things you sent went out: look before you \
                 send them again",
                more.len()
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{Action, Pane};
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};

    fn toast(app: &App) -> &str {
        app.toast.as_ref().map_or("", |(text, _)| text)
    }

    /// The app, and the number of a text that is with the worker.
    fn with_a_text_out() -> (App, u64) {
        let mut app = App::demo();
        let (handle, mut commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.perform(Action::Focus(Pane::Composer));
        app.composer.set_text("on its way");
        app.perform(Action::Send);
        let mut asked = std::iter::from_fn(|| commands.try_recv().ok());
        let send = asked.find_map(|command| match command {
            MatrixCmd::Send { send, .. } => Some(send),
            _ => None,
        });
        (app, send.expect("the text goes to the worker"))
    }

    /// Nothing on the screen would show it.
    #[test]
    fn a_vote_that_was_not_sent_or_may_not_have_been_is_told_after_the_crash() {
        for restarts in [true, false] {
            let (mut app, _) = with_a_text_out();
            app.on_matrix(MatrixEvent::WorkerCrashing);
            app.on_matrix(MatrixEvent::AloneUnsure("your vote"));
            app.on_worker_crashed(restarts);
            let said = "It is not known whether your vote was sent: look before you send it again";
            assert!(toast(&app).contains(said), "{}", toast(&app));

            let (mut app, _) = with_a_text_out();
            // (Somebody writes: a window would take the next key.)
            app.composer.set_text("the next");
            app.on_matrix(MatrixEvent::WorkerCrashing);
            let said = "Could not vote: the connection stopped before it was sent";
            app.on_matrix(MatrixEvent::NotSent(said.to_owned()));
            app.on_worker_crashed(restarts);
            assert_eq!(app.tell_later, [said]);
        }
    }

    #[test]
    fn a_vote_that_may_have_been_sent_says_so() {
        let (mut app, _) = with_a_text_out();
        app.on_matrix(MatrixEvent::AloneUnsure("your vote"));
        let said = "It is not known whether your vote was sent. Look before you send it again";
        assert_eq!(toast(&app), said);
    }

    #[test]
    fn a_crash_counts_what_may_have_gone() {
        let (mut app, send) = with_a_text_out();
        app.on_matrix(MatrixEvent::WorkerCrashing);
        app.on_matrix(MatrixEvent::TextUnsure(send));
        app.on_matrix(MatrixEvent::AloneUnsure("your sticker"));
        app.on_worker_crashed(true);
        let said = "It is not known whether the last 2 things you sent went out: look before you \
                    send them again";
        assert!(toast(&app).contains(said), "{}", toast(&app));
    }

    /// Whoever logged out was asked before; and an answer may be from before that.
    #[test]
    fn nothing_is_unsure_of_what_is_not_here_any_more() {
        let unsure = |send| {
            [
                MatrixEvent::TextUnsure(send),
                MatrixEvent::EditUnsure(send),
                MatrixEvent::FilesUnsure { send, from: 0 },
                MatrixEvent::FilesUnsure { send, from: 1 },
            ]
        };
        let (mut app, send) = with_a_text_out();
        app.on_matrix(MatrixEvent::WorkerCrashing);
        for event in unsure(send + 1) {
            app.on_matrix(event);
        }
        app.on_worker_crashed(true);
        assert!(!toast(&app).contains("not known"), "{}", toast(&app));

        let (mut app, send) = with_a_text_out();
        app.worker_crashing = true;
        app.logged_out = true;
        app.on_text_unsure(send);
        app.on_alone_unsure("your vote");
        assert_eq!(app.take_crash_unsure(), None);
    }
}
