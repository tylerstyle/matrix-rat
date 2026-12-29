//! Room management: joining, creating, leaving, inviting, and the details of a room
//! (members, roles, what we may do there).

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::config::RequestConfig;
use matrix_sdk::deserialized_responses::RawSyncOrStrippedState;
use matrix_sdk::notification_settings::{NotificationSettings, RoomNotificationMode};
use matrix_sdk::ruma::api::client::membership::get_member_events;
use matrix_sdk::ruma::api::client::room::aliases::v3::Request as AliasesRequest;
use matrix_sdk::ruma::api::client::room::create_room::v3::{Request as CreateRequest, RoomPreset};
use matrix_sdk::ruma::api::client::room::upgrade_room::v3::Request as UpgradeRequest;
use matrix_sdk::ruma::api::error::{ErrorBody, ErrorKind};
use matrix_sdk::ruma::events::InitialStateEvent;
use matrix_sdk::ruma::events::direct::DirectUserIdentifier;
use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
use matrix_sdk::ruma::events::room::history_visibility::HistoryVisibility;
use matrix_sdk::ruma::events::room::join_rules::JoinRule;
use matrix_sdk::ruma::events::room::member::{MembershipState, RoomMemberEvent};
use matrix_sdk::ruma::events::room::power_levels::{RoomPowerLevels, UserPowerLevel};
use matrix_sdk::ruma::events::room::tombstone::RoomTombstoneEventContent;
use matrix_sdk::ruma::events::{MessageLikeEventType, StateEventType, TimelineEventType};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{
    Int, OwnedRoomAliasId, OwnedRoomOrAliasId, OwnedServerName, OwnedUserId, RoomAliasId, RoomId,
    RoomOrAliasId, RoomVersionId, ServerName, UInt, UserId,
};
use matrix_sdk::{
    Client, NotificationSettingsError, Room, RoomMemberships, RoomState, SendOutsideWasm,
};
use matrix_sdk_ui::spaces::SpaceService;
use tokio::sync::{Notify, watch};

use super::MatrixEvent;
use super::access::{KnownRules, RoomAllow, RoomGuestAccess};
use super::crypto_handle::CryptoHandle;
use super::direct::{Door, Unsaid};
use super::directory::map_room_state;
use super::invite::{Asked, Doubt, InviteFailed, PastMessages, PastShared};
use super::on_server;
use super::own_lists::DirectChats;
use super::requests::{self, STEP};
use super::spaces::{SpaceDetails, SpaceEdit};
use crate::model::RoomPower;
use crate::picture_metadata::Metadata;
use crate::rt::{self, JoinHandle};
use crate::text::{sanitize, sanitize_line, truncate};
use crate::time::Instant;
use crate::way_out::WayOut;

mod leaving;
#[cfg(all(test, not(target_family = "wasm")))]
mod while_fenced;

/// Above this many members, the list is asked for again at most this often while the
/// room info is open: the request is a big one.
const LARGE_ROOM: u64 = 1000;
const LARGE_ROOM_REFETCH: Duration = Duration::from_secs(60);
/// Rooms with more members than this are not asked for their complete list at all;
/// the view shows the members known here and says so.
const MAX_MEMBERS: u64 = 20_000;
/// Why a room does not become a direct chat in which there is nobody else, not even invited.
const ALONE: &str = "Nobody else is in this room: it cannot be a direct chat.";
/// How long the server gets to send a member list.
const MEMBERS_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest piece of a server's own words that is passed on to the user.
const SERVER_TEXT: usize = 160;
/// Servers named in a join request; more only make it longer.
const VIA_MAX: usize = 5;
/// How long the server gets to make the new room of an upgrade: it copies the old
/// room's state over, which takes a while in a big room. Asked once, never again on its
/// own: a second request would make a second new room.
const UPGRADE_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a command that may rightly take long gets in all: joining, making or leaving a
/// room, a picture to upload, an upgrade (the suggested version, then [`UPGRADE_TIMEOUT`]).
/// No other one gets more. The browser's SDK bounds no request at all, and natively a 429
/// may ask for minutes.
pub(super) const TASK_BUDGET: Duration = Duration::from_secs(180);
/// How long a change gets that is several requests in a row.
pub(super) const STEPS: Duration = STEP.saturating_mul(2);

/// How long a command may take in all, and what the user is told after that.
#[derive(Clone, Copy)]
pub(super) struct Limit {
    time: Duration,
    /// Of a change, what the server may have done all the same, as in "It is not known
    /// whether the room was renamed".
    done: Option<&'static str>,
}

impl Limit {
    /// For a command that only asks.
    const fn asks(time: Duration) -> Self {
        Self { time, done: None }
    }

    /// For one that changes something on the server.
    pub(super) const fn changes(time: Duration, done: &'static str) -> Self {
        Self {
            time,
            done: Some(done),
        }
    }

    /// Why the command `failed`, for the user. The SDK gives one request less time than
    /// some commands get: after a change that ran out of that, too, nobody knows whether it
    /// was made.
    pub(super) fn told(self, failed: Failed) -> String {
        match self.done {
            Some(done) => failed.or_done(done),
            None => failed.could_not(),
        }
    }
}

pub enum ManageCmd {
    /// Join by `#alias:server` or `!id:server`. Answered with [`ManageEvent::Opened`].
    Join {
        /// Comes back with the answer, so that it reaches who asked and nobody else.
        request: u64,
        target: String,
        via: Vec<String>,
    },
    /// Open the direct chat with this user. Answered with [`ManageEvent::Opened`], or
    /// with [`ManageEvent::NoDirectChat`] if there is none and `create` is off.
    DirectChat {
        request: u64,
        user_id: String,
        /// Make a new chat (a room and an invitation) if there is none.
        create: bool,
    },
    /// Create a room. Answered with [`ManageEvent::Opened`].
    Create {
        request: u64,
        name: String,
        topic: Option<String>,
        /// The part of the address before the colon; makes the room public.
        alias: Option<String>,
        /// Only for private rooms.
        encrypted: bool,
    },
    /// Leave (or decline the invitation) and forget. Answered with [`ManageEvent::Left`].
    Leave {
        room_id: String,
    },
    /// Send the room's details now and whenever they change, until [`Self::StopInfo`]
    /// or the next request.
    Info {
        room_id: String,
    },
    StopInfo,
    /// Find out what someone invited to the room now could read of its past. Answered
    /// with [`ManageEvent::PastMessages`].
    PastMessages {
        request: u64,
        room_id: String,
    },
    /// Find out whether there is something to tell the user before this person is sent the
    /// keys to the room's past. Answered with [`ManageEvent::PersonChecked`].
    CheckPerson {
        request: u64,
        room_id: String,
        user_id: String,
    },
    /// Invite someone. Answered with [`ManageEvent::Invited`].
    Invite {
        request: u64,
        room_id: String,
        user_id: String,
        /// Send them the keys to past messages first, where the room's can be shared.
        share: bool,
        /// What the user was told about the person, and wants to share despite. The worker
        /// looks for itself, and shares nothing if it finds anything else.
        despite: Option<Doubt>,
    },
    /// Remove someone from the room, with an optional reason. Answered with
    /// [`ManageEvent::StepDone`], like every step on a person. The rest is answered with
    /// [`ManageEvent::Done`], but for the few that say otherwise.
    Kick {
        request: u64,
        room_id: String,
        user_id: String,
        reason: Option<String>,
    },
    /// Ban someone from the room, with an optional reason.
    Ban {
        request: u64,
        room_id: String,
        user_id: String,
        reason: Option<String>,
    },
    /// Unban a previously banned member from the room, with an optional reason.
    Unban {
        request: u64,
        room_id: String,
        user_id: String,
        reason: Option<String>,
    },
    /// Change a member's power level in the room (`0`, `50`, `100`).
    SetRole {
        request: u64,
        room_id: String,
        user_id: String,
        level: i64,
    },
    SetName {
        room_id: String,
        name: String,
    },
    SetOwnName {
        room_id: String,
        name: Option<String>,
    },
    SetTopic {
        room_id: String,
        topic: String,
    },
    SetFavourite {
        room_id: String,
        on: bool,
    },
    SetLowPriority {
        room_id: String,
        on: bool,
    },
    SetNotify {
        room_id: String,
        level: NotifyLevel,
    },
    /// Fetches a preview summary of a room before joining or knocking.
    Preview {
        request: u64,
        target: String,
        via: Vec<String>,
    },
    /// Asks to join a knock-enabled room with an optional reason.
    Knock {
        request: u64,
        target: String,
        via: Vec<String>,
        reason: Option<String>,
    },
    /// Accept an incoming knock request by inviting the user, with past messages where
    /// they can be shared. Answered with [`ManageEvent::Invited`].
    AcceptKnock {
        request: u64,
        room_id: String,
        user_id: String,
        /// As in [`Self::Invite`], with `despite`. On until the user was asked.
        share: bool,
        despite: Option<Doubt>,
    },
    /// Decline an incoming knock request.
    DeclineKnock {
        request: u64,
        room_id: String,
        user_id: String,
    },
    /// Decline an incoming knock request and ban the user, with an optional reason.
    BanKnock {
        request: u64,
        room_id: String,
        user_id: String,
        reason: Option<String>,
    },
    /// Change `m.room.join_rules`. Of its list of spaces, only what the user added and
    /// removed: the rest is the room's as the server has it.
    SetJoinRule {
        room_id: String,
        rule: RoomJoinRule,
        add: Vec<String>,
        remove: Vec<String>,
    },
    /// Change `m.room.guest_access`.
    SetGuestAccess {
        room_id: String,
        access: RoomGuestAccess,
    },
    /// List the room in the homeserver's public directory, or take it out.
    SetListed {
        room_id: String,
        listed: bool,
    },
    /// Ask the server for what the sync does not bring: whether the room is in the public
    /// directory, and guest access. Answered with [`ManageEvent::Access`].
    Access {
        request: u64,
        room_id: String,
    },
    /// Change `m.room.history_visibility`.
    SetHistoryVisibility {
        room_id: String,
        visibility: RoomHistory,
    },
    /// Turn room encryption on permanently (`m.room.encryption`).
    EnableEncryption {
        room_id: String,
    },
    /// Upload and set the room's avatar picture (`m.room.avatar`), from disk or from
    /// memory.
    SetRoomAvatar {
        room_id: String,
        source: crate::files::Source,
        /// Whether it goes without its metadata, as the setting is.
        metadata: Metadata,
    },
    /// Remove the room's avatar picture.
    RemoveRoomAvatar {
        room_id: String,
    },
    /// Update `m.room.canonical_alias` (`alias` + `alt_aliases`).
    SetAddresses {
        room_id: String,
        canonical: Option<String>,
        alt_aliases: Vec<String>,
    },
    /// Create a local directory alias (`#name:our-homeserver`) pointing to this room.
    CreateLocalAlias {
        room_id: String,
        alias: String,
    },
    /// Delete a local directory alias from our homeserver.
    DeleteLocalAlias {
        room_id: String,
        alias: String,
    },
    /// Mark or unmark the room as a direct chat in `m.direct`.
    SetDirect {
        room_id: String,
        direct: bool,
    },
    /// Update `m.room.power_levels` thresholds while protecting creator / self-lockout rules.
    SetPermissions {
        room_id: String,
        edit: PermissionsEdit,
    },
    /// Create a space. Answered with [`ManageEvent::SpaceCreated`].
    CreateSpace {
        request: u64,
        name: String,
        topic: Option<String>,
        /// The part of the address before the colon; makes the space public.
        alias: Option<String>,
    },
    /// Put a room into a space, take it out, or suggest it. Answered with
    /// [`ManageEvent::SpaceEdited`].
    EditSpace {
        request: u64,
        space_id: String,
        child_id: String,
        edit: SpaceEdit,
    },
    /// Join the room that `room_id` continues in, as its tombstone names it, through the
    /// server of whoever closed it. Answered with [`ManageEvent::Opened`].
    FollowTombstone {
        request: u64,
        room_id: String,
    },
    /// Upgrade the room to the server's default room version: the server makes a new
    /// room and closes this one with a tombstone that points there. Answered with
    /// [`ManageEvent::Opened`], with the new room.
    Upgrade {
        request: u64,
        room_id: String,
    },
}

/// Prints what kind of command it is, never which room, names, topics or who is being
/// written to.
impl std::fmt::Debug for ManageCmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.shown(false))
    }
}

