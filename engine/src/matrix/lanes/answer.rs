//! What a piece in a lane tells the app in the end: that it is in the send queue, or why it is not.
//! It is owed from the start, so that no text and no file is lost without a word, also if the
//! session stops or the piece panics.

use matrix_sdk::SendOutsideWasm;

use crate::matrix::{MatrixEvent, MatrixEventTx, Owed};

/// Why something was not sent. (No `Debug`: the words may be the server's.)
pub(in crate::matrix) enum Why {
    /// The session stopped before it came to it.
    Stopped,
    /// It ended while it was written, with the session or by a panic: it may go out all the same.
    Unsure,
    /// Something else, in words for the user.
    Because(String),
}

#[cfg(not(target_family = "wasm"))]
type NotSent = Box<dyn Fn(Why) -> Option<MatrixEvent> + Send>;
#[cfg(target_family = "wasm")]
type NotSent = Box<dyn Fn(Why) -> Option<MatrixEvent>>;

/// What a piece owes the app. Dropped, it says what is owed by then: that the session stopped,
/// if nothing else is known.
pub(in crate::matrix) struct Answer {
    owed: Owed,
    tells: NotSent,
    /// Whether it says that the session stopped, which is not what a panic is told as.
    stopped: bool,
}

impl Answer {
    /// `not_sent` makes the answer for each way not to be sent.
    pub(in crate::matrix) fn new(
        events: MatrixEventTx,
        not_sent: impl Fn(Why) -> MatrixEvent + SendOutsideWasm + 'static,
    ) -> Self {
        Self {
            owed: Owed::new(events, not_sent(Why::Stopped)),
            tells: Box::new(move |why| Some(not_sent(why))),
            stopped: true,
        }
    }

    /// Of something that says by itself what becomes of it.
    pub(in crate::matrix) fn elsewhere(events: MatrixEventTx) -> Self {
        Self {
            owed: Owed::nothing(events),
            tells: Box::new(|_| None),
            stopped: true,
        }
    }

    /// What was owed until now is done, and something else is owed from here on.
    pub(in crate::matrix) fn next(
        &mut self,
        not_sent: impl Fn(Why) -> MatrixEvent + SendOutsideWasm + 'static,
    ) {
        self.tells = Box::new(move |why| Some(not_sent(why)));
        self.not_sent(Why::Stopped);
    }

    pub(in crate::matrix) fn give(mut self, answer: MatrixEvent) {
        self.owe(answer);
    }

    /// It is in the send queue, and there is nothing to be said of it.
    pub(in crate::matrix) fn done(mut self) {
        self.stopped = false;
        self.owed.owe_nothing();
    }

    /// What was to be written was not, after all: it is as it was before [`super::Turn::write`].
    pub(in crate::matrix) fn nothing_written(&mut self) {
        self.not_sent(Why::Stopped);
    }

    /// Not sent, because of `why`, in words for the user.
    pub(in crate::matrix) fn refuse(mut self, why: String) {
        self.not_sent(Why::Because(why));
    }

    /// From here on, it says `answer`.
    pub(in crate::matrix) fn owe(&mut self, answer: MatrixEvent) {
        self.stopped = false;
        self.owed.owe(answer);
    }

    /// From here on, it says that it was not sent because of `why`.
    pub(in crate::matrix) fn not_sent(&mut self, why: Why) {
        self.stopped = matches!(why, Why::Stopped);
        match (self.tells)(why) {
            Some(answer) => self.owed.owe(answer),
            None => self.owed.owe_nothing(),
        }
    }
}

impl Drop for Answer {
    /// A panic while it was made ready: the session goes on, and is not to be blamed.
    fn drop(&mut self) {
        if std::thread::panicking() && self.stopped {
            self.not_sent(Why::Because("unexpected error".to_owned()));
        }
    }
}
