//! Who is in a room, loaded from the server into the store. This is the one place that has the SDK
//! do it: `clippy.toml` bans its methods that load the list everywhere else.
//!
//! The SDK puts the server's list in the place of the stored one, all of it, and whoever sends the
//! next message in the room takes from there who gets its key. A page that has given its stores to
//! another one may still wait for such a list. It is an old one when it comes: it would put somebody
//! back who has left since, and they would get the key of what the other page sends. So nobody asks
//! while the write fence is up, and whoever has asked gives up when it goes up, before the SDK has
//! the answer.
//!
//! Nothing goes out here, so nothing else is waited for: no pause, no room list and no devices.

use std::time::Duration;

use matrix_sdk::Room;

use super::{Blocked, Door, GivenUp, Unsaid, may_be_encrypted};
use crate::rt;

/// How many lists are loaded at once for what is about to go out: after an outage that may be in many
/// rooms.
pub(super) const AT_ONCE: usize = 8;

impl Door {
    /// Sees to it that what goes out next in `room` is for everybody who is in there
    /// (`LateMembers::see_to`), and has the list loaded if it is not whole then. The SDK would do that,
    /// too, but only as it encrypts the message, and nothing stops it at the write fence there. That is
    /// what happens still if the list does not come within `limit`.
    ///
    /// While nothing may go out nothing is loaded for it, and nobody stands in line. Then this ends at
    /// once and says why: whoever wants to know has to ask again.
    pub(in crate::matrix) async fn see_to_the_members(
        &self,
        room: &Room,
        number: u64,
        blind: bool,
        limit: Duration,
    ) -> Result<(), Blocked> {
        self.check_session()?;
        // (To its end: it notes for which number it has done so.)
        self.0.late_members.see_to(room, number, blind).await;
        if may_be_encrypted(room) && !room.are_members_synced() {
            let loading = async {
                let _place = self.0.lists.acquire().await;
                self.load_members(room, limit).await
            };
            tokio::select! {
                biased;
                why = self.stops() => return Err(why),
                loaded = rt::timeout(limit, Box::pin(loading)) => {
                    if let Ok(Err(Unsaid::Blocked(why))) = loaded {
                        return Err(why);
                    }
                    // (If it failed the SDK asks once more, and the message says what is wrong.)
                }
            }
        }
        Ok(())
    }

    /// Has the store know who is in `room`: `members_no_sync` and `get_member_no_sync` tell it then.
    /// The server is only asked where the stored list is not whole, and gets `limit` to answer.
    pub(in crate::matrix) async fn load_members(
        &self,
        room: &Room,
        limit: Duration,
    ) -> Result<(), Unsaid> {
        if room.are_members_synced() {
            return Ok(());
        }
        #[expect(clippy::disallowed_methods, reason = "given up at the write fence")]
        let loading = room.sync_members();
        match self.send(limit, loading).await {
            Ok(loaded) => loaded.map_err(Unsaid::Failed),
            Err(GivenUp::Fenced) => Err(Unsaid::Blocked(Blocked::Fenced)),
            Err(GivenUp::TimedOut) => Err(Unsaid::Late),
        }
    }

    /// The same for a list that is missed as long as it is not there: what the write fence cuts
    /// short is asked again once it is down.
    pub(in crate::matrix) async fn load_members_whenever(
        &self,
        room: &Room,
        limit: Duration,
    ) -> Result<(), Unsaid> {
        loop {
            match self.load_members(room, limit).await {
                Err(Unsaid::Blocked(Blocked::Fenced)) => self.while_fenced().await,
                loaded => return loaded,
            }
        }
    }

    /// Does `work`, in the course of which the SDK loads the members of a room by itself. If the
    /// write fence cuts it short, it begins anew once the fence is down.
    pub(in crate::matrix) async fn anew_after_the_fence<W: Future<Output = ()>>(
        &self,
        work: impl Fn() -> W,
    ) {
        loop {
            tokio::select! {
                // The fence first, as in [`Door::send`].
                biased;
                () = self.0.outbox.until_fenced() => {}
                () = work() => return,
            }
            self.while_fenced().await;
        }
    }

    async fn while_fenced(&self) {
        self.0.outbox.while_fenced().await;
    }
}
