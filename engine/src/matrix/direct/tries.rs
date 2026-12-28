//! A forwarded message, or the end of a poll, on its way past the send queue ([`super`]): what the
//! user is told if it fails, and what a second try needs then.
//!
//! No answer does not mean that nothing arrived. The server knows a message by its number (the
//! transaction id) and takes a second one with the same number for the first. So the app keeps the
//! number of a try until the server has taken it or has clearly refused it
//! ([`MatrixEvent::TryEnded`]), and hands it in with the next one (`app::direct_retry`). Also where
//! the message cannot have arrived: the number does no harm then.

use std::fmt;
use std::time::Duration;

use matrix_sdk::Room;
use matrix_sdk::ruma::{OwnedTransactionId, TransactionId};

use super::{Blocked, Door, GivenUp, PATIENCE};
use crate::logsafe;
use crate::matrix::{MatrixEvent, MatrixEventTx, manage, requests};

/// What the user sends past the queue, and may try again.
#[derive(Clone, PartialEq, Eq)]
pub enum DirectSend {
    Forward {
        from_room_id: String,
        event_id: String,
        to_room_id: String,
    },
    PollEnd {
        room_id: String,
        poll_event_id: String,
    },
}

/// Hand-written: it holds ids.
impl fmt::Debug for DirectSend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Forward { .. } => "Forward",
            Self::PollEnd { .. } => "PollEnd",
        })
    }
}

/// A try of it, and the number (the transaction id) that it had. The server takes a second one with
/// the same number for the first, and it is there once.
#[derive(Clone)]
pub struct Attempt {
    pub send: DirectSend,
    pub number: String,
}

/// Hand-written: as [`DirectSend`]'s, and the number is nobody's business.
impl fmt::Debug for Attempt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Attempt").field(&self.send).finish()
    }
}

/// One try as the worker makes it.
#[derive(Clone)]
pub(in crate::matrix) struct Try(Attempt);

impl Try {
    /// With the `number` of an earlier try that is still open, or else a new one.
    pub(in crate::matrix) fn new(send: DirectSend, number: Option<String>) -> Self {
        let number = number.unwrap_or_else(|| TransactionId::new().to_string());
        Self(Attempt { send, number })
    }

    pub(in crate::matrix) fn way(&self, door: &Door) -> Way {
        Way {
            door: door.clone(),
            number: self.0.number.as_str().into(),
        }
    }

    /// Tells the app how it ended. If it failed: what the user is told, which goes out after that.
    pub(in crate::matrix) fn ended(
        self,
        ended: Result<(), NotSent>,
        events: &MatrixEventTx,
    ) -> Result<(), String> {
        let refused = |not_sent: &NotSent| not_sent.reached == Reached::Refused;
        let open = ended.as_ref().is_err_and(|not_sent| !refused(not_sent));
        let attempt = self.0;
        let _ = events.send(MatrixEvent::TryEnded { attempt, open });
        ended.map_err(|not_sent| not_sent.text)
    }
}

/// Whether what did not go out as it should have reached the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::matrix) enum Reached {
    Never,
    /// It did, and the server did not take it.
    Refused,
    Perhaps,
}

/// Why something did not go out, or may not have.
pub(in crate::matrix) struct NotSent {
    /// For the user, a whole sentence.
    pub(in crate::matrix) text: String,
    pub(in crate::matrix) reached: Reached,
}

