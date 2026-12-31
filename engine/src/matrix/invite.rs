//! Inviting someone to a room, and what they are given of the room's past.
//!
//! In an encrypted room whose history is open to new members, the SDK's own
//! `Room::invite_user_by_id` sends the invited person the keys to the past messages
//! (MSC4268), without a word: it fetches all of the room's keys from the backup, uploads
//! them as an encrypted file, tells the person's verified devices where it is, and only
//! then invites. If any of it fails, there is no invitation. So whether to share is asked
//! first ([`past_messages`]), the user decides, and an invitation without the past goes out
//! by a request of our own ([`invite_alone`]).
//!
//! The keys go to the devices that the person's identity vouches for. So before they do,
//! that identity is looked at as the server has it now ([`standing`]): if it is not the one
//! known here, or that cannot be told, nothing is sent until the user has said so
//! ([`Doubt`]). The SDK asks for the person's keys once more right before it sends: what
//! that brings is watched, and another identity stops it before anything goes out
//! ([`watched`]). It is looked at once more afterwards ([`PastShared::Changed`]).
//!
//! The SDK's switch for this (`with_enable_share_history_on_invite`) stays on: it is the
//! same one that has us take the keys others send along with their invitations.
//!
//! Here is [`invite()`], which goes through these steps; read it first. What it needs for them:
//!
//! | File | Holds |
//! |---|---|
//! | `invite/past.rs` | what a room shows of its past, and whether the keys went to anybody |
//! | `invite/doubts.rs` | which identity somebody has, and whether it is still the one known here |
//! | `invite/watching.rs` | an identity that changes while the keys are on their way |
//! | `invite/failures.rs` | which step failed, and what the user is told |
//! | `invite/joining.rs` | the other side: accepting an invitation |

mod doubts;
mod failures;
mod joining;
mod past;
mod watching;

use std::time::Duration;

use doubts::standing;
use failures::{Invitation, Stopped, may_be_done, not_shared, stopped_at, without_stop};
use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::api::client::membership::invite_user::v3::{
    InvitationRecipient, InviteUserId, Request as InviteRequest,
};
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::{Client, Room};
use past::given;
use watching::{Watched, watched};

use super::direct::Door;
use super::manage::{failed, room};
use super::on_server::{self, NoState};
use super::reason::explain;
use crate::rt;

pub use doubts::Doubt;
#[cfg(test)]
pub use doubts::IdentityKey;
pub(super) use doubts::doubt;
pub(super) use failures::Asked;
pub use failures::InviteFailed;
pub(super) use joining::{join, went_in};
pub(super) use past::past_messages;

/// How long it may take to find out what a room shows of its past. Everything is in the
/// store, except in a room whose encryption is not known yet: there the server is asked.
/// The server gets as long to say what a person's identity is.
pub const LOOK: Duration = Duration::from_secs(10);

/// What someone invited to a room can read of what was written before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PastMessages {
    /// Encrypted, with a history open to new members: they can read it if they are sent
    /// the keys, which is the user's choice.
    Shareable,
    /// Not encrypted, with a history open to new members: they read it anyway.
    Open,
    /// The room shows them what comes after their invitation.
    FromInvite,
    /// The room shows them what comes after they join.
    FromJoin,
    /// The keys would be the user's to share, but the account has no cross-signing, without
    /// which nobody could tell that they come from the user.
    NoCrossSigning,
    /// The same, but this device is not verified: the SDK shares from verified devices
    /// only, and fails the whole invitation on any other.
    Unverified,
    /// It could not be found out.
    Unknown,
}

/// What became of the past messages with an invitation that went out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PastShared {
    /// The person's devices were sent the keys.
    Given,
    /// They were to be, but the person has no verified device, and others get none.
    NoVerifiedDevice,
    /// They were sent, but it could not be seen whether the person has such a device.
    Unsure,
    /// They were sent, and the person's identity changed after it was looked at.
    Changed,
    /// Nothing was sent: not wanted, or not possible in this room.
    No,
}