impl ManageCmd {
    /// The command's name alone, for the log.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Join { .. } => "Join",
            Self::DirectChat { .. } => "DirectChat",
            Self::Create { .. } => "Create",
            Self::Leave { .. } => "Leave",
            Self::Info { .. } => "Info",
            Self::StopInfo => "StopInfo",
            Self::PastMessages { .. } => "PastMessages",
            Self::CheckPerson { .. } => "CheckPerson",
            Self::Invite { .. } => "Invite",
            Self::Kick { .. } => "Kick",
            Self::Ban { .. } => "Ban",
            Self::Unban { .. } => "Unban",
            Self::SetRole { .. } => "SetRole",
            Self::SetName { .. } => "SetName",
            Self::SetOwnName { .. } => "SetOwnName",
            Self::SetTopic { .. } => "SetTopic",
            Self::SetFavourite { .. } => "SetFavourite",
            Self::SetLowPriority { .. } => "SetLowPriority",
            Self::SetNotify { .. } => "SetNotify",
            Self::Preview { .. } => "Preview",
            Self::Knock { .. } => "Knock",
            Self::AcceptKnock { .. } => "AcceptKnock",
            Self::DeclineKnock { .. } => "DeclineKnock",
            Self::BanKnock { .. } => "BanKnock",
            Self::SetJoinRule { .. } => "SetJoinRule",
            Self::SetGuestAccess { .. } => "SetGuestAccess",
            Self::SetListed { .. } => "SetListed",
            Self::Access { .. } => "Access",
            Self::SetHistoryVisibility { .. } => "SetHistoryVisibility",
            Self::EnableEncryption { .. } => "EnableEncryption",
            Self::SetRoomAvatar { .. } => "SetRoomAvatar",
            Self::RemoveRoomAvatar { .. } => "RemoveRoomAvatar",
            Self::SetAddresses { .. } => "SetAddresses",
            Self::CreateLocalAlias { .. } => "CreateLocalAlias",
            Self::DeleteLocalAlias { .. } => "DeleteLocalAlias",
            Self::SetDirect { .. } => "SetDirect",
            Self::SetPermissions { .. } => "SetPermissions",
            Self::CreateSpace { .. } => "CreateSpace",
            Self::EditSpace { .. } => "EditSpace",
            Self::FollowTombstone { .. } => "FollowTombstone",
            Self::Upgrade { .. } => "Upgrade",
        }
    }

    /// Like `Debug`, with the room's id, for tests to tell commands apart.
    #[cfg(test)]
    pub fn describe(&self) -> String {
        self.shown(true)
    }

    /// `ids`: with the room's id, which only tests may ask for.
    pub(super) fn shown(&self, ids: bool) -> String {
        let room = |room_id: &str| ids.then(|| room_id.to_owned());
        let reason = |reason: &Option<String>| Some(format!("reason: {}", reason.is_some()));
        let parts = match self {
            Self::Join { via, .. } => vec![Some(format!("via {} servers", via.len()))],
            Self::DirectChat { create, .. } => vec![Some(format!("create: {create}"))],
            Self::Create { alias, .. } => vec![Some(format!("public: {}", alias.is_some()))],
            Self::StopInfo => vec![],
            Self::Leave { room_id }
            | Self::Info { room_id }
            | Self::SetName { room_id, .. }
            | Self::SetOwnName { room_id, .. }
            | Self::SetTopic { room_id, .. }
            | Self::DeclineKnock { room_id, .. }
            | Self::EnableEncryption { room_id }
            | Self::SetRoomAvatar { room_id, .. }
            | Self::RemoveRoomAvatar { room_id }
            | Self::CreateLocalAlias { room_id, .. }
            | Self::DeleteLocalAlias { room_id, .. }
            | Self::SetPermissions { room_id, .. } => vec![room(room_id)],
            Self::Invite {
                room_id,
                share,
                despite,
                ..
            }
            | Self::AcceptKnock {
                room_id,
                share,
                despite,
                ..
            } => vec![
                room(room_id),
                Some(format!("share: {share}")),
                despite.as_ref().map(|doubt| format!("despite: {doubt:?}")),
            ],
            Self::Kick {
                room_id, reason: r, ..
            }
            | Self::Ban {
                room_id, reason: r, ..
            }
            | Self::Unban {
                room_id, reason: r, ..
            }
            | Self::BanKnock {
                room_id, reason: r, ..
            } => vec![room(room_id), reason(r)],
            Self::SetRole { room_id, level, .. } => vec![room(room_id), Some(level.to_string())],
            Self::SetFavourite { room_id, on } | Self::SetLowPriority { room_id, on } => {
                vec![room(room_id), Some(on.to_string())]
            }
            Self::SetNotify { room_id, level } => vec![room(room_id), Some(format!("{level:?}"))],
            Self::Preview { request, via, .. } => vec![
                Some(format!("request {request}")),
                Some(format!("via {} servers", via.len())),
            ],
            Self::Knock {
                request,
                via,
                reason: r,
                ..
            } => vec![
                Some(format!("request {request}")),
                Some(format!("via {} servers", via.len())),
                reason(r),
            ],
            Self::SetJoinRule {
                room_id,
                rule,
                add,
                remove,
            } => vec![
                room(room_id),
                Some(format!("{rule:?}")),
                Some(format!("add: {}", add.len())),
                Some(format!("remove: {}", remove.len())),
            ],
            Self::SetGuestAccess { room_id, access } => {
                vec![room(room_id), Some(format!("{access:?}"))]
            }
            Self::SetListed { room_id, listed } => vec![room(room_id), Some(listed.to_string())],
            Self::SetHistoryVisibility {
                room_id,
                visibility,
            } => vec![room(room_id), Some(format!("{visibility:?}"))],
            Self::SetAddresses {
                room_id,
                canonical,
                alt_aliases,
            } => vec![
                room(room_id),
                Some(format!("main: {}", canonical.is_some())),
                Some(format!("alt: {}", alt_aliases.len())),
            ],
            Self::SetDirect { room_id, direct } => vec![room(room_id), Some(direct.to_string())],
            Self::CreateSpace { request, alias, .. } => vec![
                Some(format!("request {request}")),
                Some(format!("public: {}", alias.is_some())),
            ],
            Self::EditSpace {
                request,
                space_id,
                child_id,
                edit,
            } => vec![
                Some(format!("request {request}")),
                room(space_id),
                room(child_id),
                Some(format!("{edit:?}")),
            ],
            Self::FollowTombstone { request, room_id }
            | Self::Upgrade { request, room_id }
            | Self::PastMessages { request, room_id }
            | Self::CheckPerson {
                request, room_id, ..
            }
            | Self::Access { request, room_id } => {
                vec![Some(format!("request {request}")), room(room_id)]
            }
        };
        crate::logsafe::shape(self.name(), parts)
    }
}

/// Which change a [`ManageEvent::Done`] or [`ManageEvent::StepDone`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Invite,
    Kick,
    Ban,
    Unban,
    SetRole,
    AcceptKnock,
    DeclineKnock,
    BanKnock,
    Name,
    OwnName,
    Topic,
    Favourite(bool),
    LowPriority(bool),
    Notify,
    JoinRule,
    HistoryVisibility,
    GuestAccess(RoomGuestAccess),
    /// Listed in the public directory, or no longer.
    Listed(bool),
    EnableEncryption,
    RoomAvatar,
    RemoveRoomAvatar,
    Addresses,
    CreateLocalAlias,
    DeleteLocalAlias,
    Direct(bool),
    Permissions,
}

pub enum ManageEvent {
    /// A join, a direct chat or a new room: the id of the room to show, or what went
    /// wrong, in words for the user.
    Opened {
        request: u64,
        result: Result<String, String>,
    },
    /// There is no direct chat with this user, and none was to be made.
    NoDirectChat { request: u64, user_id: String },
    Left {
        room_id: String,
        /// By what we were in the room when that began.
        way: WayOut,
        result: Result<(), String>,
    },
    Done {
        room_id: String,
        change: Change,
        result: Result<(), String>,
    },
    /// What became of a step on a person. Several can be under way in one room, also on the
    /// same person: the number tells whose answer it is.
    StepDone {
        request: u64,
        room_id: String,
        change: Change,
        result: Result<(), String>,
    },
    /// What someone invited to the room could read of its past.
    PastMessages { request: u64, past: PastMessages },
    /// What there is to tell the user before the person asked about is sent the keys to
    /// past messages, if anything.
    PersonChecked { request: u64, doubt: Option<Doubt> },
    /// Someone was invited, or not: by [`ManageCmd::Invite`] or [`ManageCmd::AcceptKnock`],
    /// as `change` says.
    Invited {
        request: u64,
        room_id: String,
        user_id: String,
        change: Change,
        result: Result<PastShared, InviteFailed>,
    },
    Info {
        room_id: String,
        result: Result<Box<RoomDetails>, String>,
    },
    /// The room whose info is watched is one we are no longer in: left, or removed.
    Gone { room_id: String },
    /// Whether the room is in the public directory, and guest access, or for each why
    /// that is not known.
    Access {
        request: u64,
        room_id: String,
        listed: Result<bool, String>,
        guests: Result<RoomGuestAccess, String>,
    },
    Preview {
        request: u64,
        result: Result<Box<super::directory::RoomPreview>, String>,
    },
    Knocked {
        request: u64,
        result: Result<String, String>,
    },
    /// The id of the new space, or what went wrong.
    SpaceCreated {
        request: u64,
        result: Result<String, String>,
    },
    SpaceEdited {
        request: u64,
        space_id: String,
        child_id: String,
        edit: SpaceEdit,
        result: Result<(), String>,
    },
}

