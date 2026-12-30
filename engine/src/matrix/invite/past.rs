//! The past messages of a room, before an invitation and after it: what somebody invited now can
//! read of them ([`past_messages`]), and whether the keys to them went to anybody once they were
//! sent ([`given`]).

use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::events::room::history_visibility::HistoryVisibility;
use matrix_sdk::{Client, Room};

use super::doubts::{IdentityKey, known};
use super::{LOOK, PastMessages, PastShared};
use crate::matrix::answer::caught;
use crate::matrix::direct::Door;
use crate::rt;

/// What someone invited to `room` now can read of its past. Not known where the server would have
/// to be asked while the write fence of `door` is up.
pub(in crate::matrix) async fn past_messages(room: &Room, door: &Door) -> PastMessages {
    match rt::timeout(LOOK, look(room, door)).await {
        Ok(past) => past,
        Err(_) => {
            tracing::debug!(why = %crate::logsafe::TIMED_OUT, "could not tell what a room shows of its past");
            PastMessages::Unknown
        }
    }
}

async fn look(room: &Room, door: &Door) -> PastMessages {
    // As the SDK decides it: a room that does not say shows its history, by the
    // specification, and so does one with a setting nobody here knows.
    let visibility = room.history_visibility_or_default();
    if visibility == HistoryVisibility::Joined {
        return PastMessages::FromJoin;
    }
    if visibility == HistoryVisibility::Invited {
        return PastMessages::FromInvite;
    }
    match door.encrypted_now(room, LOOK).await {
        Ok(true) => {}
        Ok(false) => return PastMessages::Open,
        Err(_) => return PastMessages::Unknown,
    }
    let encryption = room.client().encryption();
    match encryption.get_user_identity(room.own_user_id()).await {
        Ok(Some(own)) if own.is_verified() => PastMessages::Shareable,
        Ok(Some(_)) => PastMessages::Unverified,
        Ok(None) => PastMessages::NoCrossSigning,
        Err(err) => unknown(&err),
    }
}

fn unknown(err: &(dyn std::error::Error + 'static)) -> PastMessages {
    tracing::debug!(why = %crate::logsafe::kind(err), "could not tell what a room shows of its past");
    PastMessages::Unknown
}

/// What became of the keys sent with an invitation: whether they went to anyone, and
/// whether that person still had the identity they had `before`, when it was looked at.
/// `changed`: they are known to have had another one meanwhile. The SDK gets it anew right
/// before it sends, and leaves it in the store.
///
/// They are out by then, and the invitation too, most often: a panic in here must not say that
/// nobody was invited.
pub(super) async fn given(
    room: &Room,
    user: &UserId,
    before: Option<&IdentityKey>,
    changed: bool,
) -> PastShared {
    if changed {
        return PastShared::Changed;
    }
    let looking = given_unless_changed(room, user, before);
    caught("invite::given", PastShared::Unsure, looking).await
}

async fn given_unless_changed(
    room: &Room,
    user: &UserId,
    before: Option<&IdentityKey>,
) -> PastShared {
    let given = went_to(&room.client(), user).await;
    if given == PastShared::NoVerifiedDevice {
        return given;
    }
    match known(room, user).await {
        // Somebody whose identity was not known before had none that could change.
        Ok(now) if before.is_some() && now.key.as_ref() != before => PastShared::Changed,
        Ok(_) => given,
        Err(err) => {
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not look at an invited person's identity");
            given
        }
    }
}

/// Whether the keys sent with an invitation went to anyone: the SDK gives them only to
/// devices that their owner has verified, and does not say when there was none.
async fn went_to(client: &Client, user: &UserId) -> PastShared {
    match client.encryption().get_user_devices(user).await {
        Ok(devices) => {
            let mut given = PastShared::NoVerifiedDevice;
            for device in devices.devices().filter(|d| d.is_cross_signed_by_owner()) {
                if !device.is_dehydrated() {
                    return PastShared::Given;
                }
                // They went to a stored device that waits for its owner's next login
                // (MSC3814). Whether that login makes something of them is up to its app:
                // ours cannot either (matrix-rust-sdk issue 7262).
                given = PastShared::Unsure;
            }
            given
        }
        Err(err) => {
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not look at an invited person's devices");
            PastShared::Unsure
        }
    }
}

#[cfg(test)]
mod tests;
