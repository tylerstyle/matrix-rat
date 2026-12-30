//! The details of one person, as the window "User info" shows them: their profile on the server,
//! whether their identity is verified, what they are in the room that the window was opened from,
//! and the rooms that both are in.
//!
//! All of that is asked for at the same time. What one place does not know another one may: who has
//! no name in their profile is called as in a room. Only where nothing at all is known does the
//! window get an error.

use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::{Client, RoomState};

use super::in_room::{ContextRoomInfo, context_room_info, member_on_server};
use super::own_names::OwnRoomNames;
use super::shared_checks::{MemberSyncCooldown, MembershipCheck, SharedRoomChecks};
use super::shared_rooms::{collect_shared_rooms, sort_shared_rooms};
use super::{
    KEYS_TIMEOUT, PROFILE_TIMEOUT, UserProfile, UserVerifyStatus, clean_name, extract_profile,
};
use crate::identity::IdentityKey;
use crate::matrix::direct::Door;
use crate::matrix::left::LeftRooms;
use crate::matrix::manage::{failed, room as resolve_room};
use crate::matrix::safety;
use crate::rt;
use crate::text::{is_blank, sanitize_line};
use crate::time::Instant;

pub(super) async fn fetch_user_profile(
    client: &Client,
    left: &LeftRooms,
    user_id: &str,
    room_id: Option<&str>,
    own_room_names: &OwnRoomNames,
    cooldown: &MemberSyncCooldown,
    shared_checks: &SharedRoomChecks,
) -> Result<UserProfile, String> {
    let parsed =
        UserId::parse(user_id).map_err(|_| "That is not a valid Matrix user ID.".to_owned())?;
    let own_user = client.user_id().map(ToOwned::to_owned);
    let own = own_user.as_deref() == Some(&*parsed);

    let ctx_asked_at = Instant::now();
    let account = client.account();
    let profile_fut = rt::timeout(PROFILE_TIMEOUT, account.fetch_user_profile_of(&parsed));
    let verify_fut = lookup_verify_status(client, &cooldown.door, &parsed);
    let now_fut = async {
        let room = resolve_room(client, room_id?).ok()?;
        let joined = room.state() == RoomState::Joined && !left.gone(&room);
        if !joined {
            return None;
        }
        Some(member_on_server(&room, &parsed).await)
    };
    // (It leaves out the room they are looked up in: that one is asked for here.)
    let shared_fut = collect_shared_rooms(client, left, &parsed, room_id, cooldown, shared_checks);
    let (profile_res, (verify, identity), now, shared) =
        tokio::join!(profile_fut, verify_fut, now_fut, shared_fut);
    let now = now.unwrap_or_default();

    let mut display_name: Option<String> = None;
    let mut avatar: Option<String> = None;
    let mut remote_err: Option<String> = None;

    match profile_res {
        Ok(Ok(profile)) => {
            (display_name, avatar) = extract_profile(&profile);
        }
        Ok(Err(err)) => {
            tracing::debug!("user profile lookup failed");
            remote_err = Some(profile_error(&err));
        }
        Err(_) => {
            remote_err = Some("Profile lookup timed out.".to_owned());
        }
    }

    let ctx = match (room_id, own_user.as_deref()) {
        (Some(rid), Some(_)) => {
            let door = &cooldown.door;
            context_room_info(client, left, rid, &parsed, now, own_room_names, door).await
        }
        _ => ContextRoomInfo::default(),
    };

    let not_in_context = matches!(ctx.checked_membership, Some(MembershipCheck::NotMember));
    if let (Some(rid), Some(status)) = (room_id, ctx.checked_membership) {
        cooldown.clear(rid);
        shared_checks.record(
            rid.to_owned(),
            parsed.as_str().to_owned(),
            status,
            ctx_asked_at,
            Instant::now(),
        );
    }

    let mut shared_rooms = shared.rooms;
    if not_in_context {
        shared_rooms.retain(|room| room_id != Some(room.room_id.as_str()));
    }
    let shared_rooms_incomplete = shared.incomplete | ctx.shared_check_failed;
    if let Some(ctx_shared) = ctx.shared_room
        && !shared_rooms.iter().any(|r| r.room_id == ctx_shared.room_id)
    {
        shared_rooms.push(ctx_shared);
        sort_shared_rooms(&mut shared_rooms);
    }

    // If remote profile lacked name/avatar, fall back to member profile in context room or shared room.
    if display_name.is_none() {
        display_name = ctx.name_fallback.or(shared.member_name);
    }
    if avatar.is_none() {
        avatar = ctx.avatar_fallback.or(shared.member_avatar);
    }
    if display_name.is_none() || avatar.is_none() {
        let (fallback_name, fallback_avatar) =
            find_member_profile(client, left, shared_checks, &parsed, room_id).await;
        if display_name.is_none() {
            display_name = fallback_name;
        }
        if avatar.is_none() {
            avatar = fallback_avatar;
        }
    }
    if display_name.is_none()
        && let Some(member) = ctx.member.member()
        && !is_blank(&member.name)
    {
        display_name = Some(member.name.clone());
    }

    if let Some(err) = &remote_err
        && display_name.is_none()
        && avatar.is_none()
        && ctx.member.member().is_none()
        && shared_rooms.is_empty()
        && matches!(verify, UserVerifyStatus::NoKeys | UserVerifyStatus::Unknown)
    {
        return Err(err.clone());
    }

    Ok(UserProfile {
        user_id: sanitize_line(parsed.as_str()),
        display_name,
        avatar,
        verify,
        identity,
        shared_rooms,
        shared_rooms_incomplete,
        room_member: ctx.member,
        room_name: ctx.room_name,
        permissions_pending: ctx.permissions_pending,
        own_is_creator: ctx.own_is_creator,
        own_power_level: ctx.own_power_level,
        admin_count: ctx.admin_count,
        own,
        note: remote_err,
    })
}