impl std::fmt::Debug for ManageEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Opened { request, result } => {
                write!(f, "Opened(request {request}, ok: {})", result.is_ok())
            }
            Self::NoDirectChat { request, .. } => write!(f, "NoDirectChat(request {request})"),
            // Which room stays out of logs.
            Self::Left { result, .. } => write!(f, "Left(ok: {})", result.is_ok()),
            Self::Done { change, result, .. } => {
                write!(f, "Done({change:?}, ok: {})", result.is_ok())
            }
            // Whom it was done to is not even in it.
            Self::StepDone {
                request,
                change,
                result,
                ..
            } => write!(
                f,
                "StepDone(request {request}, {change:?}, ok: {})",
                result.is_ok()
            ),
            Self::PastMessages { request, past } => {
                write!(f, "PastMessages(request {request}, {past:?})")
            }
            Self::PersonChecked { request, doubt } => {
                write!(f, "PersonChecked(request {request}, {doubt:?})")
            }
            Self::Invited { change, result, .. } => write!(f, "Invited({change:?}, {result:?})"),
            Self::Info { result, .. } => match result {
                Ok(details) => write!(f, "Info({details:?})"),
                Err(_) => f.write_str("Info(failed)"),
            },
            Self::Gone { .. } => f.write_str("Gone"),
            Self::Access {
                request,
                listed,
                guests,
                ..
            } => write!(
                f,
                "Access(request {request}, listed ok: {}, guests ok: {})",
                listed.is_ok(),
                guests.is_ok()
            ),
            Self::Preview { request, result } => {
                write!(f, "Preview(request {request}, ok: {})", result.is_ok())
            }
            Self::Knocked { request, result } => {
                write!(f, "Knocked(request {request}, ok: {})", result.is_ok())
            }
            Self::SpaceCreated { request, result } => {
                write!(f, "SpaceCreated(request {request}, ok: {})", result.is_ok())
            }
            // Which space and which room stay out of logs.
            Self::SpaceEdited {
                request,
                edit,
                result,
                ..
            } => write!(
                f,
                "SpaceEdited(request {request}, {edit:?}, ok: {})",
                result.is_ok()
            ),
        }
    }
}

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
    pub(super) fn name(self) -> Option<&'static str> {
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
    fn from_levels(levels: Option<&RoomPowerLevels>, own: &UserId) -> Self {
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

pub struct Manager {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    /// Keeps the open room info view current.
    watcher: Option<JoinHandle<()>>,
    /// Wakes the open room info watcher after local moderation or membership changes.
    refresh: Arc<Refresh>,
    own_room_names: super::people::OwnRoomNames,
    people_poke: Arc<Notify>,
    own_refresh: Arc<watch::Sender<u64>>,
    /// Rooms left in this session (see [`super::left`]).
    left: super::left::LeftRooms,
    /// The way to the SDK's own note of the rooms, for one that is left.
    crypto: CryptoHandle,
    /// The session's view of the push rules, which knows a change made here at once.
    notify: NotificationSettings,
    direct_chats: DirectChats,
    /// Changes to a room's levels, one at a time.
    level_turns: super::levels::Turns,
    /// Has the session make the room list again.
    relist: Arc<Notify>,
    /// Tracks the session's space hierarchy for joined ancestor lookup.
    space_service: Arc<SpaceService>,
    /// What is known of the rooms' bridges: a bridged room is not upgraded from here.
    bridges: super::bridge::BridgeStates,
    /// For the sake of the write fence, where something is asked that the SDK writes down.
    door: Door,
    /// The commands still running (see `handle`). They hold the session's client: given
    /// up with the session (see `stop`).
    tasks: rt::JoinSet<()>,
    /// [`TASK_BUDGET`]; shorter in tests.
    task_budget: Duration,
}

/// Wakes the open room info watcher when the watched room changes.
pub struct Refresh {
    tx: watch::Sender<u64>,
    watched: std::sync::Mutex<Option<String>>,
}

impl Refresh {
    fn new() -> Self {
        let (tx, _) = watch::channel(0u64);
        Self {
            tx,
            watched: std::sync::Mutex::new(None),
        }
    }

    fn watch(&self, room_id: &str) -> watch::Receiver<u64> {
        let mut watched = self.watched.lock().unwrap_or_else(|e| e.into_inner());
        *watched = Some(room_id.to_owned());
        self.tx.subscribe()
    }

    fn clear(&self) {
        *self.watched.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn bump(&self, room_id: &str) {
        let is_watched = self
            .watched
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_deref()
            == Some(room_id);
        if is_watched {
            self.tx.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    fn bump_watched(&self) {
        if self
            .watched
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
        {
            self.tx.send_modify(|n| *n = n.wrapping_add(1));
        }
    }
}

pub(super) fn bump_refresh(refresh: &Refresh, room_id: &str) {
    refresh.bump(room_id);
}

/// Asks the room watched, whichever it is, to look again.
pub(super) fn bump_watched(refresh: &Refresh) {
    refresh.bump_watched();
}

impl Manager {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: Client,
        events: crate::matrix::MatrixEventTx,
        own_room_names: super::people::OwnRoomNames,
        people_poke: Arc<Notify>,
        own_refresh: Arc<watch::Sender<u64>>,
        left: super::left::LeftRooms,
        notify: NotificationSettings,
        relist: Arc<Notify>,
        space_service: Arc<SpaceService>,
    ) -> Self {
        Self {
            client,
            events,
            watcher: None,
            refresh: Arc::new(Refresh::new()),
            own_room_names,
            people_poke,
            own_refresh,
            left,
            crypto: CryptoHandle::default(),
            notify,
            direct_chats: DirectChats::default(),
            level_turns: super::levels::Turns::default(),
            relist,
            space_service,
            bridges: super::bridge::BridgeStates::default(),
            door: Door::default(),
            tasks: rt::JoinSet::new(),
            task_budget: TASK_BUDGET,
        }
    }

    /// With what the whole session changes its direct chats by.
    pub(super) fn with_direct_chats(mut self, direct_chats: DirectChats) -> Self {
        self.direct_chats = direct_chats;
        self
    }

    /// With the way to what is inside the session's client.
    pub(super) fn with_crypto(mut self, crypto: CryptoHandle) -> Self {
        self.crypto = crypto;
        self
    }

    /// With the session's knowledge of bridges (the default knows only the store's).
    pub(super) fn with_bridges(mut self, bridges: super::bridge::BridgeStates) -> Self {
        self.bridges = bridges;
        self
    }

    /// With the session's door (the default never closes).
    pub(super) fn with_door(mut self, door: Door) -> Self {
        self.door = door;
        self
    }

    pub fn refresh_signal(&self) -> Arc<Refresh> {
        self.refresh.clone()
    }

    /// At the end of the session: the room info view stops being kept current, and
    /// the commands still running are given up.
    pub fn stop(&mut self) {
        self.stop_info();
        self.tasks.abort_all();
    }

    /// The room info view is closed, or another is opened: it stops being kept current.
    /// What a command started on the server carries on.
    fn stop_info(&mut self) {
        self.refresh.clear();
        if let Some(watcher) = self.watcher.take() {
            watcher.abort();
        }
    }

    /// Starts `work` among [`Self::tasks`] under `run_or_reply_on_panic` so a panic always
    /// delivers `fallback` (clearing modal `busy` state), as does work that runs out of its
    /// `limit`, saying so: the popup waiting for it would wait for ever on a request the
    /// browser never gives up.
    fn spawn_guarded_task(
        &mut self,
        label: &'static str,
        limit: Limit,
        work: impl std::future::Future<Output = ()> + SendOutsideWasm + 'static,
        fallback: ManageEvent,
    ) {
        let time = limit.time.min(self.task_budget);
        self.spawn_guarded(label, Some(Limit { time, ..limit }), work, fallback);
    }

    /// [`Self::spawn_guarded_task`]; without a `limit`, for work that must not be cut off
    /// half-way and bounds itself.
    fn spawn_guarded(
        &mut self,
        label: &'static str,
        limit: Option<Limit>,
        work: impl std::future::Future<Output = ()> + SendOutsideWasm + 'static,
        fallback: ManageEvent,
    ) {
        while self.tasks.try_join_next().is_some() {}
        let events = self.events.clone();
        let events_late = self.events.clone();
        // Told once: either the work ran out of time or it panicked, never both.
        let fallback = Arc::new(std::sync::Mutex::new(Some(fallback)));
        let fallback_late = Arc::clone(&fallback);
        let bounded = async move {
            let Some(limit) = limit else {
                return work.await;
            };
            if rt::timeout(limit.time, work).await.is_err() {
                tracing::warn!(task = label, why = %crate::logsafe::TIMED_OUT, "room management gave up");
                if let Some(fallback) = crate::locks::lock_or_recover(&fallback_late).take() {
                    let _ = events_late.send(MatrixEvent::Manage(too_slow(fallback, limit.done)));
                }
            }
        };
        self.tasks.spawn(async move {
            crate::reply_guard::run_or_reply_on_panic(label, bounded, move || {
                if let Some(fallback) = crate::locks::lock_or_recover(&fallback).take() {
                    let _ = events.send(MatrixEvent::Manage(fallback));
                }
            })
            .await;
        });
    }

    /// Every command runs in a task of its own: none of them may hold up the session.
    pub fn handle(&mut self, command: ManageCmd) {
        tracing::debug!(command = command.name(), "room management");
        let client = self.client.clone();
        let events = self.events.clone();
        let emit = move |event: ManageEvent| {
            let _ = events.send(MatrixEvent::Manage(event));
        };
        match command {
            ManageCmd::Join {
                request,
                target,
                via,
            } => {
                let (left, direct) = (self.left.clone(), self.direct_chats.clone());
                let limit = Limit::changes(TASK_BUDGET, "you joined the room");
                self.spawn_guarded_task(
                    "manage::join",
                    limit,
                    async move {
                        let result = join(&client, &left, &direct, &target, &via).await;
                        // Joined (again): no longer a room that was left.
                        if let Ok(room_id) = &result
                            && let Ok(room_id) = <&RoomId>::try_from(room_id.as_str())
                        {
                            left.clear(room_id);
                        }
                        let result = result.map_err(|err| limit.told(err));
                        emit(ManageEvent::Opened { request, result });
                    },
                    ManageEvent::Opened {
                        request,
                        result: Err("Could not join the room.".to_owned()),
                    },
                );
            }
            ManageCmd::FollowTombstone { request, room_id } => {
                let (left, direct) = (self.left.clone(), self.direct_chats.clone());
                let limit = Limit::changes(TASK_BUDGET, "you joined the replacement room");
                self.spawn_guarded_task(
                    "manage::follow_tombstone",
                    limit,
                    async move {
                        let result = follow_tombstone(&client, &left, &direct, &room_id).await;
                        if let Ok(room_id) = &result
                            && let Ok(room_id) = <&RoomId>::try_from(room_id.as_str())
                        {
                            left.clear(room_id);
                        }
                        let result = result.map_err(|err| limit.told(err));
                        emit(ManageEvent::Opened { request, result });
                    },
                    ManageEvent::Opened {
                        request,
                        result: Err("Could not open the replacement room.".to_owned()),
                    },
                );
            }
            ManageCmd::Upgrade { request, room_id } => {
                let bridges = self.bridges.clone();
                let limit = Limit::changes(TASK_BUDGET, "the room was upgraded");
                self.spawn_guarded_task(
                    "manage::upgrade",
                    limit,
                    async move {
                        let result = upgrade(&client, &bridges, &room_id).await;
                        let result = result.map_err(|err| limit.told(err));
                        emit(ManageEvent::Opened { request, result });
                    },
                    ManageEvent::Opened {
                        request,
                        result: Err("Could not upgrade the room.".to_owned()),
                    },
                );
            }
            ManageCmd::DirectChat {
                request,
                user_id,
                create,
            } => {
                let (left, direct) = (self.left.clone(), self.direct_chats.clone());
                let door = self.door.clone();
                let limit = if create {
                    Limit::changes(TASK_BUDGET, "the chat was started")
                } else {
                    Limit::asks(TASK_BUDGET)
                };
                self.spawn_guarded_task(
                    "manage::direct_chat",
                    limit,
                    async move {
                        let chat = direct_chat(&client, &left, &door, &direct, &user_id, create);
                        emit(match chat.await {
                            Ok(Some(room_id)) => ManageEvent::Opened {
                                request,
                                result: Ok(room_id),
                            },
                            Ok(None) => ManageEvent::NoDirectChat { request, user_id },
                            Err(err) => ManageEvent::Opened {
                                request,
                                result: Err(limit.told(err)),
                            },
                        });
                    },
                    ManageEvent::Opened {
                        request,
                        result: Err("Could not open the direct chat.".to_owned()),
                    },
                );
            }
            ManageCmd::Create {
                request,
                name,
                topic,
                alias,
                encrypted,
            } => {
                let limit = Limit::changes(TASK_BUDGET, "the room was created");
                self.spawn_guarded_task(
                    "manage::create",
                    limit,
                    async move {
                        let result = create(&client, name, topic, alias, encrypted).await;
                        let result = result.map_err(|err| limit.told(err));
                        emit(ManageEvent::Opened { request, result });
                    },
                    ManageEvent::Opened {
                        request,
                        result: Err("Could not create the room.".to_owned()),
                    },
                );
            }
            ManageCmd::Leave { room_id } => {
                let direct = self.direct_chats.clone();
                let leaving = leaving::Leaving {
                    crypto: self.crypto.clone(),
                    left: self.left.clone(),
                };
                let room_fail = room_id.clone();
                let there = RoomId::parse(&room_id).ok();
                let there = there.and_then(|room_id| client.get_room(&room_id));
                let way = WayOut::from(map_room_state(there.map(|room| room.state())));
                let limit = Limit::changes(TASK_BUDGET, way.unsure());
                self.spawn_guarded_task(
                    "manage::leave",
                    limit,
                    async move {
                        let result = leave(&client, &direct, &leaving, &room_id, way).await;
                        let result = result.map_err(|err| limit.told(err));
                        emit(ManageEvent::Left {
                            room_id,
                            way,
                            result,
                        });
                    },
                    ManageEvent::Left {
                        room_id: room_fail,
                        way,
                        result: Err(way.broke_off().to_owned()),
                    },
                );
            }
            ManageCmd::Preview {
                request,
                target,
                via,
            } => {
                let (left, door) = (self.left.clone(), self.door.clone());
                self.spawn_guarded_task(
                    "manage::preview",
                    Limit::asks(TASK_BUDGET),
                    async move {
                        let preview =
                            super::directory::fetch_preview(&client, &left, &door, &target, via);
                        let result = preview.await.map(Box::new);
                        emit(ManageEvent::Preview { request, result });
                    },
                    ManageEvent::Preview {
                        request,
                        result: Err("Could not load the room preview.".to_owned()),
                    },
                );
            }
            ManageCmd::Knock {
                request,
                target,
                via,
                reason,
            } => {
                let limit = Limit::changes(TASK_BUDGET, "the request to join went out");
                self.spawn_guarded_task(
                    "manage::knock",
                    limit,
                    async move {
                        let result = super::directory::knock(&client, &target, via, reason).await;
                        let result = result.map_err(|err| limit.told(err));
                        emit(ManageEvent::Knocked { request, result });
                    },
                    ManageEvent::Knocked {
                        request,
                        result: Err("Could not ask to join the room.".to_owned()),
                    },
                );
            }
            ManageCmd::Info { room_id } => {
                self.stop_info();
                // Left in this session: whatever is still known of it here is stale. (An
                // invitation or a knock since is news, and can be looked at.)
                let gone = <&RoomId>::try_from(room_id.as_str())
                    .ok()
                    .and_then(|id| client.get_room(id))
                    .is_some_and(|room| self.left.gone(&room));
                if gone {
                    emit(ManageEvent::Info {
                        room_id,
                        result: Err("You are not in this room any more.".to_owned()),
                    });
                    return;
                }
                // Subscribe before spawning so changes arriving during the initial
                // store read still mark this watcher's receiver dirty.
                let refresh = self.refresh.watch(&room_id);
                let own_room_names = self.own_room_names.clone();
                let events = self.events.clone();
                let events_fail = events.clone();
                let room_fail = room_id.clone();
                let notify = self.notify.clone();
                let left = self.left.clone();
                let space_service = self.space_service.clone();
                let door = self.door.clone();
                self.watcher = Some(rt::spawn(async move {
                    crate::reply_guard::run_or_reply_on_panic(
                        "manage::watch",
                        watch(
                            client,
                            room_id,
                            events,
                            refresh,
                            own_room_names,
                            notify,
                            left,
                            space_service,
                            door,
                        ),
                        move || {
                            let _ = events_fail.send(MatrixEvent::Manage(ManageEvent::Info {
                                room_id: room_fail,
                                result: Err(
                                    "Room details stopped updating unexpectedly.".to_owned()
                                ),
                            }));
                        },
                    )
                    .await;
                }));
            }
            ManageCmd::StopInfo => self.stop_info(),
            ManageCmd::PastMessages { request, room_id } => {
                let door = self.door.clone();
                self.spawn_guarded_task(
                    "manage::past_messages",
                    Limit::asks(TASK_BUDGET),
                    async move {
                        let past = match room(&client, &room_id) {
                            Ok(room) => super::invite::past_messages(&room, &door).await,
                            Err(_) => PastMessages::Unknown,
                        };
                        emit(ManageEvent::PastMessages { request, past });
                    },
                    ManageEvent::PastMessages {
                        request,
                        past: PastMessages::Unknown,
                    },
                );
            }
            ManageCmd::CheckPerson {
                request,
                room_id,
                user_id,
            } => {
                self.spawn_guarded_task(
                    "manage::check_person",
                    Limit::asks(TASK_BUDGET),
                    async move {
                        let doubt = match room(&client, &room_id) {
                            Ok(room) => super::invite::doubt(&room, &user_id).await,
                            Err(_) => Some(Doubt::Unchecked),
                        };
                        emit(ManageEvent::PersonChecked { request, doubt });
                    },
                    ManageEvent::PersonChecked {
                        request,
                        doubt: Some(Doubt::Unchecked),
                    },
                );
            }
            ManageCmd::Invite {
                request,
                room_id,
                user_id,
                share,
                despite,
            } => self.spawn_invitation(request, Change::Invite, room_id, user_id, share, despite),
            ManageCmd::Kick {
                request,
                room_id,
                user_id,
                reason,
            } => {
                let clean = clean_reason(reason.as_deref());
                self.spawn_member_action(
                    PersonStep::new(request, room_id, Change::Kick),
                    user_id,
                    "remove",
                    Limit::changes(STEP, "they were removed"),
                    move |r, u| async move { r.kick_user(&u, clean.as_deref()).await },
                );
            }
            ManageCmd::Ban {
                request,
                room_id,
                user_id,
                reason,
            } => {
                let clean = clean_reason(reason.as_deref());
                self.spawn_member_action(
                    PersonStep::new(request, room_id, Change::Ban),
                    user_id,
                    "ban",
                    Limit::changes(STEP, "they were banned"),
                    move |r, u| async move { r.ban_user(&u, clean.as_deref()).await },
                );
            }
            ManageCmd::Unban {
                request,
                room_id,
                user_id,
                reason,
            } => {
                let clean = clean_reason(reason.as_deref());
                self.spawn_member_action(
                    PersonStep::new(request, room_id, Change::Unban),
                    user_id,
                    "unban",
                    Limit::changes(STEP, "they were unbanned"),
                    move |r, u| async move { r.unban_user(&u, clean.as_deref()).await },
                );
            }
            // One click, so the room's own setting decides: who may read the past gets it,
            // which the line above the requests says before, and the answer after. Only where
            // there is something to say about the person does it stop to ask.
            ManageCmd::AcceptKnock {
                request,
                room_id,
                user_id,
                share,
                despite,
            } => self.spawn_invitation(
                request,
                Change::AcceptKnock,
                room_id,
                user_id,
                share,
                despite,
            ),
            ManageCmd::DeclineKnock {
                request,
                room_id,
                user_id,
            } => {
                self.spawn_member_action(
                    PersonStep::new(request, room_id, Change::DeclineKnock),
                    user_id,
                    "decline that join request",
                    Limit::changes(STEP, "the request to join was declined"),
                    |r, u| async move { r.kick_user(&u, None).await },
                );
            }
            ManageCmd::BanKnock {
                request,
                room_id,
                user_id,
                reason,
            } => {
                let clean = clean_reason(reason.as_deref());
                self.spawn_member_action(
                    PersonStep::new(request, room_id, Change::BanKnock),
                    user_id,
                    "ban that user",
                    Limit::changes(STEP, "they were banned"),
                    move |r, u| async move { r.ban_user(&u, clean.as_deref()).await },
                );
            }
            ManageCmd::SetRole {
                request,
                room_id,
                user_id,
                level,
            } => {
                let refresh = self.refresh.clone();
                let events_tx = self.events.clone();
                let step = PersonStep::new(request, room_id, Change::SetRole);
                let failed = step
                    .clone()
                    .answer(Err("Could not change that member's role.".to_owned()));
                let limit = Limit::changes(STEPS, "the role was changed");
                let turns = self.level_turns.clone();
                self.spawn_guarded_task(
                    "manage::set_role",
                    limit,
                    async move {
                        let change = async {
                            let level = Int::new(level)
                                .ok_or("Could not change role: power level out of range.")?;
                            let room = room(&client, &step.room_id)?;
                            let user = UserId::parse(&user_id).map_err(
                                |_| "Could not change that member's role: that is not a user ID.",
                            )?;
                            super::levels::set_role(&room, &turns, &user, level).await?;
                            emit_room_power(&events_tx, &room).await;
                            bump_refresh(&refresh, &step.room_id);
                            Ok::<_, Failed>(())
                        };
                        let result = change.await.map_err(|err| limit.told(err));
                        emit(step.answer(result));
                    },
                    failed,
                );
            }
            ManageCmd::SetName { room_id, name } => {
                let room_fail = room_id.clone();
                let limit = Limit::changes(STEP, "the room was renamed");
                self.spawn_guarded_task(
                    "manage::set_name",
                    limit,
                    async move {
                        let result = match room(&client, &room_id) {
                            Ok(room) => room
                                .set_name(sanitize_line(&name))
                                .await
                                .map(|_| ())
                                .map_err(|err| limit.told(failed("rename the room", &err))),
                            Err(err) => Err(err),
                        };
                        emit(ManageEvent::Done {
                            room_id,
                            change: Change::Name,
                            result,
                        });
                    },
                    ManageEvent::Done {
                        room_id: room_fail,
                        change: Change::Name,
                        result: Err("Could not rename the room.".to_owned()),
                    },
                );
            }
            ManageCmd::SetOwnName { room_id, name } => {
                let refresh = self.refresh.clone();
                let own_room_names = self.own_room_names.clone();
                let people_poke = self.people_poke.clone();
                let own_refresh = self.own_refresh.clone();
                let room_fail = room_id.clone();
                let limit = Limit::changes(STEPS, "your name in this room was changed");
                self.spawn_guarded_task(
                    "manage::set_own_name",
                    limit,
                    async move {
                        let result =
                            match super::people::set_room_display_name(&client, &room_id, name)
                                .await
                            {
                                Ok(applied) => {
                                    own_room_names.set(&room_id, applied);
                                    bump_refresh(&refresh, &room_id);
                                    own_refresh.send_modify(|n| *n = n.wrapping_add(1));
                                    people_poke.notify_one();
                                    Ok(())
                                }
                                Err(err) => Err(limit.told(err)),
                            };
                        emit(ManageEvent::Done {
                            room_id,
                            change: Change::OwnName,
                            result,
                        });
                    },
                    ManageEvent::Done {
                        room_id: room_fail,
                        change: Change::OwnName,
                        result: Err("Could not update your room display name.".to_owned()),
                    },
                );
            }
            ManageCmd::SetTopic { room_id, topic } => {
                let room_fail = room_id.clone();
                let limit = Limit::changes(STEP, "the topic was changed");
                self.spawn_guarded_task(
                    "manage::set_topic",
                    limit,
                    async move {
                        let result = match room(&client, &room_id) {
                            Ok(room) => room
                                .set_room_topic(&sanitize(&topic))
                                .await
                                .map(|_| ())
                                .map_err(|err| limit.told(failed("change the topic", &err))),
                            Err(err) => Err(err),
                        };
                        emit(ManageEvent::Done {
                            room_id,
                            change: Change::Topic,
                            result,
                        });
                    },
                    ManageEvent::Done {
                        room_id: room_fail,
                        change: Change::Topic,
                        result: Err("Could not change the topic.".to_owned()),
                    },
                );
            }
            ManageCmd::SetFavourite { room_id, on } => {
                self.spawn_tag(
                    room_id,
                    "change the favourites",
                    Change::Favourite(on),
                    Limit::changes(STEPS, "the favourites were changed"),
                    move |room| async move { room.set_is_favourite(on, None).await },
                );
            }
            ManageCmd::SetLowPriority { room_id, on } => {
                self.spawn_tag(
                    room_id,
                    "change low priority",
                    Change::LowPriority(on),
                    Limit::changes(STEPS, "low priority was changed"),
                    move |room| async move { room.set_is_low_priority(on, None).await },
                );
            }
            ManageCmd::SetNotify { room_id, level } => {
                let settings = self.notify.clone();
                let relist = self.relist.clone();
                let room_fail = room_id.clone();
                let limit = Limit::changes(STEPS, "the notifications of this room were changed");
                self.spawn_guarded_task(
                    "manage::set_notify",
                    limit,
                    async move {
                        let result = set_notify(&settings, &client, &room_id, level).await;
                        // The room list shows whether a room is muted. `settings` knows the
                        // change at once, but says nothing of it: only a change that comes
                        // with a sync is announced, and that can take a while.
                        if result.is_ok() {
                            relist.notify_one();
                        }
                        emit(ManageEvent::Done {
                            room_id,
                            change: Change::Notify,
                            result: result.map_err(|err| limit.told(err)),
                        });
                    },
                    ManageEvent::Done {
                        room_id: room_fail,
                        change: Change::Notify,
                        result: Err("Could not update room notifications.".to_owned()),
                    },
                );
            }
            ManageCmd::SetJoinRule {
                room_id,
                rule,
                add,
                remove,
            } => {
                self.spawn_setting(
                    room_id,
                    Change::JoinRule,
                    Limit::changes(STEPS, "who can join was changed"),
                    move |_, room| async move {
                        super::access::set_join_rule(&room, rule, &add, &remove).await
                    },
                );
            }
            ManageCmd::SetGuestAccess { room_id, access } => {
                self.spawn_setting(
                    room_id,
                    Change::GuestAccess(access),
                    Limit::changes(STEP, "guest access was changed"),
                    move |_, room| async move {
                        super::access::set_guest_access(&room, access).await
                    },
                );
            }
            ManageCmd::SetListed { room_id, listed } => {
                self.spawn_setting(
                    room_id,
                    Change::Listed(listed),
                    Limit::changes(STEP, "the public directory was changed"),
                    move |_, room| async move { super::access::set_listed(&room, listed).await },
                );
            }
            ManageCmd::Access { request, room_id } => {
                let room_fail = room_id.clone();
                self.spawn_guarded_task(
                    "manage::access",
                    Limit::asks(TASK_BUDGET),
                    super::access::answer(client, self.events.clone(), request, room_id),
                    ManageEvent::Access {
                        request,
                        room_id: room_fail,
                        listed: Err("Could not look this up in the public directory.".to_owned()),
                        guests: Err("Could not read guest access.".to_owned()),
                    },
                );
            }
            ManageCmd::SetHistoryVisibility {
                room_id,
                visibility,
            } => {
                self.spawn_setting(
                    room_id,
                    Change::HistoryVisibility,
                    Limit::changes(STEP, "history visibility was changed"),
                    move |_, room| async move {
                        let target = visibility.to_ruma().ok_or_else(|| {
                            "That history visibility cannot be selected.".to_owned()
                        })?;
                        room.privacy_settings()
                            .update_room_history_visibility(target)
                            .await
                            .map_err(|err| failed("update history visibility", &err))
                    },
                );
            }
            ManageCmd::EnableEncryption { room_id } => {
                let door = self.door.clone();
                self.spawn_setting(
                    room_id,
                    Change::EnableEncryption,
                    Limit::changes(STEPS, "encryption was enabled"),
                    move |_, room| async move {
                        match door.encrypted_now(&room, on_server::ENCRYPTED).await {
                            Ok(true) => Err("Encryption is already enabled in this room.".into()),
                            Err(blocked @ Unsaid::Blocked(_)) => {
                                Err(blocked.told("enable encryption").into())
                            }
                            Err(_) => Err("Could not enable encryption: the server does not say \
                                           whether it is on already."
                                .into()),
                            Ok(false) => room
                                .enable_encryption()
                                .await
                                .map_err(|err| failed("enable encryption", &err)),
                        }
                    },
                );
            }
            ManageCmd::SetRoomAvatar {
                room_id,
                source,
                metadata,
            } => {
                self.spawn_setting(
                    room_id,
                    Change::RoomAvatar,
                    Limit::changes(TASK_BUDGET, "the room picture was changed"),
                    move |client, room| async move {
                        let (mime, bytes) =
                            super::people::prepare_avatar_upload(&client, source, metadata).await?;
                        rt::timeout(
                            super::people::UPLOAD_TIMEOUT,
                            room.upload_avatar(&mime, bytes, None),
                        )
                        .await
                        .map_err(|_| requests::unsure("the room picture was changed"))?
                        .map(|_| ())
                        .map_err(|err| failed("update the room picture", &err))
                    },
                );
            }
            ManageCmd::RemoveRoomAvatar { room_id } => {
                self.spawn_setting(
                    room_id,
                    Change::RemoveRoomAvatar,
                    Limit::changes(STEP, "the room picture was removed"),
                    move |_, room| async move {
                        room.remove_avatar()
                            .await
                            .map(|_| ())
                            .map_err(|err| failed("remove the room picture", &err))
                    },
                );
            }
            ManageCmd::SetAddresses {
                room_id,
                canonical,
                alt_aliases,
            } => {
                self.spawn_setting(
                    room_id,
                    Change::Addresses,
                    Limit::changes(STEP, "the addresses were changed"),
                    move |_, room| async move {
                        let (main, alts) = parse_room_aliases(canonical, alt_aliases)?;
                        room.privacy_settings()
                            .update_canonical_alias(main, alts)
                            .await
                            .map_err(|err| failed("update the room addresses", &err))
                    },
                );
            }
            ManageCmd::CreateLocalAlias { room_id, alias } => {
                self.spawn_setting(
                    room_id,
                    Change::CreateLocalAlias,
                    Limit::changes(STEP, "the local address was created"),
                    move |client, room| async move {
                        let own = client
                            .user_id()
                            .ok_or_else(|| "Not signed in.".to_owned())?;
                        let alias_id = parse_local_alias(&alias, own.server_name())?;
                        client
                            .create_room_alias(&alias_id, room.room_id())
                            .await
                            .map_err(|err| failed("create that local address", &err.into()))
                    },
                );
            }
            ManageCmd::DeleteLocalAlias { room_id, alias } => {
                self.spawn_setting(
                    room_id,
                    Change::DeleteLocalAlias,
                    Limit::changes(STEP, "the local address was deleted"),
                    move |client, _| async move {
                        let own = client
                            .user_id()
                            .ok_or_else(|| "Not signed in.".to_owned())?;
                        let alias_id = parse_local_alias(&alias, own.server_name())?;
                        client
                            .remove_room_alias(&alias_id)
                            .await
                            .map_err(|err| failed("delete that local address", &err.into()))
                    },
                );
            }
            ManageCmd::SetDirect { room_id, direct } => {
                let (chats, door) = (self.direct_chats.clone(), self.door.clone());
                self.spawn_setting(
                    room_id,
                    Change::Direct(direct),
                    Limit::changes(
                        MEMBERS_TIMEOUT.saturating_add(STEPS),
                        "the direct-chat setting was changed",
                    ),
                    move |client, room| async move {
                        const WHAT: &str = "update the direct-chat setting";
                        let people = if direct {
                            // Nothing was sent yet: it could not be done.
                            let others = others_in(&client, &room, &door, WHAT).await?;
                            if others.is_empty() {
                                return Err(ALONE.into());
                            }
                            Some(others)
                        } else {
                            None
                        };
                        let marked = chats.mark(&room, people.as_deref()).await;
                        marked.map_err(|not| not.failed(WHAT))
                    },
                );
            }
            ManageCmd::SetPermissions { room_id, edit } => {
                let events = self.events.clone();
                let refresh = self.refresh.clone();
                let client = self.client.clone();
                let room_fail = room_id.clone();
                let limit = Limit::changes(STEPS, "the permissions were changed");
                let turns = self.level_turns.clone();
                self.spawn_guarded_task(
                    "manage::set_permissions",
                    limit,
                    async move {
                        let result = match room(&client, &room_id) {
                            Ok(room) => {
                                let set = super::levels::set_permissions(&room, &turns, &edit);
                                let res = set.await;
                                if res.is_ok() {
                                    emit_room_power(&events, &room).await;
                                    bump_refresh(&refresh, &room_id);
                                }
                                res.map_err(|err| limit.told(err))
                            }
                            Err(err) => Err(err),
                        };
                        let _ = events.send(MatrixEvent::Manage(ManageEvent::Done {
                            room_id,
                            change: Change::Permissions,
                            result,
                        }));
                    },
                    ManageEvent::Done {
                        room_id: room_fail,
                        change: Change::Permissions,
                        result: Err("Could not update room permissions.".to_owned()),
                    },
                );
            }
            ManageCmd::CreateSpace {
                request,
                name,
                topic,
                alias,
            } => {
                self.spawn_guarded_task(
                    "manage::create_space",
                    super::spaces::CREATING,
                    super::spaces::answer_create(
                        self.client.clone(),
                        self.events.clone(),
                        request,
                        name,
                        topic,
                        alias,
                    ),
                    ManageEvent::SpaceCreated {
                        request,
                        result: Err("Could not create the space.".to_owned()),
                    },
                );
            }
            ManageCmd::EditSpace {
                request,
                space_id,
                child_id,
                edit,
            } => {
                let space_fail = space_id.clone();
                let child_fail = child_id.clone();
                self.spawn_guarded_task(
                    "manage::edit_space",
                    super::spaces::EDITING,
                    super::spaces::answer_edit(
                        self.client.clone(),
                        self.left.clone(),
                        self.events.clone(),
                        request,
                        space_id,
                        child_id,
                        edit,
                    ),
                    ManageEvent::SpaceEdited {
                        request,
                        space_id: space_fail,
                        child_id: child_fail,
                        edit,
                        result: Err("Could not update the space.".to_owned()),
                    },
                );
            }
        }
    }

    fn spawn_setting<F, Fut>(&mut self, room_id: String, change: Change, limit: Limit, work: F)
    where
        F: FnOnce(Client, Room) -> Fut + SendOutsideWasm + 'static,
        Fut: std::future::Future<Output = Result<(), Failed>> + SendOutsideWasm,
    {
        let client = self.client.clone();
        let events = self.events.clone();
        let refresh = self.refresh.clone();
        let room_fail = room_id.clone();
        self.spawn_guarded_task(
            "manage::setting",
            limit,
            async move {
                let result = match room(&client, &room_id) {
                    Ok(room) => work(client, room).await.map_err(|err| limit.told(err)),
                    Err(err) => Err(err),
                };
                if result.is_ok() {
                    bump_refresh(&refresh, &room_id);
                }
                let _ = events.send(MatrixEvent::Manage(ManageEvent::Done {
                    room_id,
                    change,
                    result,
                }));
            },
            ManageEvent::Done {
                room_id: room_fail,
                change,
                result: Err("Could not save that room setting.".to_owned()),
            },
        );
    }

    fn spawn_tag<F, Fut>(
        &mut self,
        room_id: String,
        what: &'static str,
        change: Change,
        limit: Limit,
        work: F,
    ) where
        F: FnOnce(Room) -> Fut + SendOutsideWasm + 'static,
        Fut: std::future::Future<Output = matrix_sdk::Result<()>> + SendOutsideWasm,
    {
        let client = self.client.clone();
        let events = self.events.clone();
        let room_fail = room_id.clone();
        self.spawn_guarded_task(
            "manage::tag",
            limit,
            async move {
                let result = match room(&client, &room_id) {
                    Ok(room) => work(room)
                        .await
                        .map_err(|err| limit.told(failed(what, &err))),
                    Err(err) => Err(err),
                };
                let _ = events.send(MatrixEvent::Manage(ManageEvent::Done {
                    room_id,
                    change,
                    result,
                }));
            },
            ManageEvent::Done {
                room_id: room_fail,
                change,
                result: Err("Could not update that room tag.".to_owned()),
            },
        );
    }

    /// `change`: whether this accepts what `user_id` asked for, to join.
    ///
    /// Without a budget around it: see [`super::invite::invite`], which bounds what can be.
    fn spawn_invitation(
        &mut self,
        request: u64,
        change: Change,
        room_id: String,
        user_id: String,
        share: bool,
        despite: Option<Doubt>,
    ) {
        let asked = if change == Change::AcceptKnock {
            Asked::Accept
        } else {
            Asked::Invite
        };
        let client = self.client.clone();
        let events = self.events.clone();
        let refresh = self.refresh.clone();
        let door = self.door.clone();
        let budget = self.task_budget;
        let fallback = ManageEvent::Invited {
            request,
            room_id: room_id.clone(),
            user_id: user_id.clone(),
            change,
            result: Err(InviteFailed::itself(format!("Could not {}.", asked.what()))),
        };
        self.spawn_guarded(
            "manage::invite",
            None,
            async move {
                let result = super::invite::invite(
                    &client,
                    &door,
                    &room_id,
                    &user_id,
                    asked,
                    share,
                    despite.as_ref(),
                    budget,
                )
                .await;
                if result.is_ok() {
                    bump_refresh(&refresh, &room_id);
                }
                let _ = events.send(MatrixEvent::Manage(ManageEvent::Invited {
                    request,
                    room_id,
                    user_id,
                    change,
                    result,
                }));
            },
            fallback,
        );
    }

    fn spawn_member_action<F, Fut>(
        &mut self,
        step: PersonStep,
        user_id: String,
        what: &'static str,
        limit: Limit,
        work: F,
    ) where
        F: FnOnce(Room, OwnedUserId) -> Fut + SendOutsideWasm + 'static,
        Fut: std::future::Future<Output = matrix_sdk::Result<()>> + SendOutsideWasm,
    {
        let client = self.client.clone();
        let events = self.events.clone();
        let refresh = self.refresh.clone();
        let failed = step
            .clone()
            .answer(Err("Could not complete that member action.".to_owned()));
        self.spawn_guarded_task(
            "manage::member_action",
            limit,
            async move {
                let room_id = &step.room_id;
                let result = with_member(&client, room_id, &user_id, what, async |room, user| {
                    work(room.clone(), user.to_owned()).await
                })
                .await;
                if result.is_ok() {
                    bump_refresh(&refresh, room_id);
                }
                let answer = step.answer(result.map_err(|err| limit.told(err)));
                let _ = events.send(MatrixEvent::Manage(answer));
            },
            failed,
        );
    }
}

/// A step on a person that is under way, as its answer names it.
#[derive(Clone)]
struct PersonStep {
    request: u64,
    room_id: String,
    change: Change,
}

impl PersonStep {
    fn new(request: u64, room_id: String, change: Change) -> Self {
        Self {
            request,
            room_id,
            change,
        }
    }

    fn answer(self, result: Result<(), String>) -> ManageEvent {
        ManageEvent::StepDone {
            request: self.request,
            room_id: self.room_id,
            change: self.change,
            result,
        }
    }
}

fn clean_reason(reason: Option<&str>) -> Option<String> {
    reason.map(sanitize).filter(|s| !crate::text::is_blank(s))
}

impl Drop for Manager {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(super) fn room(client: &Client, room_id: &str) -> Result<Room, String> {
    let id = RoomId::parse(room_id).map_err(|_| "That is not a room id.".to_owned())?;
    client
        .get_room(&id)
        .ok_or_else(|| "This room is not known yet.".to_owned())
}

/// Why something did not work, on its way to the user. Not words yet: where no answer came in
/// time, a change may have been made all the same, and whoever tells the user has to say which
/// of the two it was, a question or a change. (In a command of the [`Manager`]'s,
/// [`Limit::told`] does.)
#[must_use]
#[derive(PartialEq, Eq)]
pub(super) struct Failed {
    text: String,
    timed_out: bool,
}

impl Failed {
    /// "Could not `what`", of a change that was sent and that nobody answered in time.
    pub(super) fn unanswered(what: &'static str) -> Self {
        Self {
            text: requests::late(what),
            timed_out: true,
        }
    }

    /// "Could not …": nothing was changed, as with every question, or that is told with it.
    pub(super) fn could_not(self) -> String {
        self.text
    }

    /// Of a change: the server may have `done` it if it did not answer in time.
    pub(super) fn or_done(self, done: &'static str) -> String {
        if self.timed_out {
            requests::unsure(done)
        } else {
            self.text
        }
    }
}

/// Words that say all there is to say.
impl From<String> for Failed {
    fn from(text: String) -> Self {
        Self {
            text,
            timed_out: false,
        }
    }
}

impl From<&str> for Failed {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

/// Hand-written: the text may hold the server's words.
impl fmt::Debug for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Failed")
            .field("timed_out", &self.timed_out)
            .finish_non_exhaustive()
    }
}

/// A `change` that is no command of the [`Manager`]'s, and gets `limit`. After that nobody
/// knows whether it is `done`.
pub(super) async fn changed<T>(
    limit: Duration,
    what: &'static str,
    done: &'static str,
    change: impl IntoFuture<Output = matrix_sdk::Result<T>>,
) -> Result<(), String> {
    match rt::timeout(limit, change.into_future()).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(err)) => Err(failed(what, &err).or_done(done)),
        Err(_) => Err(requests::unsure(done)),
    }
}

/// "Could not join: …", with the reason in words a person can act on.
pub(super) fn failed(what: &'static str, err: &matrix_sdk::Error) -> Failed {
    failed_saying(what, what, err)
}

/// [`failed`] for a `shown` text that names a server or a person: the log gets `what`
/// instead. The error's own text can name people, rooms and servers; its kind says
/// enough there.
pub(super) fn failed_saying(what: &'static str, shown: &str, err: &matrix_sdk::Error) -> Failed {
    let why = crate::logsafe::kind(err);
    tracing::warn!(%why, "could not {what}");
    let timed_out = why.timed_out();
    let why = if timed_out {
        requests::TOO_SLOW.to_owned()
    } else {
        explain(err)
    };
    Failed {
        text: format!("Could not {shown}: {why}"),
        timed_out,
    }
}

/// The server's own words, made safe and short.
fn server_text(err: &matrix_sdk::Error) -> Option<String> {
    let ErrorBody::Standard(body) = &err.as_client_api_error()?.body else {
        return None;
    };
    let text = sanitize_line(body.message.trim());
    (!text.is_empty()).then(|| truncate(&text, SERVER_TEXT))
}

pub(super) fn explain(err: &matrix_sdk::Error) -> String {
    explain_kind(
        err.client_api_error_kind(),
        server_text(err),
        matches!(err, matrix_sdk::Error::Http(http) if http.as_ruma_api_error().is_none()),
        || truncate(&sanitize_line(&err.to_string()), SERVER_TEXT),
    )
}

/// `said`: the server's words; `unreachable`: no answer came from a server at all;
/// `other`: the last resort for errors that are neither.
fn explain_kind(
    kind: Option<&ErrorKind>,
    said: Option<String>,
    unreachable: bool,
    other: impl FnOnce() -> String,
) -> String {
    let with = |ours: &str| match &said {
        Some(said) => format!("{ours} ({said})"),
        None => ours.to_owned(),
    };
    match kind {
        Some(ErrorKind::NotFound) => with("not found"),
        Some(
            ErrorKind::Forbidden
            | ErrorKind::UnableToAuthorizeJoin
            | ErrorKind::UnableToGrantJoin
            | ErrorKind::GuestAccessForbidden
            | ErrorKind::InviteBlocked,
        ) => with("not allowed"),
        Some(ErrorKind::LimitExceeded(_)) => {
            "the server asks to slow down; try again in a moment".to_owned()
        }
        Some(ErrorKind::RoomInUse) => "that address is already taken".to_owned(),
        Some(ErrorKind::BadAlias | ErrorKind::InvalidParam | ErrorKind::BadJson) => {
            with("the server did not accept it")
        }
        Some(_) => said.unwrap_or_else(|| "the server refused".to_owned()),
        None if unreachable => "the server could not be reached".to_owned(),
        None => other(),
    }
}

/// Notification settings fail without saying why; none of it is worth quoting.
fn explain_notify(err: &NotificationSettingsError) -> &'static str {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign matrix_sdk NotificationSettingsError"
    )]
    match err {
        NotificationSettingsError::UnableToAddPushRule
        | NotificationSettingsError::UnableToRemovePushRule
        | NotificationSettingsError::UnableToUpdatePushRule
        | NotificationSettingsError::UnableToSavePushRules => {
            "the server did not take the change; try again in a moment"
        }
        _ => "this room's notification rules could not be read",
    }
}

