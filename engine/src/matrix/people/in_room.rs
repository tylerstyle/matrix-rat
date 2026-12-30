//! What somebody is in one room: joined, invited, banned or gone, with their name and picture
//! there and what the user may do to them.
//!
//! The server is asked, for the store can have them as they were ([`member_on_server`] says why).
//! Where it gives no answer, the store's word stands.

use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::events::StateEventType;
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::ruma::events::room::power_levels::{RoomPowerLevels, UserPowerLevel};
use matrix_sdk::{Client, Room, RoomMemberships, RoomState};

use super::own_names::OwnRoomNames;
use super::shared_checks::MembershipCheck;
use super::shared_rooms::{SHARED_ROOM_MAX_MEMBERS, build_shared_room};
use super::{KEYS_TIMEOUT, Membership, UserSharedRoom, clean_name, room_name};
use crate::matrix::creators::Made;
use crate::matrix::direct::{Door, Unsaid};
use crate::matrix::left::LeftRooms;
use crate::matrix::manage::{
    MemberRole, MemberStatus, build_member, numeric_level, role as member_role,
    room as resolve_room,
};
use crate::matrix::on_server::{self, NoState};
use crate::matrix::safety;

#[derive(Default)]
pub(super) struct ContextRoomInfo {
    pub(super) member: Membership,
    pub(super) room_name: Option<String>,
    pub(super) permissions_pending: bool,
    pub(super) own_is_creator: bool,
    pub(super) own_power_level: i64,
    pub(super) admin_count: usize,
    pub(super) shared_room: Option<UserSharedRoom>,
    pub(super) shared_check_failed: bool,
    pub(super) checked_membership: Option<MembershipCheck>,
    pub(super) name_fallback: Option<String>,
    pub(super) avatar_fallback: Option<String>,
}

pub(super) struct ResolvedMember {
    pub(super) membership: MembershipState,
    display_name: String,
    pub(super) raw_display_name: Option<String>,
    pub(super) avatar_url: Option<String>,
}

#[derive(Default)]
pub(super) enum SingleMemberFetch {
    Found(ResolvedMember),
    NotFound,
    #[default]
    Failed,
}

/// What the server said of a person in a room when it was asked, as far as it did.
#[derive(Default)]
pub(super) struct OnServer {
    member: SingleMemberFetch,
    levels: Option<RoomPowerLevels>,
}

fn member_from_local(member: &matrix_sdk::room::RoomMember) -> ResolvedMember {
    ResolvedMember {
        membership: member.membership().clone(),
        display_name: member.name().to_owned(),
        raw_display_name: clean_name(member.display_name()),
        avatar_url: member.avatar_url().and_then(safety::safe_mxc),
    }
}

pub(super) async fn fetch_single_member_state(room: &Room, target: &UserId) -> SingleMemberFetch {
    let content = match on_server::member(room, target, KEYS_TIMEOUT).await {
        Ok(content) => content.deserialize(),
        Err(NoState::NotThere(_)) => return SingleMemberFetch::NotFound,
        Err(NoState::Failed(_) | NoState::Late) => return SingleMemberFetch::Failed,
    };
    let Ok(content) = content else {
        return SingleMemberFetch::Failed;
    };
    let raw_display_name = clean_name(content.displayname.as_deref());
    let display_name = raw_display_name
        .clone()
        .unwrap_or_else(|| target.localpart().to_owned());
    let avatar_url = content.avatar_url.as_deref().and_then(safety::safe_mxc);
    SingleMemberFetch::Found(ResolvedMember {
        membership: content.membership,
        display_name,
        raw_display_name,
        avatar_url,
    })
}

/// What `target` is in `room` now. The store cannot be asked for that: a server may tell of
/// the members who change in the timeline only (continuwuity does), and the SDK leaves the
/// member it has as it was (see [`crate::matrix::late_members`]). Somebody just removed would
/// stay a member here. The power levels go along, since a step may have changed them a moment
/// ago.
pub(super) async fn member_on_server(room: &Room, target: &UserId) -> OnServer {
    let (member, levels, made) = tokio::join!(
        fetch_single_member_state(room, target),
        on_server::state(room, StateEventType::RoomPowerLevels, "", KEYS_TIMEOUT),
        Made::of(room, KEYS_TIMEOUT),
    );
    let levels = || {
        let content = levels.ok()?.deserialize_as_unchecked().ok()?;
        Some(made?.levels(content))
    };
    OnServer {
        member,
        levels: levels(),
    }
}

/// The same where the server did not say it: from the store, or from the whole list of a small
/// room whose members are not there yet. And whether nobody could say it.
async fn resolve_context_member(
    room: &Room,
    target: &UserId,
    door: &Door,
) -> (Option<ResolvedMember>, bool) {
    if let Ok(Some(member)) = room.get_member_no_sync(target).await {
        return (Some(member_from_local(&member)), false);
    }
    if room.state() != RoomState::Joined {
        return (None, false);
    }
    if !room.are_members_synced() {
        let joined = room.joined_members_count();
        let count = joined.saturating_add(room.invited_members_count());
        if joined > 0 && count <= SHARED_ROOM_MAX_MEMBERS {
            return match member_from_list(room, target, door).await {
                Ok(member) => (member.as_ref().map(member_from_local), false),
                Err(_) => (None, true),
            };
        }
    }
    (None, true)
}

