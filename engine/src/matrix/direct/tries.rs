//! A forwarded message, or the end of a poll, on its way past the send queue ([`super`]): what the
//! user is told if it fails, and what a second try needs then.
//!
//! No answer does not mean that nothing arrived. The server knows a message by its number (the
//! transaction id) and takes a second one with the same number for the first. So if a try is left
//! open, the app is given its number ([`MatrixEvent::MayBeThere`]) and hands it in with the next one
//! (`app::direct_retry`). If the server said no, nothing is open, and the next try is a new message.

use std::fmt;
use std::time::Duration;

use matrix_sdk::Room;
use matrix_sdk::ruma::{OwnedTransactionId, TransactionId};

use super::{Door, PATIENCE};
use crate::matrix::{MatrixEvent, MatrixEventTx, manage, requests};
use crate::{logsafe, rt};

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
pub(in crate::matrix) struct Try {
    attempt: Attempt,
    /// It is a second one: the server may have the first.
    second: bool,
}

impl Try {
    /// With the `number` of an earlier try that is still open, or else a new one.
    pub(in crate::matrix) fn new(send: DirectSend, number: Option<String>) -> Self {
        let second = number.is_some();
        let number = number.unwrap_or_else(|| TransactionId::new().to_string());
        Self {
            attempt: Attempt { send, number },
            second,
        }
    }

    pub(in crate::matrix) fn way(&self, door: &Door) -> Way {
        Way {
            door: door.clone(),
            number: self.attempt.number.as_str().into(),
        }
    }

    /// What the user is told of it as it failed. The app is told to keep the number if this try or
    /// the one before it may be at the server all the same.
    pub(in crate::matrix) fn failed(self, not_sent: NotSent, events: &MatrixEventTx) -> String {
        let open = match not_sent.reached {
            Reached::Perhaps => true,
            Reached::Never => self.second,
            Reached::Refused => false,
        };
        if open {
            let _ = events.send(MatrixEvent::MayBeThere(self.attempt));
        }
        not_sent.text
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
            logsafe::Why::Http { status, .. } if status < 500 => Reached::Refused,
            logsafe::Why::Http { .. } => Reached::Perhaps,
            logsafe::PLAIN_HTTP => Reached::Never,
            // Also where there was no connection: the SDK tries twice, and says only how the
            // second try failed.
            logsafe::Why::Network(_) => Reached::Perhaps,
            logsafe::Why::Io(_) | logsafe::Why::Word(_) if why.timed_out() => Reached::Perhaps,
            logsafe::Why::Io(_) | logsafe::Why::Word(_) => Reached::Never,
        };
        let text = if reached == Reached::Perhaps && why != logsafe::NO_CONNECTION {
            tracing::warn!(%why, "it is not known whether {done}");
            let why = match why.timed_out() {
                true => requests::TOO_SLOW.to_owned(),
                false => manage::explain(err),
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
        match rt::timeout(requests::STEP, room.latest_encryption_state()).await {
            Ok(Ok(_)) => {}
            Ok(Err(err)) => return Err(manage::failed(what, &err).could_not().into()),
            Err(_) => return Err(requests::late(what).into()),
        }
        if let Err(blocked) = self.door.before_direct(room, PATIENCE).await {
            tracing::warn!(?blocked, "could not {what}");
            return Err(format!("Could not {what}: {blocked}").into());
        }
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