/// Which step of a change of the notifications failed, for the log.
fn notify_step(err: &NotificationSettingsError) -> &'static str {
    match err {
        NotificationSettingsError::UnableToAddPushRule => "a rule was not added",
        NotificationSettingsError::UnableToRemovePushRule => "a rule was not removed",
        NotificationSettingsError::UnableToUpdatePushRule => "a rule was not changed",
        NotificationSettingsError::UnableToSavePushRules => "the rules were not saved",
        NotificationSettingsError::RuleNotFound(_) => "a rule was not found",
        NotificationSettingsError::InvalidParameter(_) => "a rule was not valid",
    }
}

pub(super) async fn join(
    client: &Client,
    left: &super::left::LeftRooms,
    direct: &DirectChats,
    target: &str,
    via: &[String],
) -> Result<String, Failed> {
    let not_an_address = || "Could not join: that is not a room address.".to_owned();
    let target = RoomOrAliasId::parse(target).map_err(|_| not_an_address())?;
    let names = via_names(via);
    let mut via: Vec<OwnedServerName> = Vec::new();
    for name in names {
        if let Ok(server) = ServerName::parse(name) {
            via.push(server);
        }
    }
    // Where does it lead? A room we are in already is simply shown. (Not one left here,
    // which can look joined while it is not, see `super::left`: that is joined for real.)
    let room_id = match <&RoomId>::try_from(&*target) {
        Ok(room_id) => room_id.to_owned(),
        Err(alias) => {
            let found = client
                .resolve_room_alias(alias)
                .await
                .map_err(|err| failed("join", &err.into()).could_not())?;
            for server in found.servers {
                if via.len() < VIA_MAX && !via.contains(&server) {
                    via.push(server);
                }
            }
            found.room_id
        }
    };
    if client
        .get_room(&room_id)
        .is_some_and(|room| room.state() == RoomState::Joined && !left.gone(&room))
    {
        return Ok(room_id.to_string());
    }
    let before = client.get_room(&room_id).map(|room| room.state());
    // By its id: the address has been looked up once already.
    let target: OwnedRoomOrAliasId = room_id.clone().into();
    let join = client.join_room_by_id_or_alias(&target, &via);
    let joined = direct.joining(client, &room_id, join).await;
    match joined.map_err(|not| not.first("join"))? {
        Ok(joined) => Ok(joined.room_id().to_string()),
        Err(err) => {
            let before = before.unwrap_or(RoomState::Left);
            let went_in = client
                .get_room(&room_id)
                .is_some_and(|room| super::invite::went_in(before, &room, &err));
            if went_in {
                Ok(room_id.to_string())
            } else {
                Err(failed("join", &err))
            }
        }
    }
}

