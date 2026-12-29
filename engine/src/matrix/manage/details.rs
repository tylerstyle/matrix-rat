//! What is told about a room: its members and their roles, who may join it and read its past, who
//! may do what, and all of it together as `RoomDetails`, which the room's info shows.
//!
//! How it is gathered is in `watching.rs`.

use crate::matrix::access::{KnownRules, RoomAllow};
use crate::matrix::spaces::SpaceDetails;
use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::events::room::history_visibility::HistoryVisibility;
use matrix_sdk::ruma::events::room::join_rules::JoinRule;
use matrix_sdk::ruma::events::room::power_levels::RoomPowerLevels;
use matrix_sdk::ruma::events::{MessageLikeEventType, StateEventType, TimelineEventType};
use std::time::Duration;

/// When a room notifies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifyLevel {
    All,
    Mentions,
    Mute,
}

impl NotifyLevel {
    pub const ALL: [NotifyLevel; 3] = [NotifyLevel::All, NotifyLevel::Mentions, NotifyLevel::Mute];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum MemberRole {
    #[default]
    User,
    Moderator,
    Admin,
    /// A creator of the room, in rooms where that cannot be taken away.
    Owner,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct RoomMember {
    pub user_id: String,
    /// Display name, or the first part of the user id.
    pub name: String,
    pub role: MemberRole,
    /// Raw power level from `m.room.power_levels` (`0` when default, `i64::MAX` for creator).
    pub power_level: i64,
    /// Invited, not (yet) joined.
    pub invited: bool,
    /// Banned from the room.
    pub banned: bool,
    pub own: bool,
    /// We are allowed to remove this member from the room.
    pub removable: bool,
    /// We are allowed to ban this member from the room.
    pub bannable: bool,
    /// We are allowed to unban this member from the room.
    pub unbannable: bool,
    /// We are allowed to change this member's power level.
    pub role_editable: bool,
}

/// An incoming request to join this room (`m.room.member` with `knock` membership).
/// All text is sanitized for display.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RoomKnockRequest {
    pub user_id: String,
    /// Display name, or the first part of the user id.
    pub name: String,
    pub reason: Option<String>,
    /// Whether we may invite this user (accept the request).
    pub acceptable: bool,
    /// Whether we may kick this user (decline the request).
    pub declinable: bool,
    /// Whether we may ban this user (decline and ban).
    pub bannable: bool,
}

impl std::fmt::Debug for RoomKnockRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoomKnockRequest")
            .field("has_reason", &self.reason.is_some())
            .field("acceptable", &self.acceptable)
            .field("declinable", &self.declinable)
            .field("bannable", &self.bannable)
            .finish_non_exhaustive()
    }
}

/// Who can join the room, normalized from `m.room.join_rules`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RoomJoinRule {
    #[default]
    Invite,
    Knock,
    Public,
    Restricted,
    KnockRestricted,
    Private,
    Custom,
}

impl RoomJoinRule {
    pub const EDITABLE: [Self; 5] = [
        Self::Invite,
        Self::Knock,
        Self::Public,
        Self::Restricted,
        Self::KnockRestricted,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Invite => "Invite only",
            Self::Knock => "Knock to join",
            Self::Public => "Anyone (public)",
            Self::Restricted => "Members of a space",
            Self::KnockRestricted => "Space members or knock",
            Self::Private => "Private",
            Self::Custom => "Custom",
        }
    }

    /// Its name in `m.room.join_rules`; `None` for one that is not set here.
    pub(in crate::matrix) fn name(self) -> Option<&'static str> {
        match self {
            Self::Invite => Some("invite"),
            Self::Knock => Some("knock"),
            Self::Public => Some("public"),
            Self::Restricted => Some("restricted"),
            Self::KnockRestricted => Some("knock_restricted"),
            Self::Private | Self::Custom => None,
        }
    }

    /// Whether the members of some spaces may join, which the rule then has to name.
    pub fn through_spaces(self) -> bool {
        matches!(self, Self::Restricted | Self::KnockRestricted)
    }
}

impl From<JoinRule> for RoomJoinRule {
    fn from(rule: JoinRule) -> Self {
        match rule {
            JoinRule::Invite => Self::Invite,
            JoinRule::Knock => Self::Knock,
            JoinRule::Public => Self::Public,
            JoinRule::Restricted(_) => Self::Restricted,
            JoinRule::KnockRestricted(_) => Self::KnockRestricted,
            JoinRule::Private => Self::Private,
            _ => Self::Custom,
        }
    }
}

