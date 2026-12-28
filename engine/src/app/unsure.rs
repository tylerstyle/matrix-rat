//! What may have been sent, or not. The session ended, or the worker crashed, while something was
//! being written into the send queue, and that took too long to wait for: it is there or it is not,
//! and goes out with the next session if it is. So it is given back as if it had not been sent, and
//! the user is told to look before sending it again.

use super::{App, drafts};

const MAYBE_SENT: &str = "It is not known whether this was sent. Look before you send it again";
/// The same after the worker crashed, when everything that was not sent is back at once.
const CRASH_UNSURE: &str =
    "It is not known whether your last message was sent: look before you send it again";

impl App {
    pub(super) fn on_text_unsure(&mut self, send: u64) {
        // While the worker crashes, the crash's rescue gives it back with the others.
        if self.worker_crashing {
            self.crash_unsure = true;
        } else {
            self.give_draft_back(drafts::Hand::Text(send), MAYBE_SENT);
        }
    }

    /// The end came while the file at `from` was put into the send queue: whether it is there is
    /// not known, and those after it are not. All of them are dealt with as not sent, and the
    /// user is told to look first.
    pub(super) fn on_files_unsure(&mut self, send: u64, from: usize) {
        self.crash_unsure |= self.worker_crashing;
        if from == 0 {
            return self.files_back(send, MAYBE_SENT);
        }
        self.files_partly_back(send, from, |unsent, count| {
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

    /// What to say after a crash, if something that was being sent then may have gone. Said once.
    pub(super) fn take_crash_unsure(&mut self) -> Option<&'static str> {
        std::mem::take(&mut self.crash_unsure).then_some(CRASH_UNSURE)
    }
}