/// Joins the room that `room_id` continues in. The servers asked: that of whoever
/// closed the old room (the specification's advice: they made the new one), the new
/// room id's own, and the old room id's own (its people are likely there).
async fn follow_tombstone(
    client: &Client,
    left: &super::left::LeftRooms,
    direct: &DirectChats,
    room_id: &str,
) -> Result<String, Failed> {
    let room = room(client, room_id)?;
    let target = room
        .successor_room()
        .and_then(|successor| crate::manage::checked_room_id(successor.room_id.as_str()))
        .filter(|target| target != room_id)
        .ok_or_else(|| "This room does not name a room it continues in.".to_owned())?;
    let closer = match room
        .get_state_event_static::<RoomTombstoneEventContent>()
        .await
    {
        Ok(Some(RawSyncOrStrippedState::Sync(raw))) => {
            raw.get_field::<OwnedUserId>("sender").ok().flatten()
        }
        Ok(Some(RawSyncOrStrippedState::Stripped(_)) | None) | Err(_) => None,
    };
    let mut via = Vec::new();
    for server in [
        closer.and_then(|user| crate::manage::server_of_user(user.as_str())),
        crate::manage::server_of_room(&target),
        crate::manage::server_of_room(room_id),
    ]
    .into_iter()
    .flatten()
    {
        if !via.contains(&server) {
            via.push(server);
        }
    }
    join(client, left, direct, &target, &via).await
}

/// Upgrades `room_id` to the server's default room version; the id of the new room.
/// The server makes the new room, copies what matters of the old one's state into it
/// (name, topic, encryption, power levels…) and closes the old one with a tombstone.
/// Checked again here what the room info checked: rights, not closed already, and no
/// bridge (one still being looked up counts as one).
async fn upgrade(
    client: &Client,
    bridges: &super::bridge::BridgeStates,
    room_id: &str,
) -> Result<String, Failed> {
    let room = room(client, room_id)?;
    if room.state() != RoomState::Joined {
        return Err("Could not upgrade: you are not in this room.".into());
    }
    if room.is_tombstoned() {
        return Err(crate::manage::UPGRADED_ALREADY.into());
    }
    let levels = levels_or_why(room.power_levels().await)?;
    if !levels.user_can_send_state(room.own_user_id(), StateEventType::RoomTombstone) {
        return Err(crate::manage::NO_UPGRADE_RIGHTS.into());
    }
    let bridge = bridges.for_room(&room).await;
    if bridge.pending {
        return Err("Could not upgrade yet: still looking whether the room is bridged.".into());
    }
    if !bridge.bots.is_empty() || !bridge.networks.is_empty() {
        return Err(crate::manage::BRIDGED_NO_UPGRADE.into());
    }
    let version = suggested_version(client, STEP).await?;
    let request = UpgradeRequest::new(room.room_id().to_owned(), version);
    let config = RequestConfig::new()
        .disable_retry()
        .timeout(UPGRADE_TIMEOUT);
    // The browser's SDK does not apply a request's timeout: bounded here too.
    let response = rt::timeout(
        UPGRADE_TIMEOUT,
        client.send(request).with_request_config(config),
    )
    .await
    .map_err(|_| requests::unsure("the room was upgraded"))?
    .map_err(|err| failed("upgrade the room", &err.into()))?;
    Ok(response.replacement_room.to_string())
}

/// The room version the server suggests for new rooms, asked within `budget`: nothing
/// else bounds the request in the browser, and natively a 429 may ask for minutes.
async fn suggested_version(client: &Client, budget: Duration) -> Result<RoomVersionId, String> {
    let versions = rt::timeout(budget, client.homeserver_capabilities().room_versions())
        .await
        .map_err(|_| requests::late("upgrade the room"))?
        .map_err(|err| failed("upgrade the room", &err).could_not())?;
    Ok(versions.default)
}

/// What a command that ran out of its time tells the user: its own failure, and why; of a
/// change, that the server may have `done` it.
fn too_slow(mut fallback: ManageEvent, done: Option<&'static str>) -> ManageEvent {
    let text = match &mut fallback {
        ManageEvent::Opened { result, .. }
        | ManageEvent::Knocked { result, .. }
        | ManageEvent::SpaceCreated { result, .. } => result.as_mut().err(),
        ManageEvent::Left { result, .. }
        | ManageEvent::Done { result, .. }
        | ManageEvent::StepDone { result, .. }
        | ManageEvent::SpaceEdited { result, .. } => result.as_mut().err(),
        ManageEvent::Info { result, .. } => result.as_mut().err(),
        ManageEvent::Preview { result, .. } => result.as_mut().err(),
        // Runs without a limit around it.
        ManageEvent::Invited { .. } => None,
        // Its requests have limits of their own, far shorter than this one.
        ManageEvent::Access { .. }
        | ManageEvent::PastMessages { .. }
        | ManageEvent::PersonChecked { .. } => None,
        ManageEvent::NoDirectChat { .. } | ManageEvent::Gone { .. } => None,
    };
    match (text, done) {
        (Some(text), Some(done)) => *text = requests::unsure(done),
        (Some(text), None) => {
            let stem = text.trim_end_matches('.').len();
            text.truncate(stem);
            text.push_str(": ");
            text.push_str(requests::TOO_SLOW);
        }
        (None, _) => {}
    }
    fallback
}

/// The room's power levels as read from the store, or why they cannot be checked: in
/// words of ours while they have not arrived yet (the SDK says `InsufficientData`
/// until a sync brings the room's power levels and its creation), never the SDK's.
fn levels_or_why(
    read: Result<RoomPowerLevels, matrix_sdk_base::Error>,
) -> Result<RoomPowerLevels, String> {
    match read {
        Ok(levels) => Ok(levels),
        Err(matrix_sdk_base::Error::InsufficientData) => {
            Err(crate::manage::PERMISSIONS_NOT_YET.to_owned())
        }
        Err(err) => Err(failed("read the room's permissions", &err.into()).could_not()),
    }
}

/// The first few distinct names.
fn via_names(via: &[String]) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    for name in via {
        if names.len() < VIA_MAX && !names.contains(&name.as_str()) {
            names.push(name);
        }
    }
    names
}

