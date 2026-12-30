//! People: what is known of somebody, and the user's own profile.
//!
//! [`UserProfile`] is what the app gets of somebody, [`OwnProfile`] of the user. How they come
//! about:
//!
//! | File | Holds |
//! |---|---|
//! | `people/tasks.rs` | [`People`]: what the app asks for, each in a task; begin there |
//! | `people/user_info.rs` | the details of one person, put together from what the others find out |
//! | `people/in_room.rs` | what somebody is in one room |
//! | `people/shared_rooms.rs` | the rooms that the user shares with somebody |
//! | `people/shared_checks.rs` | what the server said of these rooms, kept for the next look |
//! | `people/own_profile.rs` | the user's own name and picture: loading and changing them |
//! | `people/own_names.rs` | the user's name in each room |
//! | `people/follow.rs` | what each sync says of members, passed on to the files above |
//!
//! Here are the types that go to the app, and what several of the files need.

mod follow;
mod in_room;
mod own_names;
mod own_profile;
mod shared_checks;
mod shared_rooms;
mod tasks;
mod user_info;

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use matrix_sdk::Room;
use matrix_sdk::ruma::api::client::profile::{AvatarUrl, DisplayName, get_profile};

use super::manage::RoomMember;
use super::safety;
use crate::identity::IdentityKey;
use crate::text::{is_blank, sanitize_line};

pub(super) use follow::follow_members;
pub use own_names::OwnRoomNames;
pub(super) use own_names::{room_own_display_name, set_room_display_name};
pub(super) use own_profile::{UPLOAD_TIMEOUT, prepare_avatar_upload};
pub use tasks::People;
#[cfg(test)]
pub(super) use user_info::lookup_verify_status;

/// Bound profile and cross-signing queries so an unreachable peer homeserver cannot stall the UI.
const PROFILE_TIMEOUT: Duration = Duration::from_secs(15);
const KEYS_TIMEOUT: Duration = Duration::from_secs(5);

/// Verification state of a Matrix user's cross-signing identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UserVerifyStatus {
    Verified,
    Unverified,
    /// Their identity changed since it was first seen, and the new one was not accepted
    /// (or verified) yet.
    Changed,
    /// Their identity changed after it had been verified.
    Violation,
    /// They were verified and are not any more, but nothing is known of a change of theirs:
    /// most likely it is the user's own identity that was replaced.
    Lapsed,
    NoKeys,
    #[default]
    Unknown,
}

/// Which own-profile mutation completed or failed.
#[derive(Clone, PartialEq, Eq)]
pub enum OwnProfileAction {
    DisplayName,
    Avatar,
    RemoveAvatar,
}

/// Omits any unnecessary fields while preserving which action completed.
impl fmt::Debug for OwnProfileAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DisplayName => f.write_str("DisplayName"),
            Self::Avatar => f.write_str("Avatar"),
            Self::RemoveAvatar => f.write_str("RemoveAvatar"),
        }
    }
}

/// Current synced profile state for the logged-in account.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct OwnProfile {
    pub display_name: Option<String>,
    /// Validated `mxc://` avatar URL from the account profile, if any.
    pub avatar: Option<String>,
    /// Synced room-member display names by room ID (`Some(None)` if explicitly cleared).
    pub room_names: BTreeMap<String, Option<String>>,
}

/// Never prints display names, avatar addresses, or room IDs to logs.
impl fmt::Debug for OwnProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnProfile")
            .field("has_display_name", &self.display_name.is_some())
            .field("has_avatar", &self.avatar.is_some())
            .field("rooms", &self.room_names.len())
            .finish()
    }
}

impl OwnProfile {
    /// Effective display name for `room_id`, falling back to global profile name or None.
    pub fn effective_display_name(&self, room_id: Option<&str>) -> Option<&str> {
        if let Some(rid) = room_id
            && let Some(entry) = self.room_names.get(rid)
        {
            return entry.as_deref();
        }
        self.display_name.as_deref()
    }

    /// Name shown for self in `room_id`: room member name, else global name, else localpart.
    pub fn display_or_localpart<'a>(
        &'a self,
        room_id: Option<&str>,
        user_id: Option<&'a str>,
    ) -> Option<String> {
        if let Some(name) = self.effective_display_name(room_id) {
            return Some(name.to_owned());
        }
        user_id.map(fallback_localpart)
    }
}