/// Invites `user_id`, with the keys to past messages if `share` and if the room is one
/// where they can be shared.
///
/// `despite`: what the user was told about the person and wants to share all the same. Any
/// other doubt there is now stops the invitation before anything is sent.
///
/// `budget` is for an invitation alone. Sharing has none of ours: the invitation is its
/// last step, so giving up on it half-way could leave someone with the keys and no
/// invitation. The SDK bounds each request of it by itself (an upload by its size); in the
/// browser, which bounds none, the user can close the popup and it goes on.
///
/// The server can take an invitation and its answer be lost. So before it is said that
/// nobody was invited, the server is asked whether they are, unless it refused.
#[allow(clippy::too_many_arguments)]
pub(super) async fn invite(
    client: &Client,
    door: &Door,
    room_id: &str,
    user_id: &str,
    asked: Asked,
    share: bool,
    despite: Option<&Doubt>,
    budget: Duration,
) -> Result<PastShared, InviteFailed> {
    let what = asked.what();
    let limit = LOOK.min(budget);
    let room = room(client, room_id).map_err(InviteFailed::itself)?;
    let user = UserId::parse(user_id)
        .map_err(|_| InviteFailed::itself(format!("Could not {what}: that is not a user ID.")))?;
    // Looked at again, whatever the popup said: where nothing can be shared, the SDK's way
    // would still ask the backup, or fail for want of a verified device.
    if share && past_messages(&room, door).await == PastMessages::Shareable {
        // Opened before the person is looked at, so that no change falls in between.
        let updates = match client.encryption().user_identities_stream().await {
            Ok(updates) => updates,
            Err(err) => return Err(not_shared(asked, &user, &err, Invitation::None, None)),
        };
        // Looked at again too: the popup may have said nothing about them yet. Somebody can be
        // invited a second time, to be given the past.
        let (before, was_in) = futures::join!(
            standing(&room, door, &user, limit),
            is_in(&room, &user, limit)
        );
        if let Some(doubt) = before.doubt
            && despite != Some(&doubt)
        {
            let invitation = match was_in {
                Some(true) => Invitation::Earlier,
                // Nothing was sent, whoever is there.
                Some(false) | None => Invitation::None,
            };
            return Err(InviteFailed::doubtful(doubt, invitation, asked, &user));
        }
        let before = before.key;
        let sharing = room.invite_user_by_id(&user);
        let (result, changed) = match watched(sharing, updates, &user, before.as_ref()).await {
            Watched::Done { result, changed } => (result, changed),
            // It may have been at its last step: the server knows whether it was taken.
            Watched::Stopped(doubt) => {
                let invitation = match was_in {
                    // That would be the earlier invitation.
                    Some(true) => Invitation::Earlier,
                    Some(false) | None => match (was_in, is_in_by_now(&room, &user, limit).await) {
                        (Some(false), Some(true)) => {
                            return Ok(given(&room, &user, before.as_ref(), true).await);
                        }
                        (_, Some(false)) => Invitation::None,
                        (_, None | Some(true)) => Invitation::Unknown,
                    },
                };
                return Err(InviteFailed::doubtful(doubt, invitation, asked, &user));
            }
        };
        let Err(err) = result else {
            return Ok(given(&room, &user, before.as_ref(), changed).await);
        };
        let stopped = stopped_at(&err);
        let mut invitation = match was_in {
            Some(true) => Invitation::Earlier,
            Some(false) | None => Invitation::None,
        };
        if matches!(stopped, Stopped::Invitation | Stopped::Somewhere) && may_be_done(&err) {
            invitation = match (is_in_by_now(&room, &user, limit).await, stopped, was_in) {
                // The invitation is the last step: with it, all of it was done.
                (Some(true), Stopped::Invitation, _) | (Some(true), _, Some(false)) => {
                    return Ok(given(&room, &user, before.as_ref(), changed).await);
                }
                // They may be there by an earlier one.
                (Some(true), _, _) => Invitation::Earlier,
                (Some(false), _, _) => Invitation::None,
                (None, _, _) => Invitation::Unknown,
            };
        }
        let shared = match stopped {
            Stopped::Before => None,
            Stopped::Keys | Stopped::Invitation | Stopped::Somewhere => {
                Some(given(&room, &user, before.as_ref(), changed).await)
            }
        };
        return Err(not_shared(asked, &user, &err, invitation, shared));
    }
    let (text, why) = match rt::timeout(budget, invite_alone(&room, &user)).await {
        Ok(Ok(())) => return Ok(PastShared::No),
        Ok(Err(err)) => {
            let text = failed(what, &err).could_not();
            if !may_be_done(&err) {
                return Err(InviteFailed::itself(text));
            }
            (text, explain(&err))
        }
        Err(_) => {
            tracing::warn!(why = %crate::logsafe::TIMED_OUT, "could not {what}");
            let why = super::requests::TOO_SLOW.to_owned();
            (format!("Could not {what}: {why}"), why)
        }
    };
    // Be it by an earlier invitation: then this one had nothing to add.
    match is_in_by_now(&room, &user, limit).await {
        Some(true) => Ok(PastShared::No),
        Some(false) => Err(InviteFailed::itself(text)),
        None => Err(InviteFailed::unknown(
            asked,
            &user,
            without_stop(&why),
            None,
        )),
    }
}

/// Invites `user` and gives them nothing of the past: what the SDK's
/// `invite_user_by_id_without_sharing_history` does, which it keeps to itself.
pub(super) async fn invite_alone(room: &Room, user: &UserId) -> matrix_sdk::Result<()> {
    let recipient = InvitationRecipient::UserId(InviteUserId::new(user.to_owned()));
    let request = InviteRequest::new(room.room_id().to_owned(), recipient);
    room.client().send(request).await?;
    // A message is encrypted for the members known here. One sent before the sync tells of
    // the invitation would be unreadable for the person invited, for good: so the server is
    // asked for the members again before the next message goes out.
    room.mark_members_missing();
    Ok(())
}

/// Whether the server has `user` as invited to the room, or in it; nothing if it gave no
/// answer to that within `limit`.
async fn is_in(room: &Room, user: &UserId, limit: Duration) -> Option<bool> {
    let why = match on_server::member(room, user, limit).await {
        // Their membership alone: whatever else is wrong with the event, they are there.
        Ok(content) => match content.get_field::<MembershipState>("membership") {
            Ok(Some(membership)) => {
                return Some(matches!(
                    membership,
                    MembershipState::Invite | MembershipState::Join
                ));
            }
            Ok(None) | Err(_) => crate::logsafe::Why::Word("no membership in the answer"),
        },
        // They never had anything to do with the room.
        Err(NoState::NotThere(_)) => return Some(false),
        Err(no) => no.why(),
    };
    tracing::debug!(%why, "could not tell whether someone is invited");
    None
}

/// [`is_in`], after an invitation whose end is not known.
///
/// Whatever the server says, it may take the invitation right after: a message sent before
/// the sync tells of it is to be encrypted for them too.
async fn is_in_by_now(room: &Room, user: &UserId, limit: Duration) -> Option<bool> {
    let is_in = is_in(room, user, limit).await;
    room.mark_members_missing();
    is_in
}

#[cfg(test)]
mod on_a_server;

#[cfg(test)]
pub(in crate::matrix) mod tests;