/// What somebody is called in a room, and their picture there, as the store has it: in
/// `preferred_room`, where they may have left, or in one that they are in.
async fn find_member_profile(
    client: &Client,
    left: &LeftRooms,
    checks: &SharedRoomChecks,
    target: &UserId,
    preferred_room: Option<&str>,
) -> (Option<String>, Option<String>) {
    fn consider(
        name: &mut Option<String>,
        avatar: &mut Option<String>,
        member: &matrix_sdk::room::RoomMember,
    ) -> bool {
        if name.is_none() {
            *name = clean_name(member.display_name());
        }
        if avatar.is_none() {
            *avatar = member.avatar_url().and_then(safety::safe_mxc);
        }
        name.is_some() && avatar.is_some()
    }

    let mut name: Option<String> = None;
    let mut avatar: Option<String> = None;
    // Rooms left here can look joined while they are not (see `crate::matrix::left`); what
    // is known of them is stale.
    if let Some(rid) = preferred_room
        && let Ok(room) = resolve_room(client, rid)
        && !left.gone(&room)
        && let Ok(Some(member)) = room.get_member_no_sync(target).await
        && consider(&mut name, &mut avatar, &member)
    {
        return (name, avatar);
    }
    let now = Instant::now();
    for room in client.rooms() {
        if !matches!(room.state(), RoomState::Joined | RoomState::Invited) || left.gone(&room) {
            continue;
        }
        // (The server may have said that they have left before the store knows.)
        let said = checks.get(room.room_id().as_str(), target.as_str(), now);
        if matches!(said, Some(MembershipCheck::NotMember)) {
            continue;
        }
        if let Ok(Some(member)) = room.get_member_no_sync(target).await
            && !matches!(
                *member.membership(),
                MembershipState::Leave | MembershipState::Ban
            )
            && consider(&mut name, &mut avatar, &member)
        {
            return (name, avatar);
        }
    }
    (name, avatar)
}

#[cfg(test)]
async fn find_member_avatar(
    client: &Client,
    left: &LeftRooms,
    checks: &SharedRoomChecks,
    target: &UserId,
    preferred_room: Option<&str>,
) -> Option<String> {
    find_member_profile(client, left, checks, target, preferred_room)
        .await
        .1
}

/// How the person stands, and with which identity. Not known where the server would have to say it and
/// does not, or is not asked, as the write fence of `door` is up.
pub(in crate::matrix) async fn lookup_verify_status(
    client: &Client,
    door: &Door,
    target: &UserId,
) -> (UserVerifyStatus, Option<IdentityKey>) {
    let enc = client.encryption();
    let existing = match enc.get_user_identity(target).await {
        Ok(Some(identity)) => Some(identity),
        Ok(None) => match door.ask_for_identity(client, target, KEYS_TIMEOUT).await {
            Ok(asked) => asked,
            Err(_) => return (UserVerifyStatus::Unknown, None),
        },
        Err(_) => return (UserVerifyStatus::Unknown, None),
    };
    let Some(identity) = existing else {
        return (UserVerifyStatus::NoKeys, None);
    };
    let changed = crate::matrix::identity::changed_unaccepted(client, target).await;
    let status = if identity.has_verification_violation() {
        if changed == Some(false) {
            UserVerifyStatus::Lapsed
        } else {
            UserVerifyStatus::Violation
        }
    } else if identity.is_verified() {
        UserVerifyStatus::Verified
    } else if changed == Some(true) {
        UserVerifyStatus::Changed
    } else {
        UserVerifyStatus::Unverified
    };
    (
        status,
        crate::matrix::identity::key_of(identity.master_key()),
    )
}

fn profile_error(err: &matrix_sdk::Error) -> String {
    match err.client_api_error_kind() {
        Some(ErrorKind::NotFound) => "User not found.".to_owned(),
        Some(ErrorKind::Forbidden) => "This server does not share that profile.".to_owned(),
        _ => failed("look up that user", err).could_not(),
    }
}

#[cfg(test)]
mod tests;
