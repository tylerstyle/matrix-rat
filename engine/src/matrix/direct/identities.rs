//! Which identity somebody has now, and which devices, asked of the server. This is the one place that
//! has the SDK do it: `clippy.toml` bans its method everywhere else.
//!
//! The SDK writes the answer into its store, and everybody goes by that from then on. A page that has
//! given its stores to another one may still wait for such an answer, and by the time it comes the
//! other page may have a newer one. So nobody asks while the write fence is up, and whoever has asked
//! gives up when it goes up.
//!
//! Then the SDK's question is dropped. It gets no answer after that, as the fence is looked at before
//! it is asked to go on ([`Door::send`]). An answer that came before the fence can be in the middle of
//! being written: that is one transaction for the whole of it, which is taken back if it is not
//! through. What the SDK works out from an answer once it is written (how this device stands, say) is left
//! out then, as it is where the time for one is over.
//!
//! Nothing goes out here, so no pause is waited for either.

use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::encryption::identities::UserIdentity;
use matrix_sdk::ruma::UserId;

use super::{Blocked, Door, GivenUp, Unsaid};
#[cfg(test)]
use crate::logsafe::Why;

impl Door {
    /// Has the store know the identity and the devices that `user` has now, for which the server gets
    /// `limit`. The identity is returned (`None`: they have none).
    pub(in crate::matrix) async fn ask_for_identity(
        &self,
        client: &Client,
        user: &UserId,
        limit: Duration,
    ) -> Result<Option<UserIdentity>, Unsaid> {
        let keys = client.encryption();
        #[expect(clippy::disallowed_methods, reason = "given up at the write fence")]
        let asking = keys.request_user_identity(user);
        // (On the heap: it is asked from deep within other work.)
        match self.send(limit, Box::pin(asking)).await {
            Ok(answered) => answered.map_err(Unsaid::Failed),
            Err(GivenUp::Fenced) => Err(Unsaid::Blocked(Blocked::Fenced)),
            Err(GivenUp::TimedOut) => Err(Unsaid::Late),
        }
    }

    /// The same for an answer that is missed as long as it is not there: what the write fence cuts
    /// short is asked again once it is down.
    pub(in crate::matrix) async fn ask_for_identity_whenever(
        &self,
        client: &Client,
        user: &UserId,
        limit: Duration,
    ) -> Result<Option<UserIdentity>, Unsaid> {
        loop {
            match self.ask_for_identity(client, user, limit).await {
                Err(Unsaid::Blocked(Blocked::Fenced)) => self.while_fenced().await,
                answered => return answered,
            }
        }
    }
}

/// The same for a test whose stores are nobody else's.
#[cfg(test)]
pub(in crate::matrix) async fn identity_now(
    client: &Client,
    user: &UserId,
) -> Result<Option<UserIdentity>, Why> {
    let door = Door::default();
    let asked = door.ask_for_identity(client, user, Duration::from_secs(30));
    asked.await.map_err(|unsaid| unsaid.why())
}
