//! Which identity somebody has, and whether it is still the one that was known here.
//!
//! The keys to past messages go to the devices that a person's identity vouches for. So the server
//! is asked which one they have now ([`standing`]). If it is another one than before, if the user
//! had verified them and that no longer holds, or if nobody can say, that is a [`Doubt`]: the user
//! hears of it first, and nothing is sent until they have said so.

use std::time::Duration;

use matrix_sdk::Room;
use matrix_sdk::encryption::identities::UserIdentity;
use matrix_sdk::ruma::UserId;
use matrix_sdk_base::crypto::CryptoStoreError;

use super::LOOK;
use crate::matrix::direct::Door;

/// Which identity someone has, by its public key: enough to tell it from another one.
#[derive(Clone, PartialEq, Eq)]
pub struct IdentityKey(pub(super) String);

/// Hand-written: a key says whose it is.
impl std::fmt::Debug for IdentityKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("IdentityKey")
    }
}

#[cfg(test)]
impl IdentityKey {
    pub fn for_test(key: &str) -> Self {
        Self(key.to_owned())
    }
}

/// Why someone is not sent the keys to past messages before the user has said so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Doubt {
    /// They have another identity (this one) than the one known here, and it was neither
    /// accepted nor verified since: what the app marks as changed.
    Changed(IdentityKey),
    /// The user had verified them, and that no longer holds, as either of the two has another
    /// identity now. The SDK sends them no keys, whatever the user says.
    NoLongerVerified,
    /// The server did not say in time which identity they have now, or the store here does
    /// not say whether it is another one than before.
    Unchecked,
}

impl Doubt {
    /// In words for the user, the most important ones first: a small screen may have room
    /// for no more.
    pub fn reason(&self) -> &'static str {
        match self {
            Self::Changed(_) => {
                "Identity changed: ask them. Most people reset it themselves. Make sure before you \
                 share past messages."
            }
            // Either will do for it, and which one it was is not known here.
            Self::NoLongerVerified => {
                "No longer verified. Their identity or yours changed: verify them again, or \
                 withdraw the verification in their User info, to share past messages."
            }
            Self::Unchecked => {
                "Identity not checked. Past messages are not shared unless you turn sharing on."
            }
        }
    }

    /// The least of [`Self::reason`] that says what it is about: its first sentence.
    pub fn headline(&self) -> &'static str {
        let reason = self.reason();
        let end = reason.find('.').map_or(reason.len(), |at| at + 1);
        reason.get(..end).unwrap_or(reason)
    }
}

/// What is known here of someone's identity.
#[derive(Default)]
pub(super) struct Standing {
    /// Which one they have; none if they were never met, or have none.
    pub(super) key: Option<IdentityKey>,
    pub(super) doubt: Option<Doubt>,
}

pub(super) fn key_of(identity: &UserIdentity) -> IdentityKey {
    let key = identity.master_key().get_first_key();
    IdentityKey(key.map_or_else(String::new, |key| key.to_base64()))
}

/// Someone's identity as the store has it, by the same rules as the mark in their details
/// and the warning above a room.
pub(super) async fn known(room: &Room, user: &UserId) -> Result<Standing, CryptoStoreError> {
    let client = room.client();
    let Some(identity) = client.encryption().get_user_identity(user).await? else {
        return Ok(Standing::default());
    };
    let key = key_of(&identity);
    let doubt = if identity.has_verification_violation() {
        Some(Doubt::NoLongerVerified)
    } else {
        match crate::matrix::identity::changed_unaccepted(&client, user).await {
            Some(true) => Some(Doubt::Changed(key.clone())),
            Some(false) => None,
            // Nothing here says that it did not change.
            None => Some(Doubt::Unchecked),
        }
    };
    Ok(Standing {
        key: Some(key),
        doubt,
    })
}

/// [`known`], after the server was asked for the identity `user` has now; it gets `limit`
/// to answer. While the write fence of `door` is up nobody asks, and the identity is not checked.
///
/// Somebody never met is not asked about: there is nothing to compare theirs with, and the
/// SDK gets it before it sends them anything.
///
/// A server that answers at once that it cannot reach the person's own server counts as an
/// answer: the SDK keeps that part to itself. Then the identity known here stands, and the
/// keys go to that one's devices, if to any.
pub(super) async fn standing(room: &Room, door: &Door, user: &UserId, limit: Duration) -> Standing {
    let unchecked = |err: &CryptoStoreError| {
        tracing::debug!(why = %crate::logsafe::kind(err), "could not read a person's identity");
        Standing {
            key: None,
            doubt: Some(Doubt::Unchecked),
        }
    };
    match known(room, user).await {
        Ok(before) if before.key.is_none() => return before,
        Ok(_) => {}
        Err(err) => return unchecked(&err),
    }
    let asked = door.ask_for_identity(&room.client(), user, limit).await;
    let why = asked.err().map(|unsaid| unsaid.why());
    let mut now = match known(room, user).await {
        Ok(now) => now,
        Err(err) => return unchecked(&err),
    };
    if let Some(why) = why {
        tracing::debug!(%why, "could not ask for a person's identity");
        // A change that is known already is the more important thing to say.
        now.doubt.get_or_insert(Doubt::Unchecked);
    }
    now
}

/// What there is to tell the user before `user_id` is sent the keys to the past of `room`.
pub(in crate::matrix) async fn doubt(room: &Room, door: &Door, user_id: &str) -> Option<Doubt> {
    // What is not a user ID is said when it is invited.
    let user = UserId::parse(user_id).ok()?;
    standing(room, door, &user, LOOK).await.doubt
}

#[cfg(test)]
mod tests;
