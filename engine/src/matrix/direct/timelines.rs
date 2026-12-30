//! Opening a timeline. This is the one place that has the SDK do it: `clippy.toml` bans its methods
//! everywhere else.
//!
//! As it opens one, the SDK asks the server whether the room is encrypted where its store does not say
//! so, as of a room that was only just joined, and writes the answer down. A page that has given its
//! stores to another one may still wait for that answer. So of such a room no timeline is opened while
//! the write fence is up, and one that is not open yet when the fence goes up is given up: that ends the
//! question too. Of any other room nothing is asked, and its timeline opens as ever.
//!
//! A question that is dropped gets no answer after that, as the fence is looked at before it is asked to
//! go on. An answer from before the fence can be in the middle of being written: that is one
//! transaction, which is taken back if it is not through. A timeline that is not open yet is nobody's,
//! and is dropped as well when the user leaves the room before it is there.
//!
//! What the SDK keeps of a room's messages is not looked after here.

use matrix_sdk::Room;
use matrix_sdk_ui::timeline::{self, Timeline, TimelineBuilder};

use super::{Blocked, Door};

impl Door {
    /// Opens the timeline of `room` that `builder` describes. One that the write fence keeps from being
    /// opened is opened once that is down.
    pub(in crate::matrix) async fn open_timeline(
        &self,
        room: &Room,
        builder: impl Fn() -> TimelineBuilder,
    ) -> Result<Timeline, timeline::Error> {
        loop {
            #[expect(clippy::disallowed_methods, reason = "given up at the write fence")]
            let opening = builder().build();
            // On the heap: the SDK's build is a future of some 13 KB, which every command that waits
            // for a timeline would carry otherwise, in its own future and, in a build without
            // optimisation, again on the stack for each place in `Timelines::handle` that waits (see
            // `the_futures_of_handling_a_command_stay_small`).
            match self.unless_fenced(room, Box::pin(opening)).await {
                Ok(opened) => return opened,
                Err(_) => self.while_fenced().await,
            }
        }
    }

    /// `opening` a timeline of `room` for somebody who cannot wait for the end of the write fence, as the
    /// worker's loop, or who can ask for it again: it is given up at the fence.
    pub(in crate::matrix) async fn unless_fenced<T>(
        &self,
        room: &Room,
        opening: impl Future<Output = T>,
    ) -> Result<T, Blocked> {
        if !room.encryption_state().is_unknown() {
            return Ok(opening.await);
        }
        tokio::select! {
            // The fence first, as in [`Door::send`].
            biased;
            () = self.0.outbox.until_fenced() => Err(Blocked::Fenced),
            opened = opening => Ok(opened),
        }
    }
}