/// The room of the direct chat with `user_id`; `None` if there is none and none was
/// to be made.
async fn direct_chat(
    client: &Client,
    left: &super::left::LeftRooms,
    door: &Door,
    direct: &DirectChats,
    user_id: &str,
    create: bool,
) -> Result<Option<String>, Failed> {
    let user = UserId::parse(user_id)
        .map_err(|_| "Could not start the chat: that is not a user ID.".to_owned())?;
    if client.user_id() == Some(&*user) {
        return Err("That is your own user ID.".into());
    }
    // Not a chat left here: it can look joined while it is not (see `super::left`), and
    // is kept out of the list, so opening it would wait for nothing. A new one is made.
    if let Some(existing) = client.get_dm_rooms(&user).find(|room| !left.gone(room)) {
        return Ok(Some(existing.room_id().to_string()));
    }
    // A chat they have invited us to is the chat with them as well: opening it (where
    // it can be accepted) beats making a second one. (An invitation is never gone: it
    // is news, even for a room that was left before.)
    for invited in client.invited_rooms() {
        let marked = invited
            .direct_targets()
            .contains(<&DirectUserIdentifier>::from(&*user));
        let from_them = invited.is_direct().await.unwrap_or(false)
            && invited
                .invite_details()
                .await
                .is_ok_and(|invite| invite.inviter_id == user);
        if marked || from_them {
            return Ok(Some(invited.room_id().to_string()));
        }
    }
    if !create {
        return Ok(None);
    }
    // Encrypted, marked as direct, and the other person is invited.
    let created = direct.start(client, &user).await;
    let created = created.map_err(|not| not.failed("start the chat"))?;
    // Or the first messages could go out without a key for them.
    super::verify::know_member(&created, &user, door).await;
    Ok(Some(created.room_id().to_string()))
}

async fn create(
    client: &Client,
    name: String,
    topic: Option<String>,
    alias: Option<String>,
    encrypted: bool,
) -> Result<String, Failed> {
    let mut request = CreateRequest::new();
    request.name = Some(sanitize_line(&name));
    request.topic = topic.map(|topic| sanitize(&topic));
    match alias {
        // Anyone may join by the address. Not listed in the server's directory:
        // publishing a room there is a decision of its own.
        Some(alias) => {
            request.preset = Some(RoomPreset::PublicChat);
            request.room_alias_name = Some(alias);
        }
        None => {
            request.preset = Some(RoomPreset::PrivateChat);
            if encrypted {
                request.initial_state = vec![
                    InitialStateEvent::with_empty_state_key(
                        RoomEncryptionEventContent::with_recommended_defaults(),
                    )
                    .to_raw_any(),
                ];
            }
        }
    }
    let created = client
        .create_room(request)
        .await
        .map_err(|err| failed("create the room", &err))?;
    Ok(created.room_id().to_string())
}

async fn leave(
    client: &Client,
    direct: &DirectChats,
    leaving: &leaving::Leaving,
    room_id: &str,
    way: WayOut,
) -> Result<(), Failed> {
    let room = room(client, room_id)?;
    let older = leaving::older_rooms(&room);
    leaving.leave(&room, way).await?;
    // The room that was asked for is left, and that is what the user is told: whatever becomes
    // of the rest gets a line in the log.
    let along = async {
        for older in &older {
            match leaving.leave(older, WayOut::Leave).await {
                Ok(()) => cleanup_left_room(client, direct, older).await,
                Err(_) => tracing::warn!("an older room did not go along with the one left"),
            }
        }
    };
    let ((), along) = tokio::join!(
        cleanup_left_room(client, direct, &room),
        rt::timeout(STEPS, along),
    );
    if along.is_err() {
        tracing::warn!(why = %crate::logsafe::TIMED_OUT, "not all older rooms went along with the one left");
    }
    Ok(())
}

/// Forgets a room that was left, here and on the server.
async fn cleanup_left_room(client: &Client, direct: &DirectChats, room: &Room) {
    // Forgetting does not remove the room's unsent text from the store. The UI asks
    // for that (with the threads it knows) when the room leaves its list; the room's
    // own draft goes here already, while there still is a room to ask.
    if matches!(room.state(), RoomState::Left | RoomState::Banned)
        && let Err(err) = room.clear_composer_draft(None).await
    {
        tracing::warn!(
            why = %crate::logsafe::kind(&err),
            "could not remove the draft of a room after leaving"
        );
    }
    // Clear the room's event cache while it still exists in `base_client`: calling
    // `room.forget()` first drops it from `base_client`, causing `event_cache().forget_room()`
    // inside `room.forget()` to fail with `ClientDropped` and leave a stale cache entry
    // that breaks later `clear_all_rooms()` calls on ignore/unignore.
    if matches!(room.state(), RoomState::Left | RoomState::Banned) {
        if let Some(cache) = super::cache::of(client) {
            let _ = cache.forget_room(room.room_id()).await;
        }
        if let Err(why) = direct.forget(room).await {
            tracing::warn!(%why, "could not forget the room after leaving");
        }
    }
}

async fn with_member<F>(
    client: &Client,
    room_id: &str,
    user_id: &str,
    what: &'static str,
    work: F,
) -> Result<(), Failed>
where
    F: AsyncFnOnce(&Room, &UserId) -> matrix_sdk::Result<()>,
{
    let room = room(client, room_id)?;
    let user =
        UserId::parse(user_id).map_err(|_| format!("Could not {what}: that is not a user ID."))?;
    work(&room, &user).await.map_err(|err| failed(what, &err))
}

/// A room's notification level, read from the session's own view of the push rules.
///
/// The SDK's `Room::notification_mode` reads the rules as the last sync stored them.
/// A change made here is known to `settings` at once, but reaches the store only when
/// the server sends the rules back, which can take a while (and against one server did
/// not happen within a minute): a room just muted would go on showing as not muted.
///
/// Whether the room is encrypted (the account's defaults can differ for such rooms) is
/// what the store has: the room list asks this of every room, every time it is made,
/// and must not wait for the server. The sync brings every room's encryption along; a
/// room it has not told of yet counts as encrypted until it does, as the room list
/// shows it.
pub(super) async fn notification_mode(
    settings: &NotificationSettings,
    room: &Room,
) -> Option<RoomNotificationMode> {
    let encrypted = !matches!(
        room.encryption_state(),
        matrix_sdk::EncryptionState::NotEncrypted
    );
    notification_mode_as(settings, room, Some(encrypted)).await
}

/// [`notification_mode`] for a room that `encrypted` says is encrypted or not (`None`:
/// not known, and then only a level chosen for the room itself is known).
async fn notification_mode_as(
    settings: &NotificationSettings,
    room: &Room,
    encrypted: Option<bool>,
) -> Option<RoomNotificationMode> {
    if room.state() != RoomState::Joined {
        return None;
    }
    if let Some(chosen) = settings
        .get_user_defined_room_notification_mode(room.room_id())
        .await
    {
        return Some(chosen);
    }
    // Not chosen for this room: what the account's defaults say for a room of its kind
    // (for these rules a chat between exactly two people is one-to-one).
    let encrypted = encrypted?;
    let one_to_one = room.active_members_count() == 2;
    Some(
        settings
            .get_default_room_notification_mode(encrypted.into(), one_to_one.into())
            .await,
    )
}

/// When the SDK gives up a request that nobody answers: in the browser never.
#[cfg(not(target_family = "wasm"))]
const SDK_GIVES_UP: Option<Duration> = Some(STEP);
#[cfg(target_family = "wasm")]
const SDK_GIVES_UP: Option<Duration> = None;

/// What comes of `change`, and whether that is because the SDK gave a request up, for errors
/// that do not say why a request failed: one that nobody answered takes all the time that the
/// SDK gives it (`gives_up`), and a refusal is there long before. Where it has no end of its
/// own, whatever comes is an answer, however late.
async fn noting_time<T>(change: impl Future<Output = T>, gives_up: Option<Duration>) -> (T, bool) {
    let Some(gives_up) = gives_up else {
        return (change.await, false);
    };
    let mut change = std::pin::pin!(change);
    let soon = gives_up.saturating_sub(Duration::from_secs(1));
    match rt::timeout(soon, &mut change).await {
        Ok(changed) => (changed, false),
        Err(_) => (change.await, true),
    }
}

async fn set_notify(
    settings: &NotificationSettings,
    client: &Client,
    room_id: &str,
    level: NotifyLevel,
) -> Result<(), Failed> {
    let room = room(client, room_id)?;
    let mode = match level {
        NotifyLevel::All => RoomNotificationMode::AllMessages,
        NotifyLevel::Mentions => RoomNotificationMode::MentionsAndKeywordsOnly,
        NotifyLevel::Mute => RoomNotificationMode::Mute,
    };
    let change = settings.set_room_notification_mode(room.room_id(), mode);
    let (changed, timed_out) = noting_time(change, SDK_GIVES_UP).await;
    changed.map_err(|err| {
        let why = if timed_out {
            crate::logsafe::TIMED_OUT
        } else {
            crate::logsafe::Why::Word(notify_step(&err))
        };
        tracing::warn!(%why, "could not change the room's notifications");
        Failed {
            text: format!(
                "Could not change the notifications: {}",
                explain_notify(&err)
            ),
            timed_out,
        }
    })
}

// ----- the details of a room ---------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MemberStatus {
    Joined,
    Invited,
    Banned,
}

type EntryStatus = MemberStatus;

/// One person in the room, before roles are worked out.
#[derive(Clone, PartialEq, Eq)]
struct Entry {
    user: OwnedUserId,
    name: String,
    display_name: Option<String>,
    status: EntryStatus,
}

pub(super) async fn power_for_room(room: &Room) -> RoomPower {
    if room.state() != RoomState::Joined {
        return RoomPower::default();
    }
    // Not by the defaults, which hold only where the room says so.
    match room.power_levels().await {
        Ok(levels) => room_power(&levels, room.own_user_id()),
        Err(_) => RoomPower::default(),
    }
}

/// What `own` may do by these power levels.
fn room_power(pl: &RoomPowerLevels, own: &UserId) -> RoomPower {
    let own_pl = pl.for_user(own);
    let own_is_creator = matches!(own_pl, UserPowerLevel::Infinite);
    let own_level = match own_pl {
        UserPowerLevel::Infinite => i64::MAX,
        UserPowerLevel::Int(v) => i64::from(v),
        _ => 0,
    };
    let creators = pl
        .rules
        .privileged_creators
        .as_ref()
        .map(|list| list.iter().map(|u| u.to_string()).collect())
        .unwrap_or_default();
    let member_levels = pl
        .users
        .iter()
        .map(|(u, lvl)| (u.to_string(), i64::from(*lvl)))
        .collect();
    RoomPower {
        levels_known: true,
        own_level,
        own_is_creator,
        can_redact_other: pl.user_can_redact_event_of_other(own),
        can_ban: pl.user_can_ban(own),
        can_unban: pl.user_can_unban(own),
        can_kick: pl.user_can_kick(own),
        can_pin: pl.user_can_send_state(own, StateEventType::RoomPinnedEvents),
        can_change_roles: pl.user_can_send_state(own, StateEventType::RoomPowerLevels),
        can_invite: pl.user_can_invite(own),
        can_rename: pl.user_can_send_state(own, StateEventType::RoomName),
        can_set_topic: pl.user_can_send_state(own, StateEventType::RoomTopic),
        users_default: i64::from(pl.users_default),
        creators,
        member_levels,
    }
}

pub(super) async fn emit_room_power(events: &crate::matrix::MatrixEventTx, room: &Room) {
    let power = power_for_room(room).await;
    let _ = events.send(MatrixEvent::RoomPower {
        room_id: room.room_id().to_string(),
        power,
    });
}

/// The member list as the watcher holds it between looks at the room.
#[derive(Default)]
struct MemberList {
    entries: Vec<Entry>,
    /// `entries` is a complete snapshot of the room (not lazy-loaded, waiting,
    /// partial, or stale after an error).
    complete: bool,
    /// The room's counts when `entries` was last read from the store.
    counts: Option<(u64, u64)>,
    /// Counts the server's own list did not match either (or could not be had for):
    /// no use asking again until they change.
    gave_up: Option<(u64, u64)>,
    asked: Option<Instant>,
    error: Option<String>,
    /// `entries` with roles, sorted, and what it was made from. Made again, it is a new
    /// `Arc`: the same one means the same list, without comparing the people.
    shown: Arc<Vec<RoomMember>>,
    shown_from: Option<(Vec<Entry>, Option<RoomPowerLevels>)>,
}

impl MemberList {
    /// Whether the list can stand for the room we are in: as many joined and invited
    /// people as the room says it has, and we among the joined. A list without us is
    /// not the room's even when the counts match: a room just joined, before a sync has
    /// brought it, has no member stored and counts of (0, 0), which agree, and the list
    /// would wait for that sync, however late it comes.
    fn agrees(&self, (joined, invited): (u64, u64), own: &UserId) -> bool {
        entries_agree(&self.entries, (joined, invited))
            && self
                .entries
                .iter()
                .any(|entry| entry.user == own && entry.status == EntryStatus::Joined)
    }

    /// Fills the details' admin count, error, and (once the list is complete) counts so
    /// the header never disagrees with the people shown. The people themselves are
    /// [`Self::shown`], which goes with the details when they are sent (see `Sent`).
    fn apply(
        &mut self,
        current: &mut RoomDetails,
        levels: Option<&RoomPowerLevels>,
        own: &UserId,
        own_name: Option<Option<String>>,
    ) {
        if let Some(cached) = own_name {
            let synced_name = cached.clone().unwrap_or_else(|| own.localpart().to_owned());
            for entry in &mut self.entries {
                if entry.user == own {
                    entry.name.clone_from(&synced_name);
                    entry.display_name.clone_from(&cached);
                }
            }
        } else if current.own_display_name.is_none() {
            current.own_display_name = self
                .entries
                .iter()
                .find(|entry| entry.user == own && entry.status == EntryStatus::Joined)
                .and_then(|entry| entry.display_name.clone());
        }
        current.admin_count = self
            .present(levels, own)
            .iter()
            .filter(|m| !m.invited && !m.banned && m.role >= MemberRole::Admin)
            .count();
        current.members_error.clone_from(&self.error);
        if self.complete && !current.members_loading && !current.members_partial {
            (current.joined, current.invited) = entry_counts(&self.entries);
        }
    }

    /// The list for the screen. Roles and sorting are only redone when the people or
    /// the power levels changed (the room is looked at again on every change of it).
    fn present(&mut self, levels: Option<&RoomPowerLevels>, own: &UserId) -> &Arc<Vec<RoomMember>> {
        let fresh = matches!(&self.shown_from, Some((entries, made_with))
            if *entries == self.entries && same_levels(made_with.as_ref(), levels));
        if !fresh {
            self.shown = Arc::new(present(&self.entries, levels, own));
            self.shown_from = Some((self.entries.clone(), levels.cloned()));
        }
        &self.shown
    }
}

/// Whether two sets of power levels give everyone the same role and the same rights
/// over the others, which is what the member list shows. (`RoomPowerLevels` cannot be
/// compared as a whole. The notification levels are left out: no member's entry
/// depends on them.)
fn same_levels(a: Option<&RoomPowerLevels>, b: Option<&RoomPowerLevels>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.ban == b.ban
                && a.kick == b.kick
                && a.invite == b.invite
                && a.redact == b.redact
                && a.events == b.events
                && a.events_default == b.events_default
                && a.state_default == b.state_default
                && a.users == b.users
                && a.users_default == b.users_default
                && a.rules.privileged_creators == b.rules.privileged_creators
        }
        (Some(_), None) | (None, Some(_)) => false,
    }
}