impl NotSent {
    /// `what` could not be done, or perhaps it is `done`: that is how the server's answer, or the
    /// want of one, reads.
    fn failed(what: &'static str, done: &'static str, err: &matrix_sdk::Error) -> Self {
        let why = logsafe::kind(err);
        let reached = match why {
            // It wants to be asked later, and has not looked at what was sent.
            logsafe::Why::Http { status: 429, .. } => Reached::Never,
            // It waited for the rest of the request, or says so.
            logsafe::Why::Http { status: 408, .. } => Reached::Perhaps,
            logsafe::Why::Http {
                status: 400..=499, ..
            } => Reached::Refused,
            logsafe::Why::Http { .. } | logsafe::UNREADABLE_ANSWER => Reached::Perhaps,
            logsafe::PLAIN_HTTP => Reached::Never,
            // Also where there was no connection: the SDK tries twice, and says only how the
            // second try failed.
            logsafe::Why::Network(_) => Reached::Perhaps,
            logsafe::Why::Io(_) | logsafe::Why::Word(_) if why.timed_out() => Reached::Perhaps,
            logsafe::Why::Io(_) | logsafe::Why::Word(_) => Reached::Never,
        };
        let text = if reached == Reached::Perhaps {
            tracing::warn!(%why, "it is not known whether {done}");
            let why = if why.timed_out() {
                requests::TOO_SLOW.to_owned()
            } else if why == logsafe::UNREADABLE_ANSWER {
                "the answer of the server cannot be read".to_owned()
            } else {
                manage::explain(err)
            };
            format!("It is not known whether {done}: {why}")
        } else {
            manage::failed(what, err).could_not()
        };
        Self { text, reached }
    }
}

/// Words for what was never on its way.
impl From<String> for NotSent {
    fn from(text: String) -> Self {
        Self {
            text,
            reached: Reached::Never,
        }
    }
}

impl From<&str> for NotSent {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

/// Hand-written: the text may hold the server's words.
impl fmt::Debug for NotSent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NotSent")
            .field("reached", &self.reached)
            .finish_non_exhaustive()
    }
}

/// The way out for one try: the door, and the number that it goes out with.
#[derive(Clone)]
pub(in crate::matrix) struct Way {
    pub(in crate::matrix) door: Door,
    pub(in crate::matrix) number: OwnedTransactionId,
}

impl Way {
    /// Whether to begin with what comes before the sending: nothing is fetched or prepared for what
    /// could not go to `room` in the end. (A pause may be over by then.) `what` could not be done.
    pub(in crate::matrix) fn begins(&self, room: &Room, what: &'static str) -> Result<(), String> {
        let begins = self.door.check_begin(room);
        begins.map_err(|blocked| not_through(what, blocked))
    }

    /// Has `asking` answered, which has to be known before something is sent to `room`: within
    /// `limit`, and not once the write fence is up. Nothing was sent if that comes to nothing.
    pub(in crate::matrix) async fn ask<T>(
        &self,
        room: &Room,
        limit: Duration,
        what: &'static str,
        asking: impl Future<Output = T>,
    ) -> Result<T, String> {
        self.begins(room, what)?;
        let asked = self.door.send(limit, asking).await;
        asked.map_err(|given_up| match given_up {
            GivenUp::TimedOut => requests::late(what),
            GivenUp::Fenced => not_through(what, Blocked::Fenced),
        })
    }

    /// Has `sending` go out in `room` once it may, within `limit` from then on. `what` is what could
    /// not be done otherwise, `done` what may have been.
    pub(in crate::matrix) async fn send<T>(
        &self,
        room: &Room,
        limit: Duration,
        what: &'static str,
        done: &'static str,
        sending: impl IntoFuture<Output = matrix_sdk::Result<T>>,
    ) -> Result<(), NotSent> {
        // Otherwise the SDK asks for it as it sends, and where it gets no answer to that, it could
        // not be told from a message that may be there.
        let encrypted = room.latest_encryption_state();
        let encrypted = self.ask(room, requests::STEP, what, encrypted).await?;
        encrypted.map_err(|err| manage::failed(what, &err).could_not())?;
        let open = self.door.before_direct(room, PATIENCE).await;
        open.map_err(|blocked| not_through(what, blocked))?;
        match self.door.send(limit, sending.into_future()).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(err)) => Err(NotSent::failed(what, done, &err)),
            Err(given_up) => Err(NotSent {
                text: given_up.in_words(done),
                reached: Reached::Perhaps,
            }),
        }
    }
}

/// For the user, of something that the door did not let out.
fn not_through(what: &'static str, blocked: Blocked) -> String {
    tracing::warn!(?blocked, "could not {what}");
    format!("Could not {what}: {blocked}")
}
