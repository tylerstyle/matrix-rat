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
    /// Whether the app keeps nothing of what is sent until it hears this ([`Self::alone`]).
    alone: bool,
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
            alone: false,
        }
    }

    /// The app keeps nothing of what is sent, a sticker or a vote for example, and does not know
    /// that it is on its way: that has to be asked here ([`super::Lanes::alone_waits`]).
    pub(in crate::matrix) fn alone(mut self) -> Self {
        self.alone = true;
        self
    }

    pub(super) fn is_alone(&self) -> bool {
        self.alone
    }

    /// Of something that says by itself what becomes of it.
    pub(in crate::matrix) fn elsewhere(events: MatrixEventTx) -> Self {
        Self {
            owed: Owed::nothing(events),
            tells: Box::new(|_| None),
            stopped: true,
            alone: false,
        }
    }

    /// [`Self::elsewhere`], but for one thing that is known here first: that it is not known
    /// whether it was sent, which is `unsure`.
    pub(in crate::matrix) fn elsewhere_or(
        events: MatrixEventTx,
        unsure: impl Fn() -> MatrixEvent + SendOutsideWasm + 'static,
    ) -> Self {
        let mut answer = Self::elsewhere(events);
        answer.tells = Box::new(move |why| matches!(why, Why::Unsure).then(&unsure));
        answer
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
        self.owes_nothing();
    }

    /// It is in the store, and what becomes of it is still to be said. If nobody does, because the
    /// session stops, there is nothing to say.
    pub(in crate::matrix) fn owes_nothing(&mut self) {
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
