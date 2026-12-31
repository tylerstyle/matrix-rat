//! The answer that sending owes the app ([`Owed`]): a message or a file whose work is stopped
//! half-way is answered as not sent. (Work that owes an answer only while its session lasts uses
//! `answer.rs`, which says nothing when it is stopped.)

use super::MatrixEvent;

/// The answer a piece of work owes the UI, given once, as it ends: the one last named with
/// [`Self::owe`], or, if none was (the session stopped the work, or it was dropped), the one
/// it was made with. So a message or a file whose task is stopped half-way is still answered
/// as not sent, and its text goes back to its conversation instead of waiting for an
/// answer that never comes. The channel counts the answers owed, so that a crash is
/// told only after those of the work it stopped ([`super::MatrixEventTx::answers_owed`]).
pub(super) struct Owed {
    events: crate::matrix::MatrixEventTx,
    owed: Option<MatrixEvent>,
}

impl Owed {
    pub(super) fn new(events: crate::matrix::MatrixEventTx, if_stopped: MatrixEvent) -> Self {
        events.answer_owed();
        Self {
            events,
            owed: Some(if_stopped),
        }
    }

    /// Of something that says by itself what becomes of it: it is only counted.
    pub(super) fn nothing(events: crate::matrix::MatrixEventTx) -> Self {
        events.answer_owed();
        Self { events, owed: None }
    }

    /// From here on, stopping the work answers nothing.
    pub(super) fn owe_nothing(&mut self) {
        self.owed = None;
    }

    /// From here on, stopping the work answers with `answer`.
    pub(super) fn owe(&mut self, answer: MatrixEvent) {
        self.owed = Some(answer);
    }
}

impl Drop for Owed {
    fn drop(&mut self) {
        if let Some(answer) = self.owed.take() {
            let _ = self.events.send(answer);
        }
        self.events.answer_given();
    }
}

/// What a message or files stopped half-way are answered with.
pub(super) const STOPPED: &str = "The connection stopped before it was sent";