/// Who can read message history (`m.room.history_visibility`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RoomHistory {
    #[default]
    Shared,
    Invited,
    Joined,
    WorldReadable,
    Custom,
}

impl RoomHistory {
    pub const ALL: [Self; 4] = [
        Self::Shared,
        Self::Invited,
        Self::Joined,
        Self::WorldReadable,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Shared => "Shared (all history)",
            Self::Invited => "From invite",
            Self::Joined => "From join",
            Self::WorldReadable => "World readable",
            Self::Custom => "Custom",
        }
    }

    pub fn to_ruma(self) -> Option<HistoryVisibility> {
        match self {
            Self::Shared => Some(HistoryVisibility::Shared),
            Self::Invited => Some(HistoryVisibility::Invited),
            Self::Joined => Some(HistoryVisibility::Joined),
            Self::WorldReadable => Some(HistoryVisibility::WorldReadable),
            Self::Custom => None,
        }
    }
}

impl From<HistoryVisibility> for RoomHistory {
    fn from(vis: HistoryVisibility) -> Self {
        match vis {
            HistoryVisibility::Shared => Self::Shared,
            HistoryVisibility::Invited => Self::Invited,
            HistoryVisibility::Joined => Self::Joined,
            HistoryVisibility::WorldReadable => Self::WorldReadable,
            _ => Self::Custom,
        }
    }
}

/// Power-level gates for the Room Settings panel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RoomSettingsPower {
    pub can_join_rule: bool,
    pub can_history: bool,
    pub can_guests: bool,
    pub can_encrypt: bool,
    pub can_avatar: bool,
    pub can_aliases: bool,
    pub can_permissions: bool,
    /// May close the room with a tombstone, which is what an upgrade does.
    pub can_upgrade: bool,
}

impl RoomSettingsPower {
    pub(super) fn from_levels(levels: Option<&RoomPowerLevels>, own: &UserId) -> Self {
        let can = |ev: StateEventType| levels.is_some_and(|l| l.user_can_send_state(own, ev));
        Self {
            can_join_rule: can(StateEventType::RoomJoinRules),
            can_history: can(StateEventType::RoomHistoryVisibility),
            can_guests: can(StateEventType::RoomGuestAccess),
            can_encrypt: can(StateEventType::RoomEncryption),
            can_avatar: can(StateEventType::RoomAvatar),
            can_aliases: can(StateEventType::RoomCanonicalAlias),
            can_permissions: can(StateEventType::RoomPowerLevels),
            can_upgrade: can(StateEventType::RoomTombstone),
        }
    }
}

/// Room-wide action power-level thresholds exposed in the Permissions subview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoomPermissions {
    pub send_messages: i64,
    pub invite: i64,
    pub kick: i64,
    pub ban: i64,
    pub redact: i64,
    pub change_settings: i64,
    /// Effective level required to edit `m.room.power_levels` (`state_default` unless overridden).
    pub power_levels_event_level: i64,
    /// Whether `m.room.power_levels` has an explicit override in `events`.
    pub explicit_power_levels_rule: bool,
}

impl Default for RoomPermissions {
    fn default() -> Self {
        Self {
            send_messages: 0,
            invite: 0,
            kick: 50,
            ban: 50,
            redact: 50,
            change_settings: 50,
            power_levels_event_level: 50,
            explicit_power_levels_rule: false,
        }
    }
}

impl RoomPermissions {
    pub fn from_levels(levels: &RoomPowerLevels) -> Self {
        Self {
            send_messages: i64::from(levels.for_message(MessageLikeEventType::RoomMessage)),
            invite: i64::from(levels.invite),
            kick: i64::from(levels.kick),
            ban: i64::from(levels.ban),
            redact: i64::from(levels.redact),
            change_settings: i64::from(levels.state_default),
            power_levels_event_level: i64::from(levels.for_state(StateEventType::RoomPowerLevels)),
            explicit_power_levels_rule: levels
                .events
                .contains_key(&TimelineEventType::RoomPowerLevels),
        }
    }
}

/// A room's permissions as somebody edits them: only what `next` has otherwise than `shown` is
/// changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PermissionsEdit {
    /// What they were when the window was opened.
    pub shown: RoomPermissions,
    /// What they are to be.
    pub next: RoomPermissions,
}

impl PermissionsEdit {
    /// Nothing changed yet.
    pub fn of(shown: RoomPermissions) -> Self {
        Self { shown, next: shown }
    }
}

/// Effective message retention limits for a room (MSC1763).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoomRetention {
    pub min_lifetime: Option<Duration>,
    pub max_lifetime: Option<Duration>,
}

