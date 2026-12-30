//! Opening a timeline. This is the one place that has the SDK do it: `clippy.toml` bans its methods
//! everywhere else.
//!
//! As it opens one, the SDK asks the server whether the room is encrypted where its store does not say
//! so, as of a room that was only just joined, and writes the answer down. A thread it writes into the
//! list that it keeps of them. So no timeline is opened while the write fence is up, and one that is not
//! open yet when the fence goes up is given up: that ends the question too. (What the fence is for
//! beside the gate in front of the databases is in `matrix::fence`.)
//!
//! A question that is dropped gets no answer after that, as the fence is looked at before it is asked to
//! go on. A timeline that is not open yet is nobody's, and is dropped as well when the user leaves the
//! room before it is there.
//!
//! One at a message is different ([`Door::open_timeline_at`]). The SDK asks for the messages around it,
//! after what it asks for any other, and keeps them for this timeline alone and in memory. If that is cut
//! short, it is left with the place for them and without the messages, and refuses to open this message
//! for the rest of the session. So this is waited for once it has begun, also behind the fence.
//!
//! What a timeline does once it is open is not looked after here.

use matrix_sdk::Room;
use matrix_sdk_ui::timeline::{self, Timeline, TimelineBuilder};

use super::{Blocked, Door};

impl Door {
    /// Opens the timeline that `builder` describes. One that the write fence keeps from being opened is
    /// opened once that is down.
    pub(in crate::matrix) async fn open_timeline(
        &self,
        builder: impl Fn() -> TimelineBuilder,
    ) -> Result<Timeline, timeline::Error> {
        let opens = || {
            #[expect(clippy::disallowed_methods, reason = "given up at the write fence")]
            let opening = builder().build();
            // On the heap: the SDK's build is a future of some 13 KB, which every command that waits
            // for a timeline would carry otherwise, in its own future and, in a build without
            // optimisation, again on the stack for each place in `Timelines::handle` that waits (see
            // `the_futures_of_handling_a_command_stay_small`).
            Box::pin(opening)
        };
        loop {
            match self.unless_fenced(&opens).await {
                Ok(opened) => return opened,
                Err(_) => self.while_fenced().await,
            }
        }
    }

    /// Opens the timeline that `builder` describes, which is at one of the messages of `room`, for
    /// somebody who can ask for it again: while the write fence is up it is not begun.
    pub(in crate::matrix) async fn open_timeline_at(
        &self,
        room: &Room,
        builder: impl Fn() -> TimelineBuilder,
    ) -> Result<Result<Timeline, timeline::Error>, Blocked> {
        while !self.is_fenced() {
            #[expect(clippy::disallowed_methods, reason = "given up at the write fence")]
            let opening = builder().build();
            // (On the heap, as above.)
            let mut opening = Box::pin(opening);
            tokio::select! {
                // The fence first, as in [`Door::send`].
                biased;
                () = self.0.outbox.until_fenced() => {}
                opened = &mut opening => return Ok(opened),
            }
            if !room.encryption_state().is_unknown() {
                return Ok(opening.await);
            }
        }
        Err(Blocked::Fenced)
    }
}