/// `target` in `room`, by its whole list, which is loaded if it is not there. `None`: they are not
/// on it.
pub(super) async fn member_from_list(
    room: &Room,
    target: &UserId,
    door: &Door,
) -> Result<Option<matrix_sdk::room::RoomMember>, Unsaid> {
    door.load_members(room, KEYS_TIMEOUT).await?;
    let member = room.get_member_no_sync(target).await;
    member.map_err(Unsaid::Failed)
}

pub(super) async fn context_room_info(
    client: &Client,
    left: &LeftRooms,
    room_id: &str,
    target: &UserId,
    now: OnServer,
    own_room_names: &OwnRoomNames,
    door: &Door,
) -> ContextRoomInfo {
    let Ok(room) = resolve_room(client, room_id) else {
        return ContextRoomInfo::default();
    };
    let own = room.own_user_id();
    let rname = room_name(&room).await;
    // A room left here can look joined while it is not (see `crate::matrix::left`).
    let state = if left.gone(&room) {
        RoomState::Left
    } else {
        room.state()
    };
    if !matches!(state, RoomState::Joined | RoomState::Invited) {
        return ContextRoomInfo {
            member: Membership::Gone,
            room_name: Some(rname),
            ..ContextRoomInfo::default()
        };
    }
    let can_remember = state == RoomState::Joined && !room.is_space();
    let (resolved, failed) = match now.member {
        SingleMemberFetch::Found(member) => (Some(member), false),
        SingleMemberFetch::NotFound => (None, false),
        SingleMemberFetch::Failed => resolve_context_member(&room, target, door).await,
    };
    let Some(resolved) = resolved else {
        return ContextRoomInfo {
            member: match failed {
                true => Membership::Unknown,
                false => Membership::Gone,
            },
            room_name: Some(rname),
            shared_check_failed: failed && can_remember,
            checked_membership: (can_remember && !failed).then_some(MembershipCheck::NotMember),
            ..ContextRoomInfo::default()
        };
    };
    let Some(status) = member_status(resolved.membership.clone()) else {
        return ContextRoomInfo {
            member: Membership::Gone,
            room_name: Some(rname),
            checked_membership: can_remember.then_some(MembershipCheck::NotMember),
            ..ContextRoomInfo::default()
        };
    };
    let levels = match now.levels {
        None if state == RoomState::Joined => room.power_levels().await.ok(),
        levels => levels,
    };
    let permissions_pending = state == RoomState::Joined && levels.is_none();
    let own_pl = levels.as_ref().map(|l| l.for_user(own));
    let own_is_creator = matches!(own_pl, Some(UserPowerLevel::Infinite));
    let own_power_level = own_pl.map_or(0, numeric_level);
    // The admins beside `target`, whom the store may have as they were.
    let mut admin_count = if let Some(ref lvls) = levels {
        room.members_no_sync(RoomMemberships::JOIN)
            .await
            .map(|joined| {
                joined
                    .iter()
                    .filter(|m| m.user_id() != target)
                    .filter(|m| member_role(lvls.for_user(m.user_id())) >= MemberRole::Admin)
                    .count()
            })
            .unwrap_or(0)
    } else {
        0
    };
    let mut info = build_member(target, &resolved.display_name, status, levels.as_ref(), own);
    if matches!(resolved.membership, MembershipState::Join) && info.role >= MemberRole::Admin {
        admin_count = admin_count.saturating_add(1);
    }
    let mut name_fallback = resolved.raw_display_name;
    if target == own
        && let Some(cached) = own_room_names.get(room_id)
    {
        info.name = cached.clone().unwrap_or_else(|| own.localpart().to_owned());
        name_fallback = cached;
    }
    let is_member = matches!(
        resolved.membership,
        MembershipState::Join | MembershipState::Invite
    );
    let shared_room = if is_member && !room.is_space() {
        Some(build_shared_room(&room, state).await)
    } else {
        None
    };
    let checked_membership = can_remember.then(|| {
        if is_member {
            MembershipCheck::Member {
                display_name: name_fallback.clone(),
                avatar: resolved.avatar_url.clone(),
            }
        } else {
            MembershipCheck::NotMember
        }
    });
    ContextRoomInfo {
        member: Membership::Member(info),
        room_name: Some(rname),
        permissions_pending,
        own_is_creator,
        own_power_level,
        admin_count,
        shared_room,
        shared_check_failed: false,
        checked_membership,
        name_fallback,
        avatar_fallback: resolved.avatar_url,
    }
}

fn member_status(state: MembershipState) -> Option<MemberStatus> {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign ruma MembershipState"
    )]
    match state {
        MembershipState::Join => Some(MemberStatus::Joined),
        MembershipState::Invite => Some(MemberStatus::Invited),
        MembershipState::Ban => Some(MemberStatus::Banned),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