impl RoomRetention {
    pub fn is_empty(self) -> bool {
        self.min_lifetime.is_none() && self.max_lifetime.is_none()
    }
}

/// Summary of one stable `m.room.image_pack` state event defined in a room.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RoomImagePackInfo {
    pub state_key: String,
    pub name: String,
    pub emojis: usize,
    pub stickers: usize,
    pub is_enabled_globally: bool,
}

impl std::fmt::Debug for RoomImagePackInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoomImagePackInfo")
            .field("emojis", &self.emojis)
            .field("stickers", &self.stickers)
            .field("is_enabled_globally", &self.is_enabled_globally)
            .finish_non_exhaustive()
    }
}

/// Everything the room info view shows. All text is safe to put on the screen.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RoomDetails {
    pub name: String,
    pub topic: String,
    pub alias: Option<String>,
    /// Safe `mxc://` room avatar URL if set.
    pub avatar_url: Option<String>,
    /// Own display name overridden/synced in this room, if set.
    pub own_display_name: Option<String>,
    /// `None`: not known (yet).
    pub encrypted: Option<bool>,
    pub direct: bool,
    pub joined: u64,
    pub invited: u64,
    pub favourite: bool,
    pub low_priority: bool,
    /// `None` for rooms we are not in.
    pub notify: Option<NotifyLevel>,
    pub join_rule: Option<RoomJoinRule>,
    /// The spaces whose members the join rule lets in (or let in: a rule that does not
    /// use the list may keep it).
    pub allow: RoomAllow,
    /// Which of the later rules the room's version knows; `None` for a version that is not
    /// known.
    pub known_rules: Option<KnownRules>,
    pub history_visibility: Option<RoomHistory>,
    pub canonical_alias: Option<String>,
    pub alt_aliases: Vec<String>,
    pub local_aliases: Vec<String>,
    pub local_aliases_error: Option<String>,
    pub own_homeserver: Option<String>,
    pub settings_power: RoomSettingsPower,
    pub permissions: RoomPermissions,
    pub can_rename: bool,
    pub can_set_topic: bool,
    pub can_invite: bool,
    pub own_power_level: i64,
    pub own_is_creator: bool,
    /// Joined admins or creators, used to guard last-admin self-demotion.
    pub admin_count: usize,
    /// Pending incoming requests to join (filtered to those the viewer can act on).
    pub knock_requests: Vec<RoomKnockRequest>,
    /// Whoever comes in now can read what was written before: by the keys they are sent, or
    /// because the room is not encrypted. Never of a space, which has no messages.
    pub newcomers_read_past: bool,
    /// Joined members first, then invited, then banned; highest role first.
    pub members: Vec<RoomMember>,
    /// The member list is still being fetched.
    pub members_loading: bool,
    /// The list is known to be incomplete and will stay so (the room is too large to
    /// ask for all of it).
    pub members_partial: bool,
    /// Why the list could not be brought up to date; what is shown is the last known.
    pub members_error: Option<String>,
    /// Sanitized joined ancestor space display names, nearest first, deduplicated.
    pub in_spaces: Vec<String>,
    /// Effective message retention limits, if set and supported by the server.
    pub retention: Option<RoomRetention>,
    /// Stable `m.room.image_pack` state events defined directly in this room/space.
    pub image_packs: Vec<RoomImagePackInfo>,
    /// For a space: the rooms in it. `None` for every other room.
    pub space: Option<SpaceDetails>,
    /// The room was closed with a tombstone (upgraded, or replaced otherwise).
    pub tombstoned: bool,
    /// Whoever leaves the room leaves older versions of it, too (see `leaving::older_rooms`).
    pub older_rooms: bool,
    /// The room's version (`"10"`), cleaned for the screen, if known.
    pub version: Option<String>,
    /// The room's permissions (its power levels, or its creation, which names its
    /// creators) have not arrived yet, as just after joining: what may be done is not
    /// known, and the `can_*` say no meanwhile.
    pub permissions_pending: bool,
}

/// Counts and durations only: names, topics, and IDs do not belong in a log.
impl std::fmt::Debug for RoomDetails {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "RoomDetails({} members, {} knocks, {} local_aliases, {} spaces, {:?}, {} image_packs, retention: {:?}, avatar: {}, loading: {}, space: {:?})",
            self.members.len(),
            self.knock_requests.len(),
            self.local_aliases.len(),
            self.in_spaces.len(),
            self.allow,
            self.image_packs.len(),
            self.retention,
            self.avatar_url.is_some(),
            self.members_loading,
            self.space
        )
    }
}

#[cfg(test)]
mod tests;
