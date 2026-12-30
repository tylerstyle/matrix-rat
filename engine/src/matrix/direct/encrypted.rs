//! Whether a room is encrypted, asked before something goes there. Files are not even made ready
//! before that is known. Of a text the SDK would ask it as it sends it, and if that got no answer,
//! the user would be told that the text may be there.
//!
//! The store knows it of most rooms. Of one that was joined just now the server is asked, and the SDK
//! writes down what it says. So this is behind the door like the sending: nobody asks while the page
//! is paused, and whoever has asked gives up when the write fence goes up.
//!
//! The windows and commands that only want to know it, and send nothing, ask here as well, for the
//! sake of the fence alone ([`Door::encrypted_now`]). `clippy.toml` bans the SDK's methods for it
//! everywhere else.

use std::time::Duration;

use matrix_sdk::Room;

use super::tries::not_through;
use super::{Blocked, Door, GivenUp, PATIENCE};
use crate::logsafe::{self, Why};
use crate::matrix::{manage, requests};

/// Why it is not known whether a room is encrypted, who is in it (`super::members`), or which identity
/// somebody has (`super::identities`).
pub(in crate::matrix) enum Unsaid {
    /// Nothing may go there now, or it was given up.
    Blocked(Blocked),
    /// No answer came in time, or none that says it.
    Late,
    Failed(matrix_sdk::Error),
}

impl Unsaid {
    /// For the user: `what` could not be done because of that.
    pub(in crate::matrix) fn told(self, what: &'static str) -> String {
        match self {
            Self::Blocked(blocked) => not_through(what, blocked),
            Self::Late => requests::late(what),
            Self::Failed(err) => manage::failed(what, &err).could_not(),
        }
    }

    /// For the log.
    pub(in crate::matrix) fn why(&self) -> Why {
        match self {
            Self::Blocked(_) => Why::Word("nothing goes out now"),
            Self::Late => logsafe::TIMED_OUT,
            Self::Failed(err) => logsafe::kind(err),
        }
    }
}

impl Door {
    /// Whether `room` is encrypted, for something that is to go there now: the server gets `limit`
    /// to say it, and the end of a pause is waited for as long as right before the sending.
    pub(in crate::matrix) async fn encrypted(
        &self,
        room: &Room,
        limit: Duration,
    ) -> Result<bool, Unsaid> {
        let mut patience = PATIENCE;
        let goes_on = self.until_it_goes_on(room, &mut patience).await;
        goes_on.map_err(Unsaid::Blocked)?;
        self.ask_whether_encrypted(room, limit).await
    }

    /// The same for what may go there whenever that is ([`Door::opens`]). What the write fence cuts
    /// short is asked again once it is down.
    pub(in crate::matrix) async fn encrypted_whenever(
        &self,
        room: &Room,
        limit: Duration,
    ) -> Result<bool, Unsaid> {
        loop {
            self.opens(room).await.map_err(Unsaid::Blocked)?;
            match self.ask_whether_encrypted(room, limit).await {
                Err(Unsaid::Blocked(Blocked::Fenced)) => {}
                said => return said,
            }
        }
    }

    /// The same for a window or a command that shows it or goes by it: nothing goes there, so
    /// nothing is waited for. What is known is told behind the write fence too, but nobody is asked
    /// there.
    pub(in crate::matrix) async fn encrypted_now(
        &self,
        room: &Room,
        limit: Duration,
    ) -> Result<bool, Unsaid> {
        let known = room.encryption_state();
        if !known.is_unknown() {
            return Ok(known.is_encrypted());
        }
        self.ask_whether_encrypted(room, limit).await
    }

    async fn ask_whether_encrypted(&self, room: &Room, limit: Duration) -> Result<bool, Unsaid> {
        #[expect(clippy::disallowed_methods, reason = "given up at the write fence")]
        let asking = room.latest_encryption_state();
        let (unsaid, why) = match self.send(limit, asking).await {
            Ok(Ok(state)) if !state.is_unknown() => return Ok(state.is_encrypted()),
            Err(GivenUp::Fenced) => return Err(Unsaid::Blocked(Blocked::Fenced)),
            Ok(Ok(_)) | Err(GivenUp::TimedOut) => (Unsaid::Late, logsafe::TIMED_OUT),
            Ok(Err(err)) => {
                let why = logsafe::kind(&err);
                (Unsaid::Failed(err), why)
            }
        };
        tracing::debug!(%why, "could not tell whether a room is encrypted");
        Err(unsaid)
    }
}