/// What the details watcher last sent: the details without their member list, and
/// the list apart, as [`MemberList::shown`] was then. While neither changes, nothing
/// is sent, and telling so takes no copy and no comparison of the people.
#[derive(Default)]
struct Sent {
    details: Option<RoomDetails>,
    members: Option<Arc<Vec<RoomMember>>>,
}

impl Sent {
    /// Whether `current` (without members) and `members` differ from what was sent.
    fn differs(&self, current: &RoomDetails, members: &Arc<Vec<RoomMember>>) -> bool {
        self.details.as_ref() != Some(current)
            || !self
                .members
                .as_ref()
                .is_some_and(|sent| Arc::ptr_eq(sent, members) || sent == members)
    }

    /// The details to send, with their members; remembers them as sent.
    fn take(&mut self, current: &RoomDetails, members: &Arc<Vec<RoomMember>>) -> RoomDetails {
        self.details = Some(current.clone());
        self.members = Some(members.clone());
        RoomDetails {
            members: members.to_vec(),
            ..current.clone()
        }
    }
}

fn entry_counts(entries: &[Entry]) -> (u64, u64) {
    let mut joined = 0;
    let mut invited = 0;
    for entry in entries {
        match entry.status {
            EntryStatus::Joined => joined += 1,
            EntryStatus::Invited => invited += 1,
            EntryStatus::Banned => {}
        }
    }
    (joined, invited)
}

/// Whether a list has as many joined and invited people as the room says it has.
fn entries_agree(entries: &[Entry], counts: (u64, u64)) -> bool {
    entry_counts(entries) == counts
}

pub(super) fn role(level: UserPowerLevel) -> MemberRole {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign ruma UserPowerLevel"
    )]
    match level {
        UserPowerLevel::Infinite => MemberRole::Owner,
        UserPowerLevel::Int(level) if level >= Int::from(100) => MemberRole::Admin,
        UserPowerLevel::Int(level) if level >= Int::from(50) => MemberRole::Moderator,
        _ => MemberRole::User,
    }
}

pub(super) fn numeric_level(level: UserPowerLevel) -> i64 {
    match level {
        UserPowerLevel::Infinite => i64::MAX,
        UserPowerLevel::Int(level) => i64::from(level),
        _ => 0,
    }
}

pub(super) fn build_member(
    user: &UserId,
    name: &str,
    status: MemberStatus,
    levels: Option<&RoomPowerLevels>,
    own: &UserId,
) -> RoomMember {
    let level = levels.map_or(UserPowerLevel::Int(0.into()), |l| l.for_user(user));
    let invited = status == EntryStatus::Invited;
    let banned = status == EntryStatus::Banned;
    let not_self = user != own;
    RoomMember {
        user_id: sanitize_line(user.as_str()),
        name: sanitize_line(name),
        role: role(level),
        power_level: numeric_level(level),
        invited,
        banned,
        own: user == own,
        removable: !banned && not_self && levels.is_some_and(|l| l.user_can_kick_user(own, user)),
        bannable: !banned && not_self && levels.is_some_and(|l| l.user_can_ban_user(own, user)),
        unbannable: banned && not_self && levels.is_some_and(|l| l.user_can_unban_user(own, user)),
        role_editable: !banned
            && !invited
            && levels.is_some_and(|l| l.user_can_change_user_power_level(own, user)),
    }
}

/// Roles and order: joined, invited, then banned; highest role first, then by name.
fn present(entries: &[Entry], levels: Option<&RoomPowerLevels>, own: &UserId) -> Vec<RoomMember> {
    let mut members: Vec<RoomMember> = entries
        .iter()
        .map(|entry| build_member(&entry.user, &entry.name, entry.status, levels, own))
        .collect();
    members.sort_by_cached_key(|member| {
        let bucket = if member.banned {
            2u8
        } else if member.invited {
            1
        } else {
            0
        };
        (
            bucket,
            std::cmp::Reverse(member.role),
            std::cmp::Reverse(member.power_level),
            member.name.to_lowercase(),
            member.user_id.clone(),
        )
    });
    members
}

/// The members the store knows. The sync only brings the ones it thinks are needed,
/// so this can be behind the room's own counts.
async fn stored_members(room: &Room) -> Result<Vec<Entry>, String> {
    let wanted = RoomMemberships::JOIN | RoomMemberships::INVITE | RoomMemberships::BAN;
    let members = room.members_no_sync(wanted).await.map_err(|err| {
        tracing::warn!(why = %crate::logsafe::kind(&err), "could not read the room's members");
        "The member list could not be read.".to_owned()
    })?;
    Ok(members
        .iter()
        .filter_map(|member| {
            #[expect(
                clippy::wildcard_enum_match_arm,
                reason = "foreign ruma MembershipState"
            )]
            let status = match *member.membership() {
                MembershipState::Join => EntryStatus::Joined,
                MembershipState::Invite => EntryStatus::Invited,
                MembershipState::Ban => EntryStatus::Banned,
                _ => return None,
            };
            let display_name = member
                .display_name()
                .map(sanitize_line)
                .filter(|s| !crate::text::is_blank(s));
            Some(Entry {
                user: member.user_id().to_owned(),
                name: member.name().to_owned(),
                display_name,
                status,
            })
        })
        .collect())
}

/// The member list as the server has it now. Asked for directly and kept out of the
/// SDK's store on purpose: a full reload there makes the SDK throw away the room's
/// outgoing encryption session, which is too high a price for looking at a list.
struct ServerMembers {
    entries: Vec<Entry>,
    knocks: Vec<RawKnock>,
}

fn parse_member_events(chunk: &[Raw<RoomMemberEvent>]) -> ServerMembers {
    let mut entries = Vec::new();
    let mut knocks = Vec::new();
    for raw in chunk {
        // One event the server got wrong does not cost the rest of the list.
        let Ok(event) = raw.deserialize() else {
            continue;
        };
        let user = event.state_key().to_owned();
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "foreign ruma MembershipState"
        )]
        let status = match event.membership() {
            MembershipState::Join => EntryStatus::Joined,
            MembershipState::Invite => EntryStatus::Invited,
            MembershipState::Ban => EntryStatus::Banned,
            MembershipState::Knock => {
                let (ts, display_name, reason) = match event.as_original() {
                    Some(orig) => (
                        Some(orig.origin_server_ts.get()),
                        orig.content.displayname.as_deref(),
                        orig.content.reason.as_deref(),
                    ),
                    None => (None, None, None),
                };
                knocks.push(raw_knock(ts, user, display_name, reason));
                continue;
            }
            _ => continue,
        };
        let display_name = event
            .as_original()
            .and_then(|e| e.content.displayname.as_deref())
            .map(sanitize_line)
            .filter(|s| !crate::text::is_blank(s));
        let name = event
            .as_original()
            .and_then(|event| event.content.displayname.clone())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| user.localpart().to_owned());
        entries.push(Entry {
            user,
            name,
            display_name,
            status,
        });
    }
    sort_raw_knocks(&mut knocks);
    ServerMembers { entries, knocks }
}

async fn fetch_member_events(
    client: &Client,
    room: &Room,
    membership: Option<MembershipState>,
) -> Result<ServerMembers, String> {
    let mut request = get_member_events::v3::Request::new(room.room_id().to_owned());
    request.membership = membership;
    let response = rt::timeout(MEMBERS_TIMEOUT, client.send(request))
        .await
        .map_err(|_| "The member list took too long to arrive.".to_owned())?
        .map_err(|err| failed("load the member list", &err.into()).could_not())?;
    Ok(parse_member_events(&response.chunk))
}

async fn server_members(client: &Client, room: &Room) -> Result<ServerMembers, String> {
    fetch_member_events(client, room, None).await
}

/// Who is in `room` or invited, as the server says it now. `None` if it does not, or sends a list
/// that lacks us, which is none.
async fn people_now(client: &Client, room: &Room) -> Option<Vec<OwnedUserId>> {
    let members = rt::timeout(STEP, server_members(client, room)).await;
    let entries = members.ok()?.ok()?.entries.into_iter();
    let there = entries.filter(|entry| match entry.status {
        EntryStatus::Joined | EntryStatus::Invited => true,
        EntryStatus::Banned => false,
    });
    let there: Vec<_> = there.map(|entry| entry.user).collect();
    there
        .iter()
        .any(|id| id == room.own_user_id())
        .then_some(there)
}

/// Who is in `room` or invited, beside us, to do `what` with them.
///
/// Also where the store's list counts as whole the server is asked: who was invited a moment ago
/// is not on it before the sync has told of them. Without an answer that list has to do.
async fn others_in(
    client: &Client,
    room: &Room,
    door: &Door,
    what: &'static str,
) -> Result<Vec<String>, String> {
    let ask = room.are_members_synced() && room.active_members_count() <= MAX_MEMBERS;
    let now = if ask {
        people_now(client, room).await
    } else {
        None
    };
    let there = match now {
        Some(there) => there,
        None => {
            // (This asks the server if the store's list does not count as whole.)
            let loaded = door.load_members(room, MEMBERS_TIMEOUT).await;
            loaded.map_err(|unsaid| unsaid.told(what))?;
            let members = room.members_no_sync(RoomMemberships::ACTIVE).await;
            let members = members.map_err(|err| failed(what, &err).could_not())?;
            members.iter().map(|m| m.user_id().to_owned()).collect()
        }
    };
    let others = there.iter().filter(|&id| id != room.own_user_id());
    Ok(others.map(ToString::to_string).collect())
}

async fn server_knocks(client: &Client, room: &Room) -> Result<Vec<RawKnock>, String> {
    fetch_member_events(client, room, Some(MembershipState::Knock))
        .await
        .map(|s| s.knocks)
}

#[derive(Clone, PartialEq, Eq)]
struct RawKnock {
    timestamp: u64,
    user: OwnedUserId,
    name: String,
    reason: Option<String>,
}

fn raw_knock(
    timestamp: Option<UInt>,
    user: OwnedUserId,
    display_name: Option<&str>,
    reason: Option<&str>,
) -> RawKnock {
    let name = display_name
        .map(sanitize_line)
        .filter(|s| !crate::text::is_blank(s))
        .unwrap_or_else(|| sanitize_line(user.localpart()));
    let reason = reason
        .map(|r| crate::text::truncate(sanitize_line(r).trim(), crate::model::Deletion::REASON_MAX))
        .filter(|s| !s.is_empty());
    RawKnock {
        timestamp: timestamp.map_or(0, u64::from),
        user,
        name,
        reason,
    }
}

fn sort_raw_knocks(knocks: &mut [RawKnock]) {
    knocks.sort_by(|a, b| {
        a.timestamp
            .cmp(&b.timestamp)
            .then_with(|| a.user.cmp(&b.user))
    });
}

/// Everything about the room but its members.
async fn stored_knocks(room: &Room) -> Vec<RawKnock> {
    let Ok(members) = room.members_no_sync(RoomMemberships::KNOCK).await else {
        return Vec::new();
    };
    let mut out: Vec<RawKnock> = members
        .into_iter()
        .map(|m| {
            raw_knock(
                m.event().timestamp(),
                m.user_id().to_owned(),
                m.display_name(),
                m.event().reason(),
            )
        })
        .collect();
    sort_raw_knocks(&mut out);
    out
}

fn build_knock_requests(
    raw: &[RawKnock],
    levels: Option<&RoomPowerLevels>,
    own: &UserId,
) -> Vec<RoomKnockRequest> {
    raw.iter()
        .filter_map(|k| {
            let not_self = k.user != own;
            let acceptable = not_self && levels.is_some_and(|l| l.user_can_invite(own));
            let declinable = not_self && levels.is_some_and(|l| l.user_can_kick_user(own, &k.user));
            let bannable = not_self && levels.is_some_and(|l| l.user_can_ban_user(own, &k.user));
            (acceptable || declinable || bannable).then(|| RoomKnockRequest {
                user_id: sanitize_line(k.user.as_str()),
                name: k.name.clone(),
                reason: k.reason.clone(),
                acceptable,
                declinable,
                bannable,
            })
        })
        .collect()
}

/// `own_name`: our name in the room as `OwnRoomNames` has it, if it knows the room.
async fn head(
    room: &Room,
    door: &Door,
    notify_settings: &NotificationSettings,
    levels: Option<&RoomPowerLevels>,
    own_name: Option<Option<String>>,
    raw_knocks: &[RawKnock],
) -> RoomDetails {
    let joined = room.state() == RoomState::Joined;
    let own = room.own_user_id();
    let can = |check: &dyn Fn(&RoomPowerLevels) -> bool| levels.is_some_and(check);
    let name = super::names::room_name(room).await;
    let encrypted = if joined {
        on_server::encrypted(room, door).await
    } else {
        None
    };
    // With the encryption just looked up (from the server, if the store did not know it).
    let notify = match notification_mode_as(notify_settings, room, encrypted).await {
        Some(RoomNotificationMode::AllMessages) => Some(NotifyLevel::All),
        Some(RoomNotificationMode::MentionsAndKeywordsOnly) => Some(NotifyLevel::Mentions),
        Some(RoomNotificationMode::Mute) => Some(NotifyLevel::Mute),
        None => None,
    };
    // The store knows all of this by now, unless the encryption could not be found out.
    let newcomers_read_past = encrypted.is_some()
        && !room.is_space()
        && matches!(
            super::invite::past_messages(room, door).await,
            PastMessages::Shareable | PastMessages::Open
        );
    let own_pl = levels.map(|l| l.for_user(own));
    let own_is_creator = matches!(own_pl, Some(UserPowerLevel::Infinite));
    let own_power_level = own_pl.map_or(0, numeric_level);
    let own_display_name = if joined {
        if let Some(cached) = own_name {
            cached
        } else {
            room.get_member_no_sync(own)
                .await
                .ok()
                .flatten()
                .and_then(|member| member.display_name().map(sanitize_line))
                .filter(|name| !crate::text::is_blank(name))
        }
    } else {
        None
    };
    let canonical_alias = room.canonical_alias().map(|a| sanitize_line(a.as_str()));
    let alt_aliases: Vec<String> = room
        .alt_aliases()
        .into_iter()
        .map(|a| sanitize_line(a.as_str()))
        .collect();
    RoomDetails {
        name: sanitize_line(&name),
        topic: sanitize(room.topic().unwrap_or_default().trim()),
        alias: canonical_alias
            .clone()
            .or_else(|| alt_aliases.first().cloned()),
        avatar_url: room.avatar_url().and_then(|u| super::safety::safe_mxc(&u)),
        own_display_name,
        encrypted,
        direct: room.is_direct().await.unwrap_or(false),
        joined: room.joined_members_count(),
        invited: room.invited_members_count(),
        favourite: room.is_favourite(),
        low_priority: room.is_low_priority(),
        notify,
        join_rule: room.join_rule().map(RoomJoinRule::from),
        known_rules: room.version().as_ref().and_then(KnownRules::of),
        history_visibility: joined.then(|| RoomHistory::from(room.history_visibility_or_default())),
        canonical_alias,
        alt_aliases,
        own_homeserver: Some(own.server_name().to_string()),
        settings_power: RoomSettingsPower::from_levels(levels, own),
        permissions: levels.map(RoomPermissions::from_levels).unwrap_or_default(),
        can_rename: can(&|levels| levels.user_can_send_state(own, StateEventType::RoomName)),
        can_set_topic: can(&|levels| levels.user_can_send_state(own, StateEventType::RoomTopic)),
        can_invite: can(&|levels| levels.user_can_invite(own)),
        own_power_level,
        own_is_creator,
        knock_requests: if joined {
            build_knock_requests(raw_knocks, levels, own)
        } else {
            Vec::new()
        },
        newcomers_read_past,
        tombstoned: room.is_tombstoned(),
        older_rooms: !leaving::older_rooms(room).is_empty(),
        version: room
            .version()
            .map(|version| truncate(&sanitize_line(version.as_str()), 32)),
        ..RoomDetails::default()
    }
}