/// Extracts a human-readable fallback name from a Matrix user ID (`@alice:hs` -> `alice`).
pub fn fallback_localpart(user_id: &str) -> String {
    let trimmed = sanitize_line(user_id);
    if let Some(rest) = trimmed.strip_prefix('@')
        && let Some((local, _)) = rest.split_once(':')
        && !local.is_empty()
    {
        return local.to_owned();
    }
    trimmed
}

/// Summary of one room shared with a user shown in User Info.
#[derive(Clone, PartialEq, Eq)]
pub struct UserSharedRoom {
    pub room_id: String,
    pub name: String,
    pub direct: bool,
    pub invited: bool,
}

/// Never prints room IDs or room names to logs.
impl fmt::Debug for UserSharedRoom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserSharedRoom")
            .field("direct", &self.direct)
            .field("invited", &self.invited)
            .finish_non_exhaustive()
    }
}

/// What is known of somebody's membership in the room their details were opened from.
#[derive(Clone, Default, PartialEq, Eq)]
pub enum Membership {
    /// It could not be looked up (or no room was asked about): what was known before stands.
    #[default]
    Unknown,
    /// They are not in the room, not invited and not banned, or we are not in it ourselves:
    /// nothing can be done to them there.
    Gone,
    /// They are joined, invited or banned, with what we may do to them.
    Member(RoomMember),
}

impl Membership {
    pub fn member(&self) -> Option<&RoomMember> {
        match self {
            Self::Member(member) => Some(member),
            Self::Unknown | Self::Gone => None,
        }
    }

    /// Which of the three it is, for `Debug`: nothing of the person.
    fn kind(&self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Gone => "gone",
            Self::Member(_) => "member",
        }
    }
}

/// Full profile snapshot gathered for the User Info popup.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct UserProfile {
    pub user_id: String,
    pub display_name: Option<String>,
    /// Validated `mxc://` avatar URI, if any.
    pub avatar: Option<String>,
    pub verify: UserVerifyStatus,
    /// The identity that `verify` is about, if they have one.
    pub identity: Option<IdentityKey>,
    pub shared_rooms: Vec<UserSharedRoom>,
    /// True when fallback room member checks left candidates unqueried or errored/timed out.
    pub shared_rooms_incomplete: bool,
    /// Member details & moderation permissions in the context room.
    pub room_member: Membership,
    pub room_name: Option<String>,
    /// We are in the context room, and its power levels have not arrived yet: that no step on
    /// them is offered does not mean that none is allowed.
    pub permissions_pending: bool,
    pub own_is_creator: bool,
    pub own_power_level: i64,
    pub admin_count: usize,
    pub own: bool,
    /// Optional non-fatal note if remote profile lookup failed but local data was available.
    pub note: Option<String>,
}

/// Never prints user IDs, display names, avatars, or room names to logs.
impl fmt::Debug for UserProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserProfile")
            .field("has_name", &self.display_name.is_some())
            .field("has_avatar", &self.avatar.is_some())
            .field("verify", &self.verify)
            .field("shared_rooms", &self.shared_rooms.len())
            .field("shared_rooms_incomplete", &self.shared_rooms_incomplete)
            .field("room_member", &self.room_member.kind())
            .field("permissions_pending", &self.permissions_pending)
            .field("own", &self.own)
            .finish()
    }
}

async fn room_name(room: &Room) -> String {
    let clean = sanitize_line(&super::names::room_name(room).await);
    if clean.is_empty() {
        room.room_id().to_string()
    } else {
        clean
    }
}

fn extract_profile(profile: &get_profile::v3::Response) -> (Option<String>, Option<String>) {
    let name = profile.get_static::<DisplayName>().ok().flatten();
    let avatar = profile.get_static::<AvatarUrl>().ok().flatten();
    (
        clean_name(name.as_deref()),
        avatar.as_deref().and_then(safety::safe_mxc),
    )
}

fn clean_name(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let clean = sanitize_line(raw).trim().to_owned();
    (!is_blank(&clean)).then_some(clean)
}

#[cfg(test)]
pub(super) mod tests;