fn parse_local_alias(raw: &str, own_server: &ServerName) -> Result<OwnedRoomAliasId, String> {
    let cleaned = sanitize_line(raw).trim().to_owned();
    let alias = RoomAliasId::parse(&cleaned)
        .map_err(|_| "Enter a room address like #name:server.".to_owned())?;
    if alias.server_name() != own_server {
        return Err(format!(
            "Local addresses must use your homeserver (:{own_server})."
        ));
    }
    Ok(alias)
}

fn parse_room_aliases(
    canonical: Option<String>,
    alt_aliases: Vec<String>,
) -> Result<(Option<OwnedRoomAliasId>, Vec<OwnedRoomAliasId>), String> {
    let main = match canonical.map(|s| sanitize_line(&s).trim().to_owned()) {
        Some(s) if !s.is_empty() => Some(
            RoomAliasId::parse(&s)
                .map_err(|_| "That main address is not a valid room address.".to_owned())?,
        ),
        _ => None,
    };
    let mut alts = Vec::new();
    for raw in alt_aliases {
        let cleaned = sanitize_line(&raw).trim().to_owned();
        if cleaned.is_empty() {
            continue;
        }
        let parsed = RoomAliasId::parse(&cleaned)
            .map_err(|_| "An alternate address is not a valid room address.".to_owned())?;
        if main.as_ref() != Some(&parsed) && !alts.contains(&parsed) {
            alts.push(parsed);
        }
    }
    Ok((main, alts))
}

async fn fetch_local_aliases(client: &Client, room: &Room) -> Result<Vec<String>, String> {
    let req = AliasesRequest::new(room.room_id().to_owned());
    let resp = rt::timeout(Duration::from_secs(5), client.send(req))
        .await
        .map_err(|_| "Asking for local room addresses took too long.".to_owned())?
        .map_err(|err| failed("list local addresses", &err.into()).could_not())?;
    let mut aliases: Vec<String> = resp
        .aliases
        .into_iter()
        .map(|a| sanitize_line(a.as_str()))
        .collect();
    aliases.sort();
    aliases.dedup();
    Ok(aliases)
}

/// What to do about the member list, given the room's counts.
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    /// The list is as long as the room says.
    Fine,
    /// Ask the server now.
    Ask,
    /// Ask the server, but not before this much time has passed.
    Wait(Duration),
    /// Too many to ask for; what is known here has to do.
    TooLarge,
    /// Asking did not help for these counts.
    GaveUp,
}

fn plan(
    agrees: bool,
    counts: (u64, u64),
    gave_up: Option<(u64, u64)>,
    since_asked: Option<Duration>,
) -> Plan {
    let total = counts.0 + counts.1;
    if agrees {
        Plan::Fine
    } else if total > MAX_MEMBERS {
        Plan::TooLarge
    } else if gave_up == Some(counts) {
        Plan::GaveUp
    } else {
        match since_asked {
            Some(since) if total > LARGE_ROOM && since < LARGE_ROOM_REFETCH => {
                Plan::Wait(LARGE_ROOM_REFETCH - since)
            }
            _ => Plan::Ask,
        }
    }
}

async fn joined_ancestor_space_names(
    client: &Client,
    space_service: &SpaceService,
    room_id: &RoomId,
    left: &super::left::LeftRooms,
) -> Vec<String> {
    let Ok(ancestors) = rt::timeout(
        Duration::from_secs(5),
        space_service.joined_ancestors_of(room_id),
    )
    .await
    else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for ancestor_id in ancestors {
        if ancestor_id == room_id {
            continue;
        }
        let Some(space) = client.get_room(&ancestor_id) else {
            continue;
        };
        if space.state() != RoomState::Joined || left.gone(&space) {
            continue;
        }
        let raw = super::names::room_display_name(&space);
        let name = sanitize_line(raw.trim());
        if crate::text::is_blank(&name) || names.contains(&name) {
            continue;
        }
        names.push(name);
    }
    names
}

async fn fetch_effective_retention(room: &Room) -> Option<RoomRetention> {
    let Ok(Ok(Some(content))) =
        rt::timeout(Duration::from_secs(10), room.effective_retention(true)).await
    else {
        return None;
    };
    let retention = RoomRetention {
        min_lifetime: content.min_lifetime(),
        max_lifetime: content.max_lifetime(),
    };
    (!retention.is_empty()).then_some(retention)
}

/// The changes of `room`'s info for [`watch`], polled only when they woke: an eyeball
/// subscriber, which keeps a waker on every poll that finds nothing new until the info
/// changes, so the watch's turns for a refresh or a postponed fetch left it one each
/// (`wakers`).
fn info_changes(
    room: &matrix_sdk::Room,
) -> crate::wakers::Woken<impl futures::Stream<Item = matrix_sdk::RoomInfo> + use<>> {
    crate::wakers::Woken::new(room.subscribe_info())
}

/// Sends the room's details: at once from what is known here, again when the member
/// list had to be asked for, and then whenever something that is shown changes.
#[allow(clippy::too_many_arguments)]
async fn watch(
    client: Client,
    room_id: String,
    events: crate::matrix::MatrixEventTx,
    mut refresh: watch::Receiver<u64>,
    own_room_names: super::people::OwnRoomNames,
    notify_settings: NotificationSettings,
    left: super::left::LeftRooms,
    space_service: Arc<SpaceService>,
    door: Door,
) {
    let emit = |result: Result<RoomDetails, String>| {
        events
            .send(MatrixEvent::Manage(ManageEvent::Info {
                room_id: room_id.clone(),
                result: result.map(Box::new),
            }))
            .is_ok()
    };
    let room = match room(&client, &room_id) {
        Ok(room) => room,
        Err(err) => {
            emit(Err(err));
            return;
        }
    };
    let own = room.own_user_id().to_owned();
    let mut changes = info_changes(&room);
    // The notification level is not part of the room: it is in the account's push
    // rules, and a change of those (made here or arriving) is news of its own.
    let mut notify_changes = notify_settings.subscribe_to_changes();
    let mut notify_open = true;
    let mut list = MemberList::default();
    let mut knocks_loaded = false;
    let mut force_knocks = false;
    let mut raw_knocks: Vec<RawKnock> = Vec::new();
    let mut sent = Sent::default();
    let mut force_refresh = false;
    let mut local_aliases: Vec<String> = Vec::new();
    let mut local_aliases_error: Option<String> = None;
    let mut local_aliases_loaded = false;
    let mut force_aliases = false;
    let mut retention: Option<RoomRetention> = None;
    let mut retention_loaded = false;
    let mut force_retention = false;
    // For a space: the names the server gave for its rooms that this client is not in.
    let mut space_names = super::spaces::Named::new();
    let mut space_names_loaded = false;
    let mut force_space_names = false;
    loop {
        if refresh.has_changed().unwrap_or(false) {
            force_refresh = true;
            force_aliases = true;
            force_knocks = true;
            force_retention = true;
            force_space_names = true;
        }
        refresh.borrow_and_update();
        // Looked at afresh every time: an invitation may have been accepted meanwhile.
        let state = room.state();
        // The room list tells of a room that is gone, but not of a space deeper than
        // the list of spaces goes: the view is told here. A room left here is gone too,
        // though a late answer can bring it back looking joined (see `super::left`).
        if matches!(state, RoomState::Left | RoomState::Banned) || left.gone(&room) {
            let _ = events.send(MatrixEvent::Manage(ManageEvent::Gone {
                room_id: room_id.clone(),
            }));
            return;
        }
        let joined = state == RoomState::Joined;
        // Not arrived yet (just joined): the defaults meanwhile, and said so.
        let mut permissions_pending = false;
        let levels = if joined {
            let read = room.power_levels().await;
            permissions_pending = read.is_err();
            match read.ok() {
                Some(levels) => Some(levels),
                None => Some(room.power_levels_or_default().await),
            }
        } else {
            None
        };
        if joined && !knocks_loaded && raw_knocks.is_empty() {
            raw_knocks = stored_knocks(&room).await;
        } else if !joined {
            knocks_loaded = false;
            force_knocks = false;
            raw_knocks.clear();
            local_aliases.clear();
            local_aliases_error = None;
            local_aliases_loaded = false;
            force_aliases = false;
            retention = None;
            retention_loaded = false;
            force_retention = false;
        }
        // Our name in the room, looked at once for all that is sent this time round: the
        // details and our entry in the member list say the same of us, even when a member
        // event of ours lands meanwhile. One that lands asks for another look (see
        // `people::follow_members`), which sees it.
        let own_name = own_room_names.get(&room_id);
        let mut current = head(
            &room,
            &door,
            &notify_settings,
            levels.as_ref(),
            own_name.clone(),
            &raw_knocks,
        )
        .await;
        current.permissions_pending = permissions_pending;
        current.local_aliases = local_aliases.clone();
        current.local_aliases_error = local_aliases_error.clone();
        if joined {
            current.allow = super::access::allowed(&client, &room, &left).await;
            current.in_spaces =
                joined_ancestor_space_names(&client, &space_service, room.room_id(), &left).await;
            current.image_packs = rt::timeout(
                Duration::from_secs(5),
                super::emotes::room_stable_packs(&room),
            )
            .await
            .unwrap_or_default();
        }
        current.retention = retention;
        if joined && room.is_space() {
            current.space =
                Some(super::spaces::space_details(&client, &room, &space_names, &left).await);
        }
        let counts = (current.joined, current.invited);
        let mut wait = None;
        if joined {
            // The room's info changes with every message. The members are only read
            // again when their number changes, and never in rooms too large to list.
            let unread = list.counts.is_none();
            let too_large = counts.0 + counts.1 > MAX_MEMBERS;
            if unread || (list.counts != Some(counts) && !too_large) {
                list.counts = Some(counts);
                match stored_members(&room).await {
                    // A list that is behind does not replace one that was right.
                    Ok(entries) if unread || entries_agree(&entries, counts) => {
                        list.entries = entries;
                        list.error = None;
                    }
                    Ok(_) => {}
                    Err(error) => {
                        list.error = Some(error);
                        list.complete = false;
                    }
                }
            }
            let since = list.asked.map(|at| at.elapsed());
            if force_refresh && !too_large {
                force_refresh = false;
                current.members_loading = true;
                list.complete = false;
            } else {
                force_refresh = false;
                match plan(list.agrees(counts, &own), counts, list.gave_up, since) {
                    Plan::Fine => {
                        list.error = None;
                        list.complete = true;
                    }
                    Plan::GaveUp => {}
                    Plan::TooLarge => {
                        current.members_partial = true;
                        list.complete = false;
                    }
                    Plan::Wait(time) => {
                        wait = Some(time);
                        list.complete = false;
                    }
                    Plan::Ask => {
                        current.members_loading = true;
                        list.complete = false;
                    }
                }
            }
        } else {
            force_refresh = false;
            list = MemberList::default();
        }
        list.apply(&mut current, levels.as_ref(), &own, own_name.clone());
        let ask = current.members_loading;
        let ask_knocks = joined && !ask && (!knocks_loaded || force_knocks);
        let ask_aliases = joined && (!local_aliases_loaded || force_aliases);
        let ask_retention = joined && (!retention_loaded || force_retention);
        // Only when a room of the space has no name: asking costs a request.
        let ask_space_names = (!space_names_loaded || force_space_names)
            && current
                .space
                .as_ref()
                .is_some_and(super::spaces::names_missing);
        force_knocks = false;
        force_aliases = false;
        force_retention = false;
        force_space_names = false;
        if sent.differs(&current, &list.shown) && !emit(Ok(sent.take(&current, &list.shown))) {
            return;
        }
        if ask || ask_knocks || ask_aliases || ask_retention || ask_space_names {
            if ask {
                list.asked = Some(Instant::now());
                match server_members(&client, &room).await {
                    Ok(server) => {
                        list.entries = server.entries;
                        raw_knocks = server.knocks;
                        knocks_loaded = true;
                        list.error = None;
                        list.complete = true;
                        if !list.agrees(counts, &own) {
                            list.gave_up = Some(counts);
                        }
                    }
                    // What is shown stays; the reason goes next to it.
                    Err(error) => {
                        list.error = Some(error);
                        list.complete = false;
                        list.gave_up = Some(counts);
                    }
                }
                current.members_loading = false;
                list.apply(&mut current, levels.as_ref(), &own, own_name.clone());
            } else if ask_knocks {
                knocks_loaded = true;
                if let Ok(knocks) = server_knocks(&client, &room).await {
                    raw_knocks = knocks;
                }
            }
            if joined {
                current.knock_requests = build_knock_requests(&raw_knocks, levels.as_ref(), &own);
            }
            if ask_aliases {
                local_aliases_loaded = true;
                match fetch_local_aliases(&client, &room).await {
                    Ok(aliases) => {
                        local_aliases = aliases;
                        local_aliases_error = None;
                    }
                    Err(err) => {
                        local_aliases_error = Some(err);
                    }
                }
                current.local_aliases = local_aliases.clone();
                current.local_aliases_error = local_aliases_error.clone();
            }
            if ask_retention {
                retention_loaded = true;
                retention = fetch_effective_retention(&room).await;
                current.retention = retention;
            }
            if ask_space_names {
                space_names_loaded = true;
                space_names = super::spaces::hierarchy_names(&client, &room).await;
                current.space =
                    Some(super::spaces::space_details(&client, &room, &space_names, &left).await);
            }
            if sent.differs(&current, &list.shown) && !emit(Ok(sent.take(&current, &list.shown))) {
                return;
            }
        }
        // Until the room changes, a moderation event or knock arrives, or a postponed fetch is due.
        let deadline = wait.map(|time| Instant::now() + time);
        let burst = tokio::select! {
            change = futures::StreamExt::next(&mut changes) => {
                if change.is_none() {
                    return;
                }
                true
            }
            changed = refresh.changed() => {
                if changed.is_err() {
                    return;
                }
                force_refresh = true;
                force_aliases = true;
                force_knocks = true;
                force_retention = true;
                force_space_names = true;
                false
            }
            change = async {
                if notify_open {
                    notify_changes.recv().await
                } else {
                    std::future::pending().await
                }
            } => {
                // Missed news means something changed: look again all the same.
                if matches!(change, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                    notify_open = false;
                }
                false
            }
            () = rt::until(deadline) => false,
        };
        if burst {
            // Changes come in bursts (a sync brings several); one look afterwards is enough.
            rt::sleep(Duration::from_millis(300)).await;
            while let Some(Some(_)) =
                crate::wakers::next_now(std::pin::Pin::new(&mut changes)).await
            {}
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
