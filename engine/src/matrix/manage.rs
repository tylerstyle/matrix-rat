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
pub(super) mod tests {
    use super::*;
    use crate::matrix::left::LeftRooms;
    use crate::matrix::left::testing::{BOB, Server};
    use crate::matrix::{MatrixCmd, spawn};
    use crate::paths::Paths;
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::room_id;

    /// The room's info keeps no waker for the watch's turns for other things (a
    /// refresh, a postponed fetch), as eyeball's `Subscriber` kept one each.
    #[tokio::test]
    async fn a_room_s_info_keeps_no_waker_for_turns_of_the_watch_it_did_not_wake() {
        use crate::wakers::testing::kept_over_turns;

        let client = Server {
            joined: vec!["!a:localhost"],
            ..Server::default()
        }
        .client()
        .await;
        let room = client.get_room(room_id!("!a:localhost")).unwrap();
        let mut bare = room.subscribe_info();
        assert!(
            kept_over_turns(&mut bare, 50) >= 50,
            "as the SDK hands it out"
        );
        let mut changes = info_changes(&room);
        assert_eq!(kept_over_turns(&mut changes, 50), 0);
        assert!(
            changes.kept() <= 1,
            "the info kept {} wakers",
            changes.kept()
        );
    }

    /// What a command left running holds the session's client: it is given up when the
    /// session ends, so that nothing of the session outlives it.
    #[tokio::test]
    async fn commands_left_running_end_with_the_session() {
        let client = Server::default().client().await;
        let settings = client.notification_settings().await;
        let space_service = Arc::new(SpaceService::new(client.clone()).await);
        let (events, _received) = crate::matrix::matrix_event_channel();
        let mut manager = Manager::new(
            client,
            events,
            crate::matrix::people::OwnRoomNames::default(),
            Arc::new(Notify::new()),
            Arc::new(watch::Sender::new(0)),
            LeftRooms::default(),
            settings,
            Arc::new(Notify::new()),
            space_service,
        );
        let (held, released) = tokio::sync::oneshot::channel::<()>();
        manager.spawn_guarded_task(
            "manage::test_hold",
            Limit::asks(TASK_BUDGET),
            async move {
                let _held = held;
                std::future::pending::<()>().await;
            },
            ManageEvent::Opened {
                request: 1,
                result: Err("unexpected".to_owned()),
            },
        );
        // Opening and closing the room info view leave it running: what was started on
        // the server carries on (a leave, a kick, a new name).
        manager.handle(ManageCmd::Info {
            room_id: "!elsewhere:localhost".to_owned(),
        });
        manager.handle(ManageCmd::StopInfo);
        // Time for an abort, had there been one, to take effect.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut released = released;
        assert!(
            matches!(
                released.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ),
            "given up with the room info view"
        );
        manager.stop();
        let outcome = tokio::time::timeout(Duration::from_secs(10), released)
            .await
            .expect("the work was given up");
        assert!(outcome.is_err(), "it ended without finishing");
    }

    /// A panic inside a `Manager::spawn_guarded_task` delivers its fallback
    /// `ManageEvent` so modal `busy` state clears instead of spinning forever.
    #[tokio::test]
    async fn panicking_manage_task_delivers_fallback_event() {
        let client = crate::matrix::left::testing::Server::default()
            .client()
            .await;
        let settings = client.notification_settings().await;
        let space_service =
            Arc::new(matrix_sdk_ui::spaces::SpaceService::new(client.clone()).await);
        let (events, mut received) = crate::matrix::matrix_event_channel();
        let mut manager = Manager::new(
            client,
            events,
            crate::matrix::people::OwnRoomNames::default(),
            Arc::new(Notify::new()),
            Arc::new(watch::Sender::new(0)),
            LeftRooms::default(),
            settings,
            Arc::new(Notify::new()),
            space_service,
        );
        manager.spawn_guarded_task(
            "manage::join",
            Limit::changes(TASK_BUDGET, "you joined the room"),
            async {
                panic!("synthetic manage join panic");
            },
            ManageEvent::Opened {
                request: 55,
                result: Err("Could not join the room.".to_owned()),
            },
        );
        let ev = tokio::time::timeout(Duration::from_secs(2), received.recv())
            .await
            .expect("timed out waiting for manage fallback")
            .expect("events closed");
        assert!(matches!(
            ev,
            MatrixEvent::Manage(ManageEvent::Opened {
                request: 55,
                result: Err(_),
            })
        ));
    }

    /// A command that runs out of its budget (in the browser a request that is never
    /// answered is never given up) is told, saying why, and only once.
    #[tokio::test]
    async fn a_command_that_runs_out_of_its_budget_is_told_in_time() {
        let client = crate::matrix::left::testing::Server::default()
            .client()
            .await;
        let settings = client.notification_settings().await;
        let space_service =
            Arc::new(matrix_sdk_ui::spaces::SpaceService::new(client.clone()).await);
        let (events, mut received) = crate::matrix::matrix_event_channel();
        let mut manager = Manager::new(
            client,
            events,
            crate::matrix::people::OwnRoomNames::default(),
            Arc::new(Notify::new()),
            Arc::new(watch::Sender::new(0)),
            LeftRooms::default(),
            settings,
            Arc::new(Notify::new()),
            space_service,
        );
        manager.task_budget = Duration::from_millis(200);
        for (limit, told) in [
            (
                Limit::asks(TASK_BUDGET),
                "Could not open the chat: the server did not answer in time",
            ),
            // A change may have been made.
            (
                Limit::changes(TASK_BUDGET, "the chat was started"),
                "It is not known whether the chat was started: the server did not answer in time",
            ),
        ] {
            manager.spawn_guarded_task(
                "manage::direct_chat",
                limit,
                std::future::pending(),
                ManageEvent::Opened {
                    request: 56,
                    result: Err("Could not open the chat.".to_owned()),
                },
            );
            let event = tokio::time::timeout(Duration::from_secs(5), received.recv())
                .await
                .expect("the popup would wait for ever")
                .expect("events closed");
            let MatrixEvent::Manage(ManageEvent::Opened {
                request: 56,
                result: Err(text),
            }) = event
            else {
                panic!("not the command's answer");
            };
            assert_eq!(text, told);
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(300), received.recv())
                .await
                .is_err(),
            "told once"
        );
    }

    /// The room commands of a session with `client`, and what they answer.
    pub(super) async fn commands(
        client: &Client,
        left: &LeftRooms,
    ) -> (Manager, crate::matrix::MatrixEventRx) {
        let (events, received) = crate::matrix::matrix_event_channel();
        let manager = Manager::new(
            client.clone(),
            events,
            crate::matrix::people::OwnRoomNames::default(),
            Arc::new(Notify::new()),
            Arc::new(watch::Sender::new(0)),
            left.clone(),
            client.notification_settings().await,
            Arc::new(Notify::new()),
            Arc::new(SpaceService::new(client.clone()).await),
        );
        (manager, received)
    }

    /// Runs `command`, whose request to a path with `silent` in it gets no answer, with the
    /// clock going straight to the next limit once it was asked. What it says, and when.
    pub(super) async fn unanswered(
        server: &crate::matrix::spaces::fake::Server,
        manager: &mut Manager,
        received: &mut crate::matrix::MatrixEventRx,
        command: ManageCmd,
        silent: impl Fn(&crate::matrix::spaces::fake::Request) -> bool,
    ) -> (ManageEvent, Duration) {
        let before = server.requests().len();
        let name = command.name();
        let began = tokio::time::Instant::now();
        manager.handle(command);
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !server.requests()[before..].iter().any(&silent) {
            if let Ok(MatrixEvent::Manage(event)) = received.try_recv()
                && is_answer(&event)
            {
                panic!("{name} was answered before it asked: {}", told(event));
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{name} asked only for {:?}",
                &server.requests()[before..]
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::pause();
        let event = loop {
            if let MatrixEvent::Manage(event) = received.recv().await.expect("events closed")
                && is_answer(&event)
            {
                break event;
            }
        };
        let took = began.elapsed();
        tokio::time::resume();
        (event, took)
    }

    /// Whether it says what became of a command, or shows what was asked for.
    fn is_answer(event: &ManageEvent) -> bool {
        matches!(
            event,
            ManageEvent::Done { .. }
                | ManageEvent::StepDone { .. }
                | ManageEvent::Info { .. }
                | ManageEvent::SpaceEdited { .. }
                | ManageEvent::Left { .. }
                | ManageEvent::Opened { .. }
                | ManageEvent::Knocked { .. }
                | ManageEvent::SpaceCreated { .. }
        )
    }

    /// Why a change was not made, or not known to be.
    pub(super) fn told(event: ManageEvent) -> String {
        match event {
            ManageEvent::Done { result, .. }
            | ManageEvent::StepDone { result, .. }
            | ManageEvent::SpaceEdited { result, .. }
            | ManageEvent::Left { result, .. } => result.unwrap_err(),
            ManageEvent::Opened { result, .. }
            | ManageEvent::Knocked { result, .. }
            | ManageEvent::SpaceCreated { result, .. } => result.unwrap_err(),
            other => panic!("not the answer to a change: {other:?}"),
        }
    }

    /// A small change is told of after as long as one request may take, or two; what may
    /// rightly take long keeps its time. In both cases the server may have done it, and
    /// nothing says that it could not be done.
    #[tokio::test]
    async fn a_change_without_an_answer_is_told_as_not_known_and_a_small_one_soon() {
        changes_without_an_answer(None).await;
    }

    /// Natively the SDK gives a request up after thirty seconds itself, before some commands
    /// have used up their time, and at the same moment as others.
    #[tokio::test]
    async fn a_change_whose_request_the_sdk_gave_up_is_told_as_not_known() {
        changes_without_an_answer(Some(Duration::from_millis(29_500))).await;
    }

    /// `patience`: how long the SDK waits for an answer, if not for ever.
    async fn changes_without_an_answer(patience: Option<Duration>) {
        use crate::matrix::spaces::fake;

        const ROOM: &str = "!room:localhost";
        const SPACE: &str = "!space:localhost";
        const OLD: &str = "!old:localhost";
        const NEW: &str = "!new:localhost";
        const BOB: &str = "@bob:localhost";
        let content = || serde_json::json!({ "users": { fake::ME: 100 } });
        let levels = || fake::state(LEVELS, "", content());
        let bob = fake::state(
            "m.room.member",
            BOB,
            serde_json::json!({ "membership": "join" }),
        );
        let child = serde_json::json!({ "via": ["localhost"] });
        let closed = serde_json::json!({ "body": "", "replacement_room": NEW });
        // The server says what it is asked, and is silent about what it is to change.
        let changes =
            |request: &fake::Request| request.method != "GET" && !request.path.contains("/keys/");
        let server = fake::Server::answering(
            serde_json::json!({ "join": {
                ROOM: fake::joined(false, vec![levels(), bob]),
                SPACE: fake::joined(true, vec![
                    levels(),
                    fake::state("m.space.child", ROOM, child),
                ]),
                OLD: fake::joined(false, vec![
                    levels(),
                    fake::state("m.room.tombstone", "", closed),
                ]),
            } }),
            Box::new(move |request| {
                if changes(request) {
                    return Some(fake::Reply::Never);
                }
                if fake::asks_for_the_limit(request) {
                    return Some(fake::Reply::Json(fake::UPLOADS.into()));
                }
                let path = request.path.as_str();
                if path.contains("/state/m.room.encryption/") {
                    let none = serde_json::json!({ "errcode": "M_NOT_FOUND", "error": "" });
                    return Some(fake::Reply::Status(404, none.to_string()));
                }
                let said = if path.contains("/state/m.room.member/") {
                    serde_json::json!({ "membership": "join" })
                } else if path.contains("/state/m.room.power_levels") {
                    content()
                } else if path.ends_with("/members") {
                    serde_json::json!({ "chunk": [] })
                } else if path.ends_with("/capabilities") {
                    serde_json::json!({ "capabilities": {} })
                } else {
                    return None;
                };
                Some(fake::Reply::Json(said.to_string()))
            }),
        )
        .await;
        let client = match patience {
            Some(patience) => fake::impatient_client(&server, patience).await,
            None => fake::waiting_client(&server).await,
        };
        let left = LeftRooms::default();
        let (mut manager, mut received) = commands(&client, &left).await;

        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let picture = crate::upload::Source::Bytes {
            name: "rats.png".to_owned(),
            mime: "image/png".to_owned(),
            data: png.into_inner().into(),
            video: None,
            small: None,
        };
        let (room_id, user_id) = (|| ROOM.to_owned(), || BOB.to_owned());
        let some = |text: &str| Some(text.to_owned());
        let commands: Vec<(ManageCmd, u64, &str)> = vec![
            (
                ManageCmd::SetName {
                    room_id: room_id(),
                    name: "Rats".into(),
                },
                30,
                "the room was renamed",
            ),
            (
                ManageCmd::SetTopic {
                    room_id: room_id(),
                    topic: "Cheese".into(),
                },
                30,
                "the topic was changed",
            ),
            (
                ManageCmd::Kick {
                    request: 1,
                    room_id: room_id(),
                    user_id: user_id(),
                    reason: None,
                },
                30,
                "they were removed",
            ),
            (
                ManageCmd::Ban {
                    request: 1,
                    room_id: room_id(),
                    user_id: user_id(),
                    reason: None,
                },
                30,
                "they were banned",
            ),
            (
                ManageCmd::Unban {
                    request: 1,
                    room_id: room_id(),
                    user_id: user_id(),
                    reason: None,
                },
                30,
                "they were unbanned",
            ),
            (
                ManageCmd::DeclineKnock {
                    request: 1,
                    room_id: room_id(),
                    user_id: user_id(),
                },
                30,
                "the request to join was declined",
            ),
            (
                ManageCmd::BanKnock {
                    request: 1,
                    room_id: room_id(),
                    user_id: user_id(),
                    reason: None,
                },
                30,
                "they were banned",
            ),
            (
                ManageCmd::SetRole {
                    request: 1,
                    room_id: room_id(),
                    user_id: user_id(),
                    level: 50,
                },
                60,
                "the role was changed",
            ),
            (
                ManageCmd::SetPermissions {
                    room_id: room_id(),
                    edit: PermissionsEdit {
                        next: RoomPermissions {
                            invite: 50,
                            ..RoomPermissions::default()
                        },
                        ..PermissionsEdit::default()
                    },
                },
                60,
                "the permissions were changed",
            ),
            (
                ManageCmd::SetGuestAccess {
                    room_id: room_id(),
                    access: RoomGuestAccess::Forbidden,
                },
                30,
                "guest access was changed",
            ),
            (
                ManageCmd::SetListed {
                    room_id: room_id(),
                    listed: true,
                },
                30,
                "the public directory was changed",
            ),
            (
                ManageCmd::SetHistoryVisibility {
                    room_id: room_id(),
                    visibility: RoomHistory::Joined,
                },
                30,
                "history visibility was changed",
            ),
            (
                ManageCmd::RemoveRoomAvatar { room_id: room_id() },
                30,
                "the room picture was removed",
            ),
            (
                ManageCmd::SetRoomAvatar {
                    room_id: room_id(),
                    source: picture,
                    metadata: crate::picture_metadata::Metadata::Keep,
                },
                60,
                "the room picture was changed",
            ),
            (
                ManageCmd::SetAddresses {
                    room_id: room_id(),
                    canonical: some("#rats:localhost"),
                    alt_aliases: Vec::new(),
                },
                30,
                "the addresses were changed",
            ),
            (
                ManageCmd::CreateLocalAlias {
                    room_id: room_id(),
                    alias: "#rats:localhost".into(),
                },
                30,
                "the local address was created",
            ),
            (
                ManageCmd::DeleteLocalAlias {
                    room_id: room_id(),
                    alias: "#rats:localhost".into(),
                },
                30,
                "the local address was deleted",
            ),
            (
                ManageCmd::SetOwnName {
                    room_id: room_id(),
                    name: some("Al"),
                },
                60,
                "your name in this room was changed",
            ),
            (
                ManageCmd::SetFavourite {
                    room_id: room_id(),
                    on: true,
                },
                60,
                "the favourites were changed",
            ),
            (
                ManageCmd::SetLowPriority {
                    room_id: room_id(),
                    on: true,
                },
                60,
                "low priority was changed",
            ),
            (
                ManageCmd::SetNotify {
                    room_id: room_id(),
                    level: NotifyLevel::Mute,
                },
                60,
                "the notifications of this room were changed",
            ),
            (
                ManageCmd::SetJoinRule {
                    room_id: room_id(),
                    rule: RoomJoinRule::Public,
                    add: Vec::new(),
                    remove: Vec::new(),
                },
                60,
                "who can join was changed",
            ),
            (
                ManageCmd::EnableEncryption { room_id: room_id() },
                60,
                "encryption was enabled",
            ),
            (
                ManageCmd::SetDirect {
                    room_id: room_id(),
                    direct: true,
                },
                30,
                "the direct-chat setting was changed",
            ),
            (
                ManageCmd::EditSpace {
                    request: 1,
                    space_id: SPACE.into(),
                    child_id: ROOM.into(),
                    edit: SpaceEdit::Remove,
                },
                60,
                "the space was changed",
            ),
            (
                ManageCmd::Leave { room_id: room_id() },
                60,
                "you left the room",
            ),
            (
                ManageCmd::Knock {
                    request: 2,
                    target: NEW.into(),
                    via: Vec::new(),
                    reason: None,
                },
                20,
                "the request to join went out",
            ),
            (
                ManageCmd::Join {
                    request: 3,
                    target: NEW.into(),
                    via: Vec::new(),
                },
                180,
                "you joined the room",
            ),
            (
                ManageCmd::FollowTombstone {
                    request: 4,
                    room_id: OLD.into(),
                },
                180,
                "you joined the replacement room",
            ),
            (
                ManageCmd::DirectChat {
                    request: 5,
                    user_id: "@erin:localhost".into(),
                    create: true,
                },
                180,
                "the chat was started",
            ),
            (
                ManageCmd::Create {
                    request: 6,
                    name: "Rats".into(),
                    topic: None,
                    alias: None,
                    encrypted: false,
                },
                180,
                "the room was created",
            ),
            (
                ManageCmd::CreateSpace {
                    request: 7,
                    name: "Rats".into(),
                    topic: None,
                    alias: None,
                },
                180,
                "the space was created",
            ),
            (
                ManageCmd::Upgrade {
                    request: 8,
                    room_id: room_id(),
                },
                120,
                "the room was upgraded",
            ),
        ];
        for (command, seconds, done) in commands {
            let name = command.name();
            let (event, took) =
                unanswered(&server, &mut manager, &mut received, command, changes).await;
            assert_eq!(
                told(event),
                format!("It is not known whether {done}: {}", requests::TOO_SLOW),
                "{name}"
            );
            let limit = Duration::from_secs(seconds);
            // It ends with its own limit, some of which went by before the request; or with the
            // SDK's, where that comes first. (Pictures, upgrades and notifications have one of
            // their own there.)
            assert!(
                took <= limit + Duration::from_secs(2)
                    && took + Duration::from_secs(5) > patience.unwrap_or(limit).min(limit),
                "{name} took {took:?}"
            );
        }
        // Nothing of all that was done here either: the room is still there.
        let room = client.get_room(room_id!("!room:localhost")).unwrap();
        assert_eq!(room.state(), RoomState::Joined);
        assert!(!left.gone(&room));
    }

    /// Natively the SDK gives up a request after thirty seconds itself, and a room is asked
    /// for once only: the server may have made it by then.
    #[tokio::test]
    async fn a_room_whose_making_the_sdk_gave_up_is_told_as_not_known() {
        use crate::matrix::spaces::fake;

        let creates = |request: &fake::Request| request.path.ends_with("/createRoom");
        let server = fake::Server::answering(
            serde_json::json!({}),
            Box::new(move |request| creates(request).then_some(fake::Reply::Never)),
        )
        .await;
        let client = fake::client(&server).await;
        let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
        let command = ManageCmd::Create {
            request: 1,
            name: "Rats".into(),
            topic: None,
            alias: None,
            encrypted: false,
        };
        let (event, took) =
            unanswered(&server, &mut manager, &mut received, command, creates).await;
        assert!(took < Duration::from_secs(40), "{took:?}");
        assert_eq!(
            told(event),
            "It is not known whether the room was created: the server did not answer in time"
        );
    }

    /// Leaving is done when the server let go of the user; that it forgets the room is asked
    /// for after that, once, and changes nothing about it.
    #[tokio::test]
    async fn a_room_that_was_left_counts_as_left_although_nobody_answers_about_forgetting_it() {
        use crate::matrix::spaces::fake;

        let forgets = |request: &fake::Request| request.path.ends_with("/forget");
        for (was, room, patience) in [
            ("join", fake::joined(false, vec![]), None),
            ("invite", fake::invited(false), None),
            ("invite", fake::invited(false), Some(30)),
            ("knock", fake::knocked(false), None),
        ] {
            let rooms = serde_json::json!({ was: { "!room:localhost": room } });
            let server = fake::Server::answering(
                rooms,
                Box::new(move |request| forgets(request).then_some(fake::Reply::Never)),
            )
            .await;
            let patience = patience.map(Duration::from_secs);
            let (client, inside) = fake::own_client(&server, patience).await;
            let left = LeftRooms::default();
            let (manager, mut received) = commands(&client, &left).await;
            let mut manager = manager.with_crypto(inside);
            let room = client.get_room(room_id!("!room:localhost")).unwrap();
            let command = ManageCmd::Leave {
                room_id: "!room:localhost".into(),
            };
            let (event, took) =
                unanswered(&server, &mut manager, &mut received, command, forgets).await;
            assert!(
                matches!(&event, ManageEvent::Left { result: Ok(()), .. }),
                "{was}: {event:?}"
            );
            assert!(took < Duration::from_secs(32), "{was}: {took:?}");
            assert!(left.gone(&room));
            let asked = server.requests();
            let asked = asked.iter().filter(|r| forgets(r)).count();
            assert_eq!(asked, 1, "{was}, {patience:?}");
        }
    }

    /// The sync tells of a room that was left also where nobody answers that it was. A server
    /// that refuses something else is believed.
    #[tokio::test]
    async fn a_room_that_the_sync_shows_as_left_was_left_although_leaving_got_no_answer() {
        use crate::matrix::spaces::fake;

        const ROOM: &str = "!room:localhost";
        let leaves = |request: &fake::Request| request.path.ends_with("/leave");
        for (was, room, told_by_sync) in [
            ("invite", fake::invited(false), true),
            ("join", fake::joined(false, vec![]), true),
            ("join", fake::joined(false, vec![]), false),
        ] {
            let syncs = std::sync::atomic::AtomicUsize::new(0);
            let server = fake::Server::answering(
                serde_json::json!({ was: { ROOM: room } }),
                Box::new(move |request| {
                    if leaves(request) {
                        return Some(fake::Reply::Never);
                    }
                    let nth = || syncs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    (told_by_sync && request.path.ends_with("/sync") && nth() > 0).then(|| {
                        let gone = serde_json::json!({
                            "next_batch": "s2",
                            "rooms": { "leave": { ROOM: {} } },
                        });
                        fake::Reply::Json(gone.to_string())
                    })
                }),
            )
            .await;
            let client = fake::impatient_client(&server, Duration::from_secs(30)).await;
            let left = LeftRooms::default();
            let (mut manager, mut received) = commands(&client, &left).await;
            let room = client.get_room(room_id!("!room:localhost")).unwrap();
            manager.handle(ManageCmd::Leave {
                room_id: ROOM.into(),
            });
            let asked = async {
                while !server.requests().iter().any(leaves) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::time::timeout(Duration::from_secs(20), asked)
                .await
                .expect("it was not left");
            client
                .sync_once(matrix_sdk::config::SyncSettings::default())
                .await
                .unwrap();
            tokio::time::pause();
            let result = loop {
                if let MatrixEvent::Manage(ManageEvent::Left { result, .. }) =
                    received.recv().await.expect("events closed")
                {
                    break result;
                }
            };
            tokio::time::resume();
            let unsure = "It is not known whether you left the room: the server did not answer \
                          in time";
            let says = if told_by_sync {
                Ok(())
            } else {
                Err(unsure.to_owned())
            };
            assert_eq!(result, says, "{was}");
            assert_eq!(left.gone(&room), told_by_sync, "{was}");
            let asked = server.requests();
            let forgotten = asked.iter().filter(|r| r.path.ends_with("/forget"));
            assert_eq!(forgotten.count(), usize::from(told_by_sync), "{was}");
        }
    }

    /// An error that does not say why it came is a missing answer only where the SDK gives a
    /// request up, and then: in the browser it waits, and a refusal may come late.
    #[tokio::test(start_paused = true)]
    async fn a_late_refusal_is_a_refusal_where_the_sdk_waits_for_ever() {
        for (after, gives_up, timed_out) in [
            (Duration::from_millis(29_500), Some(STEP), true),
            (Duration::from_secs(5), Some(STEP), false),
            (Duration::from_millis(29_500), None, false),
            (Duration::from_secs(50), None, false),
        ] {
            let refused = async {
                tokio::time::sleep(after).await;
                "refused"
            };
            assert_eq!(
                noting_time(refused, gives_up).await,
                ("refused", timed_out),
                "{after:?}, {gives_up:?}"
            );
        }
    }

    /// The SDK tries three times to change the notifications, and says no more in the end than
    /// that it did not work.
    #[tokio::test]
    async fn notifications_that_were_refused_only_after_a_try_without_an_answer_are_not_known() {
        use crate::matrix::spaces::fake;

        let changes = |request: &fake::Request| {
            request.method == "PUT" && request.path.contains("/pushrules/")
        };
        for (silent_at_first, says) in [
            (
                true,
                "It is not known whether the notifications of this room were changed: the server \
                 did not answer in time",
            ),
            (
                false,
                "Could not change the notifications: the server did not take the change; try \
                 again in a moment",
            ),
        ] {
            let tries = std::sync::atomic::AtomicUsize::new(0);
            let server = fake::Server::answering(
                serde_json::json!({ "join": { "!room:localhost": fake::joined(false, vec![]) } }),
                Box::new(move |request| {
                    changes(request).then(|| {
                        let nth = tries.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        if nth == 0 && silent_at_first {
                            fake::Reply::Never
                        } else {
                            fake::Reply::Status(403, r#"{"errcode":"M_FORBIDDEN"}"#.into())
                        }
                    })
                }),
            )
            .await;
            let patience = Duration::from_millis(29_500);
            let client = fake::impatient_client(&server, patience).await;
            let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
            let command = ManageCmd::SetNotify {
                room_id: "!room:localhost".into(),
                level: NotifyLevel::Mute,
            };
            let event = if silent_at_first {
                unanswered(&server, &mut manager, &mut received, command, changes)
                    .await
                    .0
            } else {
                manager.handle(command);
                loop {
                    if let MatrixEvent::Manage(event) = received.recv().await.unwrap()
                        && is_answer(&event)
                    {
                        break event;
                    }
                }
            };
            assert_eq!(told(event), says);
        }
    }

    /// Whether a room is encrypted already is asked first, with a limit of its own. Nothing is
    /// sent as long as nobody says so.
    #[tokio::test]
    async fn encryption_is_not_turned_on_while_nobody_says_whether_it_is_on_already() {
        use crate::matrix::spaces::fake;

        const ROOM: &str = "!room:localhost";
        let asks = |request: &fake::Request| {
            request.method == "GET" && request.path.contains("/state/m.room.encryption")
        };
        for silent in [true, false] {
            let server = fake::Server::answering(
                serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
                Box::new(move |request| {
                    let unknown = || {
                        let no = r#"{"errcode":"M_NOT_FOUND","error":"No."}"#;
                        fake::Reply::Status(404, no.to_owned())
                    };
                    asks(request).then(|| {
                        if silent {
                            fake::Reply::Never
                        } else {
                            unknown()
                        }
                    })
                }),
            )
            .await;
            let client = fake::waiting_client(&server).await;
            let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
            let command = ManageCmd::EnableEncryption {
                room_id: ROOM.into(),
            };
            if silent {
                let (event, took) =
                    unanswered(&server, &mut manager, &mut received, command, asks).await;
                assert_eq!(
                    told(event),
                    "Could not enable encryption: the server does not say whether it is on already."
                );
                assert!(took < Duration::from_secs(6), "{took:?}");
                assert!(server.sent_state(ROOM).is_empty());
            } else {
                manager.handle(command);
                let sent = async {
                    while server.sent_state(ROOM).is_empty() {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                };
                tokio::time::timeout(Duration::from_secs(20), sent)
                    .await
                    .expect("it was not turned on");
                assert_eq!(server.sent_state(ROOM)[0].0, "m.room.encryption");
            }
        }
    }

    /// The other half of a room's link to its space is a courtesy, and the space has the room
    /// without it.
    #[tokio::test]
    async fn a_room_is_in_the_space_although_nobody_answers_about_its_link_back() {
        use crate::matrix::spaces::fake;

        let links = |request: &fake::Request| request.path.contains("/state/m.space.parent/");
        let server = fake::Server::answering(
            serde_json::json!({ "join": {
                "!space:localhost": fake::joined(true, vec![]),
                "!room:localhost": fake::joined(false, vec![]),
            } }),
            Box::new(move |request| links(request).then_some(fake::Reply::Never)),
        )
        .await;
        let client = fake::waiting_client(&server).await;
        let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
        let command = ManageCmd::EditSpace {
            request: 1,
            space_id: "!space:localhost".into(),
            child_id: "!room:localhost".into(),
            edit: SpaceEdit::Add,
        };
        let (event, took) = unanswered(&server, &mut manager, &mut received, command, links).await;
        assert!(
            matches!(&event, ManageEvent::SpaceEdited { result: Ok(()), .. }),
            "{event:?}"
        );
        assert!(took < Duration::from_secs(32), "{took:?}");
    }

    /// Nor does the link take the change of the space beyond its time, however long that one
    /// took by itself.
    #[tokio::test]
    async fn a_room_put_into_a_space_late_is_told_as_put_there_although_its_link_gets_no_answer() {
        use crate::matrix::spaces::fake;

        let held = Arc::new(tokio::sync::Semaphore::new(0));
        let permits = held.clone();
        let changes = |request: &fake::Request| request.path.contains("/state/m.space.child/");
        let links = |request: &fake::Request| request.path.contains("/state/m.space.parent/");
        let server = fake::Server::answering(
            serde_json::json!({ "join": {
                "!space:localhost": fake::joined(true, vec![]),
                "!room:localhost": fake::joined(false, vec![]),
            } }),
            Box::new(move |request| {
                if links(request) {
                    return Some(fake::Reply::Never);
                }
                let sent = || r#"{"event_id":"$sent"}"#.to_owned();
                changes(request).then(|| fake::Reply::Held(permits.clone(), sent()))
            }),
        )
        .await;
        let client = fake::waiting_client(&server).await;
        let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
        manager.handle(ManageCmd::EditSpace {
            request: 1,
            space_id: "!space:localhost".into(),
            child_id: "!room:localhost".into(),
            edit: SpaceEdit::Add,
        });
        let until = async |asked: &dyn Fn(&fake::Request) -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            while !server.requests().iter().any(asked) {
                assert!(std::time::Instant::now() < deadline, "it does not ask");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        until(&changes).await;
        // The answer takes its time, and comes.
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(40)).await;
        tokio::time::resume();
        held.add_permits(1);
        until(&links).await;
        tokio::time::pause();
        let event = loop {
            if let MatrixEvent::Manage(event) = received.recv().await.expect("events closed")
                && is_answer(&event)
            {
                break event;
            }
        };
        assert!(
            matches!(&event, ManageEvent::SpaceEdited { result: Ok(()), .. }),
            "{event:?}"
        );
    }

    /// A room just joined does not say yet whether it is encrypted. The server is asked, and
    /// the window does not wait for ever for what it says.
    #[tokio::test]
    async fn the_details_of_a_room_come_although_nobody_says_whether_it_is_encrypted() {
        use crate::matrix::spaces::fake;

        let asks = |request: &fake::Request| request.path.contains("/state/m.room.encryption");
        let server = fake::Server::answering(
            serde_json::json!({ "join": { "!room:localhost": fake::joined(false, vec![
                fake::state("m.room.name", "", serde_json::json!({ "name": "Rats" })),
            ]) } }),
            Box::new(move |request| asks(request).then_some(fake::Reply::Never)),
        )
        .await;
        let client = fake::waiting_client(&server).await;
        let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
        let command = ManageCmd::Info {
            room_id: "!room:localhost".into(),
        };
        let answer = unanswered(&server, &mut manager, &mut received, command, asks);
        let (event, took) = tokio::time::timeout(Duration::from_secs(600), answer)
            .await
            .expect("the window waits for ever");
        let ManageEvent::Info {
            result: Ok(details),
            ..
        } = event
        else {
            panic!("expected the details, got {event:?}");
        };
        assert_eq!(details.name, "Rats");
        assert_eq!(details.encrypted, None, "nobody said so");
        assert!(took < Duration::from_secs(15), "{took:?}");
    }

    /// The version an upgrade asks the server for is asked within a budget of its own:
    /// it was asked with none, and a server that did not answer held the upgrade (in
    /// the browser for ever).
    #[tokio::test]
    async fn an_upgrade_gives_up_on_a_server_that_does_not_say_which_version() {
        use crate::matrix::spaces::fake;

        let server = fake::Server::answering(
            serde_json::json!({}),
            Box::new(|request| {
                request
                    .path
                    .ends_with("/capabilities")
                    .then_some(fake::Reply::Never)
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let asked = tokio::time::timeout(
            Duration::from_secs(5),
            suggested_version(&client, Duration::from_millis(300)),
        )
        .await
        .expect("the upgrade waited on");
        assert_eq!(
            asked,
            Err("Could not upgrade the room: the server did not answer in time".to_owned())
        );
    }

    /// The room list's notification levels come from what the store has. A room whose
    /// encryption the sync has not told (`Unknown`) would have the server asked about it
    /// by `latest_encryption_state`: in the session's loop, for every such room, every
    /// time the list is made.
    #[tokio::test]
    async fn the_room_list_asks_the_server_nothing_for_a_notification_level() {
        let room = room_id!("!quiet:localhost");
        let server = Server {
            joined: vec![room.as_str()],
            ..Server::default()
        };
        let seen = server.seen.clone();
        let client = server.client().await;
        let settings = client.notification_settings().await;
        let room = client.get_room(room).unwrap();
        assert!(matches!(
            room.encryption_state(),
            matrix_sdk::EncryptionState::Unknown
        ));
        seen.lock().unwrap().clear();
        let level = notification_mode(&settings, &room).await;
        assert!(level.is_some());
        let asked = seen.lock().unwrap().clone();
        assert!(
            !asked.iter().any(|path| path.contains("m.room.encryption")),
            "{asked:?}"
        );
    }

    #[tokio::test]
    async fn muting_a_room_has_the_room_list_made_again_at_once() {
        let room = room_id!("!loud:localhost");
        let client = Server {
            joined: vec![room.as_str()],
            ..Server::default()
        }
        .client()
        .await;
        let settings = client.notification_settings().await;
        let space_service = Arc::new(SpaceService::new(client.clone()).await);
        let relist = Arc::new(Notify::new());
        let (events, mut received) = crate::matrix::matrix_event_channel();
        let mut manager = Manager::new(
            client.clone(),
            events,
            crate::matrix::people::OwnRoomNames::default(),
            Arc::new(Notify::new()),
            Arc::new(watch::Sender::new(0)),
            LeftRooms::default(),
            settings.clone(),
            relist.clone(),
            space_service,
        );
        manager.handle(ManageCmd::SetNotify {
            room_id: room.to_string(),
            level: NotifyLevel::Mute,
        });
        match tokio::time::timeout(Duration::from_secs(10), received.recv()).await {
            Ok(Some(MatrixEvent::Manage(ManageEvent::Done { result, .. }))) => {
                assert_eq!(result, Ok(()));
            }
            other => panic!("expected the change to be done, got {other:?}"),
        }
        tokio::time::timeout(Duration::from_secs(1), relist.notified())
            .await
            .expect("the room list is made again");
        // And made again, it shows the room muted.
        let room = client.get_room(room).unwrap();
        assert_eq!(
            notification_mode(&settings, &room).await,
            Some(RoomNotificationMode::Mute)
        );
    }

    #[tokio::test]
    async fn a_chat_left_here_is_not_taken_for_the_chat_with_that_person() {
        let chat = room_id!("!chat:localhost");
        let client = Server {
            joined: vec![chat.as_str()],
            direct: vec![chat.as_str()],
            ..Server::default()
        }
        .client()
        .await;
        let (left, door) = (LeftRooms::default(), Door::default());
        assert_eq!(
            direct_chat(&client, &left, &door, &DirectChats::default(), BOB, false).await,
            Ok(Some(chat.to_string()))
        );
        // Left, and looking joined still: there is no chat with Bob (and one would be
        // made, were it asked for).
        left.mark(chat);
        assert_eq!(
            direct_chat(&client, &left, &door, &DirectChats::default(), BOB, false).await,
            Ok(None)
        );
    }

    /// The server tells of a new chat before the other person is invited, and the members
    /// fetched in that moment are taken for all: what is said there is for Bob too.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_first_message_in_a_new_chat_can_be_read_there() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        use crate::matrix::invite::tests as inviting;
        use crate::matrix::spaces::fake::Reply;

        let made = Arc::new(AtomicBool::new(false));
        let bob = inviting::keys_of(BOB, "BOBDEVICE").await;
        let (server, client, room) = inviting::alice_in(vec![inviting::encryption()], Some(bob), {
            let made = made.clone();
            move |request| {
                if request.path.ends_with("/createRoom") {
                    made.store(true, Ordering::SeqCst);
                    let room = serde_json::json!({ "room_id": inviting::ROOM });
                    return Some(Reply::Json(room.to_string()));
                }
                (inviting::is_members(request) && made.load(Ordering::SeqCst)).then(|| {
                    let people = [("@alice:localhost", "join"), (BOB, "invite")];
                    Reply::Json(inviting::member_list(&people).to_string())
                })
            }
        })
        .await;
        // The room is there already, with Alice alone in it.
        room.sync_members().await.unwrap();
        assert!(room.are_members_synced());
        let (left, door) = (LeftRooms::default(), Door::default());
        assert_eq!(
            direct_chat(&client, &left, &door, &DirectChats::default(), BOB, true).await,
            Ok(Some(inviting::ROOM.to_owned()))
        );
        inviting::say(&room, "hello Bob").await;
        assert_eq!(inviting::count(&server, inviting::is_to_device), 1);
    }

    /// Accepting is one click. It stops only where there is something to say about the
    /// person, and the popup's question gets the same answer.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_join_request_is_accepted_with_the_past_unless_the_identity_changed() {
        use crate::matrix::invite::tests as inviting;
        use crate::matrix::spaces::fake;

        for changed in [false, true] {
            let bobs = inviting::Bobs::new(2).await;
            let answering = bobs.clone();
            let (server, client, room) =
                inviting::alice_in(vec![inviting::encryption()], None, move |request| {
                    answering.answer(request)
                })
                .await;
            let encryption = client.encryption();
            encryption.bootstrap_cross_signing(None).await.unwrap();
            inviting::say(&room, "before").await;
            inviting::meet_bob(&client).await;
            if changed {
                bobs.now_has(1);
            }
            let settings = client.notification_settings().await;
            let space_service = Arc::new(SpaceService::new(client.clone()).await);
            let (events, mut received) = crate::matrix::matrix_event_channel();
            let mut manager = Manager::new(
                client.clone(),
                events,
                crate::matrix::people::OwnRoomNames::default(),
                Arc::new(Notify::new()),
                Arc::new(watch::Sender::new(0)),
                LeftRooms::default(),
                settings.clone(),
                Arc::new(Notify::new()),
                space_service,
            );
            manager.handle(ManageCmd::CheckPerson {
                request: 7,
                room_id: inviting::ROOM.into(),
                user_id: inviting::BOB.into(),
            });
            let doubt = match next_manage(&mut received).await {
                ManageEvent::PersonChecked { request: 7, doubt } => doubt,
                other => panic!("expected the answer, got {other:?}"),
            };
            assert_eq!(matches!(doubt, Some(Doubt::Changed(_))), changed);
            manager.handle(ManageCmd::AcceptKnock {
                request: 8,
                room_id: inviting::ROOM.into(),
                user_id: inviting::BOB.into(),
                share: true,
                despite: None,
            });
            let result = match next_manage(&mut received).await {
                ManageEvent::Invited {
                    request: 8,
                    change: Change::AcceptKnock,
                    result,
                    ..
                } => result,
                other => panic!("expected the acceptance, got {other:?}"),
            };
            let sent = inviting::count(&server, inviting::is_to_device);
            if changed {
                assert_eq!(result.unwrap_err().doubt, doubt);
                assert_eq!(sent, 0);
            } else {
                assert_eq!(result, Ok(PastShared::Given));
                assert_eq!(sent, 1);
            }
            // And the room's details say beforehand that the past goes along.
            let details = head(&room, &Door::default(), &settings, None, None, &[]).await;
            assert!(details.newcomers_read_past);
            manager.stop();
        }
        // Not where the room shows newcomers only what comes after them.
        for (shown, reads) in [("joined", false), ("invited", false), ("shared", true)] {
            let history = serde_json::json!({ "history_visibility": shown });
            let state = vec![fake::state("m.room.history_visibility", "", history)];
            let (_server, client, room) = inviting::alice_in(state, None, |_| None).await;
            let settings = client.notification_settings().await;
            let details = head(&room, &Door::default(), &settings, None, None, &[]).await;
            assert_eq!(details.newcomers_read_past, reads, "{shown}");
        }
    }

    #[tokio::test]
    async fn an_invitation_to_a_chat_left_before_is_the_chat_with_that_person() {
        let chat = room_id!("!asked:localhost");
        let client = Server {
            invited: vec![chat.as_str()],
            ..Server::default()
        }
        .client()
        .await;
        let (left, door) = (LeftRooms::default(), Door::default());
        left.mark(chat);
        assert_eq!(
            direct_chat(&client, &left, &door, &DirectChats::default(), BOB, false).await,
            Ok(Some(chat.to_string()))
        );
    }

    #[tokio::test]
    async fn the_info_of_an_invitation_to_a_room_left_before_can_be_looked_at() {
        let (gone, asked) = (room_id!("!gone:localhost"), room_id!("!asked:localhost"));
        let client = Server {
            joined: vec![gone.as_str()],
            invited: vec![asked.as_str()],
            ..Server::default()
        }
        .client()
        .await;
        let settings = client.notification_settings().await;
        let space_service = Arc::new(SpaceService::new(client.clone()).await);
        let left = LeftRooms::default();
        left.mark(gone);
        left.mark(asked);
        let (events, mut received) = crate::matrix::matrix_event_channel();
        let mut manager = Manager::new(
            client,
            events,
            crate::matrix::people::OwnRoomNames::default(),
            Arc::new(Notify::new()),
            Arc::new(watch::Sender::new(0)),
            left,
            settings,
            Arc::new(Notify::new()),
            space_service,
        );
        let mut info = async |room: &RoomId| {
            manager.handle(ManageCmd::Info {
                room_id: room.to_string(),
            });
            match next_manage(&mut received).await {
                ManageEvent::Info { room_id, result } if room_id == room.as_str() => result,
                other => panic!("expected the info, got {other:?}"),
            }
        };
        // Left here, and looking joined still: there is nothing to show.
        assert_eq!(
            info(gone).await.err().as_deref(),
            Some("You are not in this room any more.")
        );
        // Invited since: that is news, and shown.
        assert!(info(asked).await.is_ok());
        manager.stop();
    }

    /// Whoever made a room may do everything in it by the defaults. Until its power levels are
    /// here that is not taken for what holds: neither by the menu and the commands, nor in
    /// what the two windows about a person are told.
    #[tokio::test]
    async fn what_may_be_done_is_not_known_before_the_power_levels_are_here() {
        use crate::matrix::spaces::fake;

        let bob = || {
            let content = serde_json::json!({ "membership": "join" });
            fake::state("m.room.member", "@bob:localhost", content)
        };
        let content = serde_json::json!({ "users": { fake::ME: 100 } });
        let levels = fake::state("m.room.power_levels", "", content);
        let server = fake::Server::answering(
            serde_json::json!({ "join": {
                "!new:localhost": fake::joined(false, vec![bob()]),
                "!known:localhost": fake::joined(false, vec![bob(), levels]),
            } }),
            Box::new(|request| {
                let body = r#"{"errcode":"M_UNKNOWN","error":"broken"}"#;
                let state = request.path.contains("/state/");
                state.then(|| fake::Reply::Status(400, body.to_owned()))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
        for (id, known) in [("!new:localhost", false), ("!known:localhost", true)] {
            let room = client.get_room(&RoomId::parse(id).unwrap()).unwrap();
            let power = power_for_room(&room).await;
            assert_eq!(power.levels_known, known, "{id}");
            let own = client.user_id().map(|own| own.as_str());
            assert_eq!(power.can_kick_user(own, "@bob:localhost"), known, "{id}");

            let profile =
                crate::matrix::people::tests::profile_in(&client, "@bob:localhost", id).await;
            assert_eq!(profile.permissions_pending, !known, "{id}");
            let member = profile.room_member.member().expect("a member");
            assert_eq!(member.removable && member.role_editable, known, "{id}");
            assert_eq!(member.removable || member.bannable, known, "{id}");

            manager.handle(ManageCmd::Info { room_id: id.into() });
            let details = loop {
                match next_manage(&mut received).await {
                    ManageEvent::Info { room_id, result } if room_id == id => {
                        break result.unwrap();
                    }
                    _ => {}
                }
            };
            assert_eq!(details.permissions_pending, !known, "{id}");
        }
        manager.stop();
    }

    const CHAT: &str = "!chat:localhost";

    /// Gives `changes` of whether [`CHAT`] is a direct chat to the worker, all at once, and
    /// says what came of each. Bob and Carol are in it, and Dave is invited.
    async fn marked_direct(
        synced: Option<serde_json::Value>,
        now: crate::matrix::spaces::fake::Reply,
        changes: &[bool],
    ) -> (Vec<serde_json::Value>, Vec<Result<(), String>>) {
        use crate::matrix::own_lists::testing::Account;
        use crate::matrix::spaces::fake;

        let member = |user: &str, membership: &str| {
            let content = serde_json::json!({ "membership": membership });
            fake::state("m.room.member", user, content)
        };
        let more = vec![
            member("@bob:localhost", "join"),
            member("@carol:localhost", "join"),
            member("@dave:localhost", "invite"),
            member("@erin:localhost", "leave"),
        ];
        let rooms = serde_json::json!({ "join": { CHAT: fake::joined(false, more) } });
        let account = Account::new("m.direct", rooms, synced, now).await;
        let client = fake::client(&account.server).await;
        let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
        for &direct in changes {
            manager.handle(ManageCmd::SetDirect {
                room_id: CHAT.to_owned(),
                direct,
            });
        }
        let mut told = Vec::new();
        while told.len() < changes.len() {
            if let ManageEvent::Done { result, .. } = next_manage(&mut received).await {
                told.push(result);
            }
        }
        manager.stop();
        (account.sent(), told)
    }

    /// Another device has made a chat since the last sync, or no sync has brought the list yet,
    /// as just after a login: what is on it stays.
    #[tokio::test]
    async fn marking_a_direct_chat_keeps_the_others() {
        use crate::matrix::spaces::fake::Reply;

        let now = serde_json::json!({
            "@bob:localhost": ["!old:localhost"], "@frank:localhost": ["!frank:localhost"],
        });
        let behind = serde_json::json!({ "@bob:localhost": ["!old:localhost"] });
        for synced in [None, Some(behind)] {
            let list = Reply::Json(now.to_string());
            let (sent, told) = marked_direct(synced.clone(), list, &[true]).await;
            assert_eq!(told, [Ok(())]);
            let expected = serde_json::json!({
                "@bob:localhost": ["!old:localhost", CHAT],
                "@carol:localhost": [CHAT],
                "@dave:localhost": [CHAT],
                "@frank:localhost": ["!frank:localhost"],
            });
            assert_eq!(sent, [expected], "after a sync with {synced:?}");
        }
        // And the other way round.
        let mut marked = now.clone();
        marked["@bob:localhost"] = serde_json::json!(["!old:localhost", CHAT]);
        marked["@erin:localhost"] = serde_json::json!([CHAT]);
        let list = Reply::Json(marked.to_string());
        let behind = serde_json::json!({ "@erin:localhost": [CHAT] });
        let (sent, told) = marked_direct(Some(behind), list, &[false]).await;
        assert_eq!(told, [Ok(())]);
        assert_eq!(sent, [now]);
    }

    #[tokio::test]
    async fn the_list_of_direct_chats_is_left_alone_if_it_cannot_be_read() {
        for (answer, why) in crate::matrix::own_lists::testing::no_list() {
            let (sent, told) = marked_direct(None, answer, &[true]).await;
            let [Err(said)] = &*told else {
                panic!("{why}: {told:?}");
            };
            assert!(
                said.starts_with("Could not update the direct-chat setting: ")
                    && said.contains(why),
                "{said}"
            );
            assert_eq!(sent, Vec::<serde_json::Value>::new(), "{why}");
        }
    }

    /// A direct chat is one with somebody: with nobody else there is nothing to put on the list.
    #[tokio::test]
    async fn a_room_with_nobody_else_in_it_cannot_be_marked_as_a_direct_chat() {
        use crate::matrix::own_lists::testing::{Account, none_there};
        use crate::matrix::spaces::fake;

        let left = serde_json::json!({ "membership": "leave" });
        let left = fake::state("m.room.member", "@bob:localhost", left);
        let alone = fake::joined(false, vec![left]);
        let rooms = serde_json::json!({ "join": { CHAT: alone } });
        let account = Account::new("m.direct", rooms, None, none_there()).await;
        let client = fake::client(&account.server).await;
        let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
        manager.handle(ManageCmd::SetDirect {
            room_id: CHAT.to_owned(),
            direct: true,
        });
        let event = next_manage(&mut received).await;
        let ManageEvent::Done { result, .. } = event else {
            panic!("no answer to the change");
        };
        assert_eq!(result, Err(ALONE.to_owned()));
        assert_eq!(account.sent(), Vec::<serde_json::Value>::new());
        manager.stop();
    }

    /// Bob was invited a moment ago, and Carol went, but no sync has told of it: the store's list
    /// counts as whole, and has neither. If the server does not say who is in the room, or sends
    /// what is no list, that of the store has to do.
    #[tokio::test]
    async fn a_chat_is_a_direct_one_with_whoever_is_in_it_by_the_server() {
        use std::sync::{Arc, Mutex};

        use crate::matrix::spaces::fake::{self, Reply};

        let member = |user: &str, membership: &str| {
            let content = serde_json::json!({ "membership": membership });
            fake::state("m.room.member", user, content)
        };
        let list = |people: &[(&str, &str)]| {
            let people = people.iter().map(|(user, membership)| {
                let mut event = member(user, membership);
                event["room_id"] = CHAT.into();
                event
            });
            let chunk: Vec<_> = people.collect();
            Reply::Json(serde_json::json!({ "chunk": chunk }).to_string())
        };
        let (bob, carol) = ("@bob:localhost", "@carol:localhost");
        let before = [(fake::ME, "join"), (carol, "join")];
        let now = [(fake::ME, "join"), (carol, "leave"), (bob, "invite")];
        let broken = r#"{"errcode":"M_UNKNOWN","error":"broken"}"#.to_owned();
        for (answer, with) in [
            (list(&now), bob),
            (Reply::Status(400, broken), carol),
            (list(&[(bob, "join")]), carol),
        ] {
            let members = Arc::new(Mutex::new(list(&before)));
            let says = members.clone();
            let server = fake::Server::answering(
                serde_json::json!({ "join": { CHAT: fake::joined(false, Vec::new()) } }),
                Box::new(move |request| {
                    let asked = request.path.ends_with("/members");
                    asked.then(|| says.lock().unwrap().clone())
                }),
            )
            .await;
            let client = fake::client(&server).await;
            let room = client.get_room(CHAT.try_into().unwrap()).unwrap();
            room.sync_members().await.unwrap();
            assert!(room.are_members_synced());
            *members.lock().unwrap() = answer;

            let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
            manager.handle(ManageCmd::SetDirect {
                room_id: CHAT.to_owned(),
                direct: true,
            });
            let ManageEvent::Done { result, .. } = next_manage(&mut received).await else {
                panic!("no answer to the change");
            };
            assert_eq!(result, Ok(()));
            let requests = server.requests();
            let sent = requests.iter().filter(|request| request.method == "PUT");
            let sent: Vec<serde_json::Value> = sent
                .filter(|request| request.path.ends_with("/account_data/m.direct"))
                .map(|request| serde_json::from_str(&request.body).unwrap())
                .collect();
            assert_eq!(sent, [serde_json::json!({ with: [CHAT] })]);
            // The room's key goes on: its list did not count as missing in between.
            assert!(room.are_members_synced());
            manager.stop();
        }
    }

    /// Nothing was sent by then, so there is nothing that is not known.
    #[tokio::test]
    async fn a_direct_chat_is_not_marked_if_nobody_says_who_is_in_the_room() {
        use crate::matrix::spaces::fake;

        let members = |request: &fake::Request| request.path.ends_with("/members");
        let server = fake::Server::answering(
            serde_json::json!({ "join": { CHAT: fake::joined(false, Vec::new()) } }),
            Box::new(move |request| members(request).then_some(fake::Reply::Never)),
        )
        .await;
        let client = fake::waiting_client(&server).await;
        let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
        let command = ManageCmd::SetDirect {
            room_id: CHAT.to_owned(),
            direct: true,
        };
        let (event, took) =
            unanswered(&server, &mut manager, &mut received, command, members).await;
        assert_eq!(
            told(event),
            "Could not update the direct-chat setting: the server did not answer in time"
        );
        assert!(took < Duration::from_secs(62), "{took:?}");
        manager.stop();
    }

    /// How [`CHAT`], a direct chat with Bob, is there before it is left.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Before {
        In,
        Invited,
    }

    /// Has the worker leave [`CHAT`] on a server whose list of direct chats is `now`.
    async fn left_a_direct_chat(
        before: Before,
        now: crate::matrix::spaces::fake::Reply,
    ) -> (
        crate::matrix::own_lists::testing::Account,
        Client,
        Result<(), String>,
    ) {
        use crate::matrix::own_lists::testing::{Account, invitations};
        use crate::matrix::spaces::fake;

        let rooms = match before {
            Before::In => serde_json::json!({ "join": { CHAT: fake::joined(false, Vec::new()) } }),
            Before::Invited => invitations(&[CHAT], true),
        };
        let account = Account::new("m.direct", rooms, Some(behind()), now).await;
        let patience = Some(Duration::from_secs(1));
        let (client, inside) = fake::own_client(&account.server, patience).await;
        let room = client.get_room(CHAT.try_into().unwrap()).unwrap();
        assert_eq!(room.direct_targets_length(), 1);
        let (manager, mut received) = commands(&client, &LeftRooms::default()).await;
        let mut manager = manager.with_crypto(inside);
        manager.handle(ManageCmd::Leave {
            room_id: CHAT.to_owned(),
        });
        let told = loop {
            if let ManageEvent::Left { result, .. } = next_manage(&mut received).await {
                break result;
            }
        };
        manager.stop();
        (account, client, told)
    }

    /// The direct chats that the last sync told of.
    fn behind() -> serde_json::Value {
        serde_json::json!({ "@bob:localhost": [CHAT], "@carol:localhost": ["!carol:localhost"] })
    }

    /// Those that the server has by now: another device has made one with Dave.
    fn with_dave() -> serde_json::Value {
        let mut now = behind();
        now["@dave:localhost"] = serde_json::json!(["!dave:localhost"]);
        now
    }

    fn asked(account: &crate::matrix::own_lists::testing::Account, what: &str) -> bool {
        let mut requests = account.server.requests().into_iter();
        requests.any(|request| request.method == "POST" && request.path.ends_with(what))
    }

    #[tokio::test]
    async fn a_direct_chat_that_is_left_or_declined_goes_from_the_list_and_the_others_stay() {
        use crate::matrix::spaces::fake::Reply;

        for before in [Before::In, Before::Invited] {
            let now = Reply::Json(with_dave().to_string());
            let (account, _client, told) = left_a_direct_chat(before, now).await;
            assert_eq!(told, Ok(()), "{before:?}");
            let mut expected = with_dave();
            expected.as_object_mut().unwrap().remove("@bob:localhost");
            assert_eq!(account.sent(), [expected], "{before:?}");
            assert!(asked(&account, "/forget"), "{before:?}");
        }
    }

    #[tokio::test]
    async fn a_direct_chat_that_is_left_leaves_a_list_alone_that_cannot_be_read() {
        for before in [Before::In, Before::Invited] {
            for odd in crate::matrix::own_lists::testing::unreadable() {
                let (account, _client, told) = left_a_direct_chat(before, odd).await;
                assert_eq!(told, Ok(()), "{before:?}");
                assert!(asked(&account, "/forget"), "{before:?}");
                assert_eq!(account.sent(), Vec::<serde_json::Value>::new());
            }
        }
    }

    /// The room is left and forgotten all the same, and nobody else goes from the list for it.
    #[tokio::test]
    async fn a_direct_chat_is_left_or_declined_and_forgotten_also_without_the_list() {
        use matrix_sdk_base::store::RoomLoadSettings;

        let mut answers = crate::matrix::own_lists::testing::no_answer();
        answers.push(crate::matrix::own_lists::testing::too_long());
        for before in [Before::In, Before::Invited] {
            for answer in answers.clone() {
                let (account, client, told) = left_a_direct_chat(before, answer).await;
                assert_eq!(told, Ok(()), "{before:?}");
                assert!(asked(&account, "/leave"), "{before:?}");
                assert!(asked(&account, "/forget"), "{before:?}");
                assert_eq!(account.sent(), Vec::<serde_json::Value>::new());
                let stored = client.state_store();
                let stored = stored.get_room_infos(&RoomLoadSettings::default()).await;
                assert_eq!(stored.unwrap().len(), 0, "{before:?}: rooms in the store");
            }
        }
    }

    const LEVELS: &str = "m.room.power_levels";

    /// A server whose sync told of `synced` as the levels of `!room:localhost`, and which now
    /// has `now`, as long as nobody sends others. What it has when it is asked is a moment on
    /// its way.
    async fn with_levels(
        synced: serde_json::Value,
        now: serde_json::Value,
    ) -> crate::matrix::spaces::fake::Server {
        use crate::matrix::spaces::fake;

        let now = std::sync::Mutex::new(now.to_string());
        let levels = fake::state(LEVELS, "", synced);
        fake::Server::answering(
            serde_json::json!({ "join": {
                "!room:localhost": fake::joined(false, vec![levels]),
            } }),
            Box::new(move |request| {
                if !request.path.contains("/state/m.room.power_levels") {
                    return None;
                }
                let mut now = now.lock().unwrap();
                if request.method == "PUT" {
                    now.clone_from(&request.body);
                    return None;
                }
                Some(fake::Reply::Late(now.clone()))
            }),
        )
        .await
    }

    fn set_role(user_id: &str, level: i64) -> ManageCmd {
        ManageCmd::SetRole {
            request: 1,
            room_id: "!room:localhost".to_owned(),
            user_id: user_id.to_owned(),
            level,
        }
    }

    /// What came of a change to a role or to the permissions.
    async fn answered(received: &mut crate::matrix::MatrixEventRx) -> Result<(), String> {
        loop {
            if let ManageEvent::StepDone { result, .. } | ManageEvent::Done { result, .. } =
                next_manage(received).await
            {
                return result;
            }
        }
    }

    /// The window was opened with `shown`, and saved with `change` made in it.
    fn set_permissions(
        shown: RoomPermissions,
        change: impl FnOnce(&mut RoomPermissions),
    ) -> ManageCmd {
        let mut edit = PermissionsEdit::of(shown);
        change(&mut edit.next);
        ManageCmd::SetPermissions {
            room_id: "!room:localhost".to_owned(),
            edit,
        }
    }

    /// Somebody else has changed the levels since the last sync: that stays, and so does what
    /// this client knows nothing of.
    #[tokio::test]
    async fn a_role_is_changed_in_what_the_server_has_and_nothing_else_is() {
        use crate::matrix::spaces::fake;

        let synced = serde_json::json!({ "users": { fake::ME: 100, "@bob:localhost": 100 } });
        let now = serde_json::json!({
            "users": { fake::ME: 100, "@carol:localhost": 75, "@dave:localhost": "50" },
            "users_default": 10,
            "ban": 60,
            "events": { "m.room.name": 80 },
            "notifications": { "room": 50, "org.example.all": 90 },
            "org.example.kept": { "a": [1] },
        });
        let server = with_levels(synced, now.clone()).await;
        let client = fake::client(&server).await;
        let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;

        manager.handle(set_role("@erin:localhost", 50));
        assert_eq!(answered(&mut received).await, Ok(()));
        let mut expected = now.clone();
        expected["users"]["@erin:localhost"] = 50.into();
        let sent = server.sent_state("!room:localhost");
        assert_eq!(sent, [(LEVELS.to_owned(), String::new(), expected)]);

        // The level that everybody has needs no entry.
        manager.handle(set_role("@erin:localhost", 10));
        assert_eq!(answered(&mut received).await, Ok(()));
        let sent = server.sent_state("!room:localhost");
        assert_eq!(sent.last().unwrap().2, now);
        manager.stop();
    }

    /// Another admin has changed one of them, and somebody's role, since the window was opened.
    #[tokio::test]
    async fn only_the_permissions_that_were_changed_are_changed_in_what_the_server_has() {
        use crate::matrix::spaces::fake;

        let synced = serde_json::json!({ "users": { fake::ME: 100, "@bob:localhost": 100 } });
        let now = serde_json::json!({
            "users": { fake::ME: 100, "@carol:localhost": 75, "@dave:localhost": "50" },
            "users_default": 10,
            "ban": 75,
            "redact": 25,
            "events": { "m.room.message": 20, "m.room.name": 80 },
            "org.example.kept": { "a": [1] },
        });
        let server = with_levels(synced, now.clone()).await;
        let client = fake::client(&server).await;
        let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
        let opened = RoomPermissions::default();

        manager.handle(set_permissions(opened, |permissions| {
            permissions.invite = 50;
            // One that the other admin changed as well.
            permissions.redact = 100;
        }));
        assert_eq!(answered(&mut received).await, Ok(()));
        let mut expected = now;
        expected["invite"] = 50.into();
        expected["redact"] = 100.into();
        let sent = server.sent_state("!room:localhost");
        assert_eq!(sent, [(LEVELS.to_owned(), String::new(), expected.clone())]);

        // Nothing is left to do for one that has the value already.
        manager.handle(set_permissions(opened, |permissions| permissions.ban = 75));
        assert_eq!(answered(&mut received).await, Ok(()));
        assert_eq!(server.sent_state("!room:localhost").len(), 1);

        // The level for messages is the one that everything sent has, and no longer their own.
        manager.handle(set_permissions(opened, |permissions| {
            permissions.send_messages = 50;
        }));
        assert_eq!(answered(&mut received).await, Ok(()));
        expected["events_default"] = 50.into();
        expected["events"] = serde_json::json!({ "m.room.name": 80 });
        let sent = server.sent_state("!room:localhost");
        assert_eq!(sent.last().unwrap().2, expected);
        manager.stop();
    }

    #[tokio::test]
    async fn roles_and_permissions_changed_at_once_in_a_room_all_hold() {
        use crate::matrix::spaces::fake;

        let levels = serde_json::json!({ "users": { fake::ME: 100 } });
        let server = with_levels(levels.clone(), levels).await;
        let client = fake::client(&server).await;
        let (mut manager, mut received) = commands(&client, &LeftRooms::default()).await;
        for (who, level) in [("@bob:localhost", 50), ("@carol:localhost", 75)] {
            manager.handle(set_role(who, level));
        }
        let opened = RoomPermissions::default();
        manager.handle(set_permissions(opened, |permissions| permissions.kick = 75));
        for _ in 0..3 {
            assert_eq!(answered(&mut received).await, Ok(()));
        }
        let sent = server.sent_state("!room:localhost");
        let expected = serde_json::json!({
            fake::ME: 100, "@bob:localhost": 50, "@carol:localhost": 75,
        });
        let last = &sent.last().unwrap().2;
        assert_eq!(last["users"], expected);
        assert_eq!(last["kick"], 75);
        manager.stop();
    }

    #[tokio::test]
    async fn a_room_left_here_is_joined_for_real() {
        let room = room_id!("!again:localhost");
        let server = Server {
            joined: vec![room.as_str()],
            ..Server::default()
        };
        let seen = server.seen.clone();
        let client = server.client().await;
        let asked_to_join = || {
            seen.lock()
                .unwrap()
                .iter()
                .any(|path| path.contains("/join/"))
        };
        let left = LeftRooms::default();
        // In it: simply shown.
        assert_eq!(
            join(&client, &left, &DirectChats::default(), room.as_str(), &[]).await,
            Ok(room.to_string())
        );
        assert!(!asked_to_join());
        // Left here, though it looks joined: the server is asked.
        left.mark(room);
        assert_eq!(
            join(&client, &left, &DirectChats::default(), room.as_str(), &[]).await,
            Ok(room.to_string())
        );
        assert!(asked_to_join());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_info_of_a_room_we_are_no_longer_in_is_told_so() {
        use super::super::spaces::fake;
        let server = fake::Server::start(serde_json::json!({ "leave": {
            "!gone:localhost": fake::left(true),
        } }))
        .await;
        let client = fake::client(&server).await;
        let settings = client.notification_settings().await;
        let space_service = Arc::new(SpaceService::new(client.clone()).await);
        let (events, mut received) = crate::matrix::matrix_event_channel();
        let (_refresh, changes) = watch::channel(0u64);
        tokio::time::timeout(
            Duration::from_secs(10),
            watch(
                client,
                "!gone:localhost".into(),
                events,
                changes,
                Default::default(),
                settings,
                LeftRooms::default(),
                space_service,
                Door::default(),
            ),
        )
        .await
        .expect("the watch went on");
        assert!(matches!(
            received.try_recv(),
            Ok(MatrixEvent::Manage(ManageEvent::Gone { room_id })) if room_id == "!gone:localhost"
        ));
    }

    /// A room just joined that no sync has brought since. Joined from an invitation
    /// the sync brought, the stored list (the invitation's) and the counts disagree and
    /// the server is asked. Joined without one (the sync had not told of the invitation
    /// yet, or the room was joined by its address), the counts say that nobody is in it
    /// and no member of it is stored, which agree, yet we are in it: the server is asked
    /// too, rather than an empty room shown until a sync brings the room.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_info_of_a_room_just_joined_asks_the_server_for_its_members() {
        use super::super::spaces::fake;
        const ASKED: &str = "!asked:localhost";
        const NEW: &str = "!new:localhost";
        // What the server says of the room: Bob and us, joined.
        fn members(room: &str) -> String {
            let member = |user: &str| {
                serde_json::json!({
                    "type": "m.room.member",
                    "state_key": user,
                    "sender": user,
                    "event_id": format!("$join{}{}", room.len(), user.len()),
                    "origin_server_ts": 1,
                    "room_id": room,
                    "content": { "membership": "join" },
                })
            };
            serde_json::json!({ "chunk": [member("@bob:localhost"), member(fake::ME)] }).to_string()
        }
        let server = fake::Server::answering(
            serde_json::json!({ "invite": { ASKED: fake::invited(false) } }),
            Box::new(move |request| {
                let room = [ASKED, NEW]
                    .into_iter()
                    .find(|room| request.path.contains(room))?;
                if request.method == "POST" && request.path.contains("/join") {
                    Some(fake::Reply::Json(
                        serde_json::json!({ "room_id": room }).to_string(),
                    ))
                } else if request.path.ends_with("/members") {
                    Some(fake::Reply::Json(members(room)))
                } else {
                    None
                }
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let settings = client.notification_settings().await;
        let space_service = Arc::new(SpaceService::new(client.clone()).await);
        for room_id in [ASKED, NEW] {
            // Joined as `ManageCmd::Join` joins, and no sync since.
            assert_eq!(
                join(
                    &client,
                    &LeftRooms::default(),
                    &DirectChats::default(),
                    room_id,
                    &[]
                )
                .await,
                Ok(room_id.to_owned())
            );
            let room = client
                .get_room(<&RoomId>::try_from(room_id).unwrap())
                .unwrap();
            assert_eq!(room.state(), RoomState::Joined);
            assert_eq!(
                (room.joined_members_count(), room.invited_members_count()),
                (0, 0)
            );
            let (events, mut received) = crate::matrix::matrix_event_channel();
            let (_refresh, changes) = watch::channel(0u64);
            let watcher = tokio::spawn(watch(
                client.clone(),
                room_id.into(),
                events,
                changes,
                Default::default(),
                settings.clone(),
                LeftRooms::default(),
                space_service.clone(),
                Door::default(),
            ));
            let details = tokio::time::timeout(
                Duration::from_secs(10),
                info(&mut received, room_id, |d| {
                    !d.members_loading && d.joined == 2
                }),
            )
            .await
            .expect("the members of the room were not asked for");
            watcher.abort();
            assert_eq!((details.joined, details.invited), (2, 0));
            assert_eq!(details.members.len(), 2);
            assert!(details.members.iter().any(|m| m.own && !m.invited));
            let asked = format!("/rooms/{room_id}/members");
            assert!(
                server
                    .requests()
                    .iter()
                    .any(|request| request.path.ends_with(&asked))
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_info_of_a_room_left_here_that_looks_joined_is_told_it_is_gone() {
        use super::super::spaces::fake;
        let server = fake::Server::start(serde_json::json!({ "join": {
            "!gone:localhost": fake::joined(true, vec![]),
        } }))
        .await;
        let client = fake::client(&server).await;
        let settings = client.notification_settings().await;
        let space_service = Arc::new(SpaceService::new(client.clone()).await);
        let (events, mut received) = crate::matrix::matrix_event_channel();
        let (_refresh, changes) = watch::channel(0u64);
        let left = LeftRooms::default();
        left.mark(room_id!("!gone:localhost"));
        tokio::time::timeout(
            Duration::from_secs(10),
            watch(
                client,
                "!gone:localhost".into(),
                events,
                changes,
                Default::default(),
                settings,
                left,
                space_service,
                Door::default(),
            ),
        )
        .await
        .expect("the watch went on");
        assert!(matches!(
            received.try_recv(),
            Ok(MatrixEvent::Manage(ManageEvent::Gone { room_id })) if room_id == "!gone:localhost"
        ));
    }

    #[test]
    fn roles_come_from_power_levels() {
        assert_eq!(role(UserPowerLevel::Infinite), MemberRole::Owner);
        assert_eq!(role(UserPowerLevel::Int(100.into())), MemberRole::Admin);
        assert_eq!(role(UserPowerLevel::Int(50.into())), MemberRole::Moderator);
        assert_eq!(role(UserPowerLevel::Int(49.into())), MemberRole::User);
        assert_eq!(role(UserPowerLevel::Int((-1).into())), MemberRole::User);
        assert!(MemberRole::Owner > MemberRole::Admin && MemberRole::Admin > MemberRole::User);
    }

    #[test]
    fn debug_output_names_nobody() {
        let command = ManageCmd::Create {
            request: 0,
            name: "Secret plans".into(),
            topic: Some("the heist".into()),
            alias: None,
            encrypted: true,
        };
        let text = format!("{command:?}");
        assert!(!text.contains("Secret") && !text.contains("heist"));
        let command = ManageCmd::Invite {
            request: 7,
            room_id: "!r:example.org".into(),
            user_id: "@bob:example.org".into(),
            share: true,
            despite: None,
        };
        assert!(!format!("{command:?}").contains("bob"));
        // Not even which room; tests can still ask for that.
        assert_eq!(format!("{command:?}"), "Invite(share: true)");
        assert_eq!(command.describe(), "Invite(!r:example.org, share: true)");
        // Nor which identity somebody has: only that there was something to say about it.
        let changed = || Doubt::Changed(super::super::IdentityKey::for_test("bobs secret key"));
        let command = ManageCmd::Invite {
            request: 7,
            room_id: "!r:example.org".into(),
            user_id: "@bob:example.org".into(),
            share: true,
            despite: Some(changed()),
        };
        assert_eq!(
            format!("{command:?}"),
            "Invite(share: true, despite: Changed(IdentityKey))"
        );
        let command = ManageCmd::CheckPerson {
            request: 3,
            room_id: "!secret:example.org".into(),
            user_id: "@bob:example.org".into(),
        };
        assert_eq!(format!("{command:?}"), "CheckPerson(request 3)");
        let event = ManageEvent::PersonChecked {
            request: 3,
            doubt: Some(changed()),
        };
        assert_eq!(
            format!("{event:?}"),
            "PersonChecked(request 3, Some(Changed(IdentityKey)))"
        );
        let command = ManageCmd::PastMessages {
            request: 2,
            room_id: "!secret:example.org".into(),
        };
        assert_eq!(format!("{command:?}"), "PastMessages(request 2)");
        // Who was invited where, and what the server said, stay out as well.
        let event = ManageEvent::Invited {
            request: 7,
            room_id: "!secret:example.org".into(),
            user_id: "@bob:example.org".into(),
            change: Change::Invite,
            result: Err(InviteFailed {
                text: "Not invited. bob is secret".into(),
                look: false,
                sharing: true,
                doubt: Some(changed()),
                to_be_read: true,
            }),
        };
        assert_eq!(
            format!("{event:?}"),
            "Invited(Invite, Err(InviteFailed(sharing: true, Changed(IdentityKey))))"
        );
        let command = ManageCmd::Join {
            request: 0,
            target: "#secret:example.org".into(),
            via: Vec::new(),
        };
        assert!(!format!("{command:?}").contains("secret"));
        let command = ManageCmd::AcceptKnock {
            request: 3,
            room_id: "!r:example.org".into(),
            user_id: "@bob:example.org".into(),
            share: true,
            despite: Some(changed()),
        };
        assert_eq!(
            format!("{command:?}"),
            "AcceptKnock(share: true, despite: Changed(IdentityKey))"
        );
        let command = ManageCmd::DeclineKnock {
            request: 1,
            room_id: "!r:example.org".into(),
            user_id: "@bob:example.org".into(),
        };
        assert!(!format!("{command:?}").contains("bob"));
        let command = ManageCmd::BanKnock {
            request: 1,
            room_id: "!r:example.org".into(),
            user_id: "@bob:example.org".into(),
            reason: Some("secret reason".into()),
        };
        let text = format!("{command:?}");
        assert!(!text.contains("bob") && !text.contains("secret"));
        let req = RoomKnockRequest {
            user_id: "@bob:example.org".into(),
            name: "Secret Bob".into(),
            reason: Some("the heist".into()),
            acceptable: true,
            declinable: true,
            bannable: false,
        };
        let text = format!("{req:?}");
        assert!(!text.contains("bob") && !text.contains("Secret") && !text.contains("heist"));
        let details = RoomDetails {
            name: "Secret plans".into(),
            topic: "the heist".into(),
            knock_requests: vec![req],
            ..RoomDetails::default()
        };
        let event = ManageEvent::Info {
            room_id: "!r:example.org".into(),
            result: Ok(Box::new(details)),
        };
        let text = format!("{event:?}");
        assert!(!text.contains("Secret") && !text.contains("heist"));
        let event = ManageEvent::Opened {
            request: 1,
            result: Err("Could not join #secret:example.org".into()),
        };
        assert!(!format!("{event:?}").contains("secret"));
        // Following a tombstone and upgrading: which request, never which room.
        let command = ManageCmd::FollowTombstone {
            request: 3,
            room_id: "!secret:example.org".into(),
        };
        assert_eq!(format!("{command:?}"), "FollowTombstone(request 3)");
        assert_eq!(
            command.describe(),
            "FollowTombstone(request 3, !secret:example.org)"
        );
        let command = ManageCmd::Upgrade {
            request: 4,
            room_id: "!secret:example.org".into(),
        };
        assert_eq!(format!("{command:?}"), "Upgrade(request 4)");
        let details = RoomDetails {
            tombstoned: true,
            version: Some("secret-version".into()),
            ..RoomDetails::default()
        };
        assert!(!format!("{details:?}").contains("secret"));
    }

    pub(super) async fn next_manage(events: &mut crate::matrix::MatrixEventRx) -> ManageEvent {
        let wait = async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Manage(event) => return event,
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(60), wait)
            .await
            .expect("timed out waiting for the answer")
    }

    async fn opened(events: &mut crate::matrix::MatrixEventRx) -> Result<String, String> {
        loop {
            if let ManageEvent::Opened { result, .. } = next_manage(events).await {
                return result;
            }
        }
    }

    /// The answer to a request for a direct chat that was not to be made: the room
    /// of the chat there is, or `None`.
    async fn looked_for_chat(
        events: &mut crate::matrix::MatrixEventRx,
        wanted: u64,
    ) -> Option<String> {
        loop {
            match next_manage(events).await {
                ManageEvent::NoDirectChat { request, .. } if request == wanted => return None,
                ManageEvent::Opened { request, result } if request == wanted => {
                    return Some(result.unwrap());
                }
                _ => {}
            }
        }
    }

    async fn left(events: &mut crate::matrix::MatrixEventRx, wanted: &str) {
        loop {
            if let ManageEvent::Left {
                room_id, result, ..
            } = next_manage(events).await
                && room_id == wanted
            {
                result.unwrap();
                return;
            }
        }
    }

    async fn done(events: &mut crate::matrix::MatrixEventRx, wanted: Change) {
        loop {
            match next_manage(events).await {
                ManageEvent::Done { change, result, .. }
                | ManageEvent::StepDone { change, result, .. }
                    if change == wanted =>
                {
                    return result.unwrap();
                }
                ManageEvent::Invited { change, result, .. } if change == wanted => {
                    result.unwrap();
                    return;
                }
                _ => {}
            }
        }
    }

    /// Details of `room_id`, once they satisfy `ready`.
    async fn info(
        events: &mut crate::matrix::MatrixEventRx,
        room_id: &str,
        ready: impl Fn(&RoomDetails) -> bool,
    ) -> RoomDetails {
        loop {
            if let ManageEvent::Info {
                room_id: about,
                result,
            } = next_manage(events).await
                && about == room_id
            {
                let details = result.unwrap();
                if ready(&details) {
                    return *details;
                }
            }
        }
    }

    /// The whole life of a room against a local homeserver: create, invite bob, bob
    /// joins, he shows up with the right role, rename, favourite, notifications, a
    /// direct chat (reused the second time), joining by address, readable errors,
    /// removing bob, then leave and forget.
    /// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_room_from_creation_to_forgetting() {
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let root = std::env::temp_dir().join(format!("matrix-rat-manage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, mut events) = spawn(paths);
        handle.send(MatrixCmd::LoginPassword {
            homeserver: homeserver.clone(),
            username,
            password: password.into(),
        });
        let manage = |command: ManageCmd| handle.send(MatrixCmd::Manage(command));
        let own = loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoggedIn { user_id } => break user_id,
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        };

        let bob = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        bob.matrix_auth()
            .login_username("bob", "bobpass")
            .initial_device_display_name("matrix-rat manage test")
            .send()
            .await
            .unwrap();
        let bob_id = bob.user_id().unwrap().to_string();

        // Readable errors: a room that does not exist, a user id that is our own.
        let server = own.split_once(':').unwrap().1.to_owned();
        manage(ManageCmd::Join {
            request: 0,
            target: format!("#matrix-rat-no-such-room-{}:{server}", std::process::id()),
            via: Vec::new(),
        });
        let err = opened(&mut events).await.unwrap_err();
        assert!(err.starts_with("Could not join: not found"), "{err}");
        manage(ManageCmd::DirectChat {
            request: 0,
            create: true,
            user_id: own.clone(),
        });
        assert!(opened(&mut events).await.unwrap_err().contains("your own"));

        // A private room: encrypted, and we are its admin (or owner).
        let tag = std::process::id();
        manage(ManageCmd::Create {
            request: 0,
            name: format!("matrix-rat manage test {tag}"),
            topic: Some("made by a test\u{1b}[31m".into()),
            alias: None,
            encrypted: true,
        });
        let room_id = opened(&mut events).await.unwrap();
        manage(ManageCmd::Info {
            room_id: room_id.clone(),
        });
        // The first answers may come before the sync has brought the room's state, and
        // that comes in pieces: the name can be there before the topic.
        let details = info(&mut events, &room_id, |d| {
            d.name.contains("manage test")
                && !d.topic.is_empty()
                && d.encrypted == Some(true)
                && d.members.len() == 1
                && d.can_invite
                && d.can_rename
                && d.can_set_topic
        })
        .await;
        assert_eq!(details.name, format!("matrix-rat manage test {tag}"));
        // What the server stored is shown without its escape character.
        assert_eq!(details.topic, "made by a test[31m");
        assert_eq!(details.encrypted, Some(true));
        assert!(!details.direct);
        assert!(details.can_rename && details.can_set_topic && details.can_invite);
        let me = &details.members[0];
        assert!(me.own && !me.removable && me.user_id == own);
        assert!(me.role >= MemberRole::Admin, "{:?}", me.role);

        // Invite bob: he is listed as invited, after us.
        manage(ManageCmd::Invite {
            request: 1,
            room_id: room_id.clone(),
            user_id: bob_id.clone(),
            share: true,
            despite: None,
        });
        done(&mut events, Change::Invite).await;
        let details = info(&mut events, &room_id, |d| d.members.len() == 2).await;
        let listed = &details.members[1];
        assert!(listed.user_id == bob_id && listed.invited && listed.removable);
        assert_eq!(listed.role, MemberRole::User);
        assert_eq!((details.joined, details.invited), (1, 1));

        // Bob joins with a plain client: joined now, still an ordinary member.
        bob.sync_once(SyncSettings::default()).await.unwrap();
        bob.join_room_by_id(<&RoomId>::try_from(room_id.as_str()).unwrap())
            .await
            .unwrap();
        let details = info(&mut events, &room_id, |d| {
            d.members.len() == 2 && d.members.iter().all(|m| !m.invited)
        })
        .await;
        assert_eq!((details.joined, details.invited), (2, 0));
        assert_eq!(details.members[1].role, MemberRole::User);
        assert!(details.members[0].own);

        // Name, topic, favourite, notifications.
        manage(ManageCmd::SetName {
            room_id: room_id.clone(),
            name: format!("matrix-rat renamed {tag}"),
        });
        done(&mut events, Change::Name).await;
        manage(ManageCmd::SetTopic {
            room_id: room_id.clone(),
            topic: "a new topic".into(),
        });
        done(&mut events, Change::Topic).await;
        manage(ManageCmd::SetFavourite {
            room_id: room_id.clone(),
            on: true,
        });
        done(&mut events, Change::Favourite(true)).await;
        manage(ManageCmd::SetNotify {
            room_id: room_id.clone(),
            level: NotifyLevel::Mute,
        });
        done(&mut events, Change::Notify).await;
        manage(ManageCmd::Info {
            room_id: room_id.clone(),
        });
        let details = info(&mut events, &room_id, |d| {
            // Shown when the test fails: which of the changes did not arrive.
            eprintln!(
                "details: favourite={} topic={} name={} notify={:?} loading={} members={}",
                d.favourite,
                d.topic == "a new topic",
                d.name.contains("renamed"),
                d.notify,
                d.members_loading,
                d.members.len()
            );
            d.favourite
                && d.topic == "a new topic"
                && d.name.contains("renamed")
                && d.notify == Some(NotifyLevel::Mute)
                && !d.members_loading
        })
        .await;
        assert_eq!(details.members.len(), 2);
        manage(ManageCmd::SetNotify {
            room_id: room_id.clone(),
            level: NotifyLevel::Mentions,
        });
        done(&mut events, Change::Notify).await;
        manage(ManageCmd::Info {
            room_id: room_id.clone(),
        });
        info(&mut events, &room_id, |d| {
            d.notify == Some(NotifyLevel::Mentions)
        })
        .await;

        // Joining a room we are in already just shows it.
        manage(ManageCmd::Join {
            request: 0,
            target: room_id.clone(),
            via: Vec::new(),
        });
        assert_eq!(opened(&mut events).await.unwrap(), room_id);

        // Looking for a chat makes none: nothing with a stranger, and with bob only
        // what earlier runs may have left behind (invitations of his are declined
        // here, so that the rest starts from nothing).
        manage(ManageCmd::DirectChat {
            request: 41,
            create: false,
            user_id: format!("@matrix-rat-nobody-{tag}:{server}"),
        });
        assert!(looked_for_chat(&mut events, 41).await.is_none());
        for _ in 0..20 {
            manage(ManageCmd::DirectChat {
                request: 42,
                create: false,
                user_id: bob_id.clone(),
            });
            let Some(stale) = looked_for_chat(&mut events, 42).await else {
                break;
            };
            manage(ManageCmd::Leave {
                room_id: stale.clone(),
            });
            left(&mut events, &stale).await;
        }
        // Bob invites us to a chat: that is the chat with him, not a reason for a
        // second one. It is found without being asked to make anything.
        let own_id = UserId::parse(&own).unwrap();
        let from_bob = bob.create_dm(&own_id).await.unwrap();
        let wait = async {
            loop {
                manage(ManageCmd::DirectChat {
                    request: 43,
                    create: false,
                    user_id: bob_id.clone(),
                });
                if let Some(found) = looked_for_chat(&mut events, 43).await {
                    return found;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        };
        let found = tokio::time::timeout(Duration::from_secs(30), wait)
            .await
            .expect("the invitation from bob was not found");
        assert_eq!(found, from_bob.room_id().as_str());
        // Declined; then there is no chat again.
        manage(ManageCmd::Leave {
            room_id: found.clone(),
        });
        left(&mut events, &found).await;
        let _ = from_bob.leave().await;
        let _ = from_bob.forget().await;
        manage(ManageCmd::DirectChat {
            request: 44,
            create: false,
            user_id: bob_id.clone(),
        });
        assert!(looked_for_chat(&mut events, 44).await.is_none());

        // A direct chat with bob: created once (encrypted, direct), reused afterwards.
        manage(ManageCmd::DirectChat {
            request: 0,
            create: true,
            user_id: bob_id.clone(),
        });
        let chat = opened(&mut events).await.unwrap();
        assert_ne!(chat, room_id);
        manage(ManageCmd::Info {
            room_id: chat.clone(),
        });
        // (The state comes in pieces: that it is direct can be known before that it is
        // encrypted.)
        let details = info(&mut events, &chat, |d| d.direct && d.encrypted.is_some()).await;
        assert_eq!(details.encrypted, Some(true));
        manage(ManageCmd::DirectChat {
            request: 45,
            create: false,
            user_id: bob_id.clone(),
        });
        assert_eq!(looked_for_chat(&mut events, 45).await, Some(chat.clone()));

        // A public room is found and joined by its address.
        let alias = format!("matrix-rat-manage-{tag}");
        manage(ManageCmd::Create {
            request: 0,
            name: format!("matrix-rat public test {tag}"),
            topic: None,
            alias: Some(alias.clone()),
            encrypted: false,
        });
        let public = opened(&mut events).await.unwrap();
        bob.join_room_by_id_or_alias(
            <&RoomOrAliasId>::try_from(format!("#{alias}:{server}").as_str()).unwrap(),
            &[],
        )
        .await
        .unwrap();
        manage(ManageCmd::Info {
            room_id: public.clone(),
        });
        // `server_members` can report both members before Sliding Sync delivers
        // the room's alias state event, so wait for synced state too.
        let details = info(&mut events, &public, |d| d.joined == 2 && d.alias.is_some()).await;
        assert_eq!(details.alias, Some(format!("#{alias}:{server}")));
        assert_eq!(details.encrypted, Some(false));
        // The address is taken now.
        manage(ManageCmd::Create {
            request: 0,
            name: "matrix-rat duplicate".into(),
            topic: None,
            alias: Some(alias.clone()),
            encrypted: false,
        });
        let err = opened(&mut events).await.unwrap_err();
        assert!(err.contains("already taken"), "{err}");

        // Remove bob from the first room.
        manage(ManageCmd::Info {
            room_id: room_id.clone(),
        });
        manage(ManageCmd::Kick {
            request: 1,
            room_id: room_id.clone(),
            user_id: bob_id.clone(),
            reason: None,
        });
        done(&mut events, Change::Kick).await;
        let details = info(&mut events, &room_id, |d| d.members.len() == 1).await;
        assert!(details.members[0].own);

        // Leave and forget all three; they are gone from the client afterwards.
        manage(ManageCmd::StopInfo);
        for id in [&room_id, &chat, &public] {
            manage(ManageCmd::Leave {
                room_id: id.clone(),
            });
            loop {
                if let ManageEvent::Left {
                    room_id, result, ..
                } = next_manage(&mut events).await
                {
                    assert_eq!(&room_id, id);
                    result.unwrap();
                    break;
                }
            }
        }
        // Forgotten rooms cannot be looked at any more.
        manage(ManageCmd::Info {
            room_id: room_id.clone(),
        });
        // (An answer from before the leaving may still be on its way, and the client
        // may know the room for a moment longer: what counts is that the looking
        // fails in the end.)
        let mut asked_again = 0;
        loop {
            if let ManageEvent::Info {
                room_id: about,
                result,
            } = next_manage(&mut events).await
                && about == room_id
            {
                if result.is_err() {
                    break;
                }
                assert!(asked_again < 2, "a forgotten room can still be looked at");
                asked_again += 1;
                tokio::time::sleep(Duration::from_secs(2)).await;
                manage(ManageCmd::Info {
                    room_id: room_id.clone(),
                });
            }
        }

        // Bob tidies up too.
        bob.sync_once(SyncSettings::default()).await.unwrap();
        for id in [&room_id, &chat, &public] {
            if let Some(room) = bob.get_room(<&RoomId>::try_from(id.as_str()).unwrap()) {
                let _ = room.leave().await;
                let _ = room.forget().await;
            }
        }
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = bob.matrix_auth().logout().await;
        let _ = std::fs::remove_dir_all(root);
    }

    fn entry(name: &str, invited: bool) -> Entry {
        Entry {
            user: UserId::parse(format!("@{}:example.org", name.to_lowercase())).unwrap(),
            name: name.to_owned(),
            display_name: Some(name.to_owned()),
            status: if invited {
                EntryStatus::Invited
            } else {
                EntryStatus::Joined
            },
        }
    }

    #[test]
    fn the_member_list_is_only_asked_for_when_it_helps() {
        let minute = Some(Duration::from_secs(1));
        // As long as the room says: nothing to do, whatever happened before.
        assert_eq!(plan(true, (5, 1), Some((5, 1)), minute), Plan::Fine);
        // Behind: ask, at once in a small room, also right after having asked.
        assert_eq!(plan(false, (5, 1), None, None), Plan::Ask);
        assert_eq!(plan(false, (5, 1), None, minute), Plan::Ask);
        // Asking did not help for these counts: not again until they change.
        assert_eq!(plan(false, (5, 1), Some((5, 1)), None), Plan::GaveUp);
        assert_eq!(plan(false, (6, 1), Some((5, 1)), None), Plan::Ask);
        // A large room: the first time at once, then spaced out, with the rest of
        // the wait handed back so that the look is not forgotten.
        assert_eq!(plan(false, (LARGE_ROOM + 1, 0), None, None), Plan::Ask);
        assert_eq!(
            plan(
                false,
                (LARGE_ROOM + 1, 0),
                None,
                Some(Duration::from_secs(20))
            ),
            Plan::Wait(LARGE_ROOM_REFETCH - Duration::from_secs(20))
        );
        assert_eq!(
            plan(false, (LARGE_ROOM + 1, 0), None, Some(LARGE_ROOM_REFETCH)),
            Plan::Ask
        );
        // Too many to list: never asked for.
        assert_eq!(plan(false, (MAX_MEMBERS, 1), None, None), Plan::TooLarge);
        assert_eq!(plan(false, (MAX_MEMBERS, 0), None, None), Plan::Ask);
    }

    #[test]
    fn lists_are_compared_with_the_rooms_counts() {
        let mut banned = entry("d", false);
        banned.status = EntryStatus::Banned;
        let entries = [
            entry("a", false),
            entry("b", false),
            entry("c", true),
            banned,
        ];
        assert!(entries_agree(&entries, (2, 1)));
        assert!(!entries_agree(&entries, (3, 0)));
        assert!(!entries_agree(&entries, (2, 0)));
        assert!(entries_agree(&[], (0, 0)));
    }

    #[test]
    fn refresh_signal_only_wakes_the_watched_room() {
        let refresh = Refresh::new();
        let mut rx = refresh.watch("!watched:example.org");
        assert!(!rx.has_changed().unwrap());

        bump_refresh(&refresh, "!other:example.org");
        assert!(!rx.has_changed().unwrap());

        bump_refresh(&refresh, "!watched:example.org");
        assert!(rx.has_changed().unwrap());
        let _ = rx.borrow_and_update();

        refresh.clear();
        bump_refresh(&refresh, "!watched:example.org");
        assert!(!rx.has_changed().unwrap());
    }

    #[test]
    fn complete_member_list_overrides_stale_summary_counts() {
        let own = UserId::parse("@me:example.org").unwrap();
        let mut banned = entry("mallory", false);
        banned.status = EntryStatus::Banned;
        let mut list = MemberList {
            entries: vec![entry("alice", false), entry("bob", false), banned],
            complete: true,
            ..MemberList::default()
        };

        // Complete list: header counts come from the list, excluding banned users.
        let mut details = RoomDetails {
            joined: 1,
            invited: 1,
            ..RoomDetails::default()
        };
        list.apply(&mut details, None, &own, None);
        assert_eq!((details.joined, details.invited), (2, 0));

        // Still loading, partial, or incomplete: keep the room summary's counts.
        let mut loading = RoomDetails {
            joined: 1,
            invited: 1,
            members_loading: true,
            ..RoomDetails::default()
        };
        list.apply(&mut loading, None, &own, None);
        assert_eq!((loading.joined, loading.invited), (1, 1));

        let mut partial = RoomDetails {
            joined: 25_000,
            invited: 3,
            members_partial: true,
            ..RoomDetails::default()
        };
        list.apply(&mut partial, None, &own, None);
        assert_eq!((partial.joined, partial.invited), (25_000, 3));

        list.complete = false;
        let mut incomplete = RoomDetails {
            joined: 1,
            invited: 1,
            ..RoomDetails::default()
        };
        list.apply(&mut incomplete, None, &own, None);
        assert_eq!((incomplete.joined, incomplete.invited), (1, 1));
    }

    #[test]
    fn member_list_apply_fills_own_display_name_from_fetched_members_when_uncached() {
        let own = UserId::parse("@me:example.org").unwrap();

        // Fetched joined entry with a display name fills uncached own_display_name.
        let mut list = MemberList {
            entries: vec![Entry {
                user: own.clone(),
                name: "Alice In Room".to_owned(),
                display_name: Some("Alice In Room".to_owned()),
                status: EntryStatus::Joined,
            }],
            ..MemberList::default()
        };
        let mut details = RoomDetails::default();
        list.apply(&mut details, None, &own, None);
        assert_eq!(details.own_display_name.as_deref(), Some("Alice In Room"));

        // Localpart-only entry (display_name: None) leaves own_display_name as None.
        let mut localpart_only = MemberList {
            entries: vec![Entry {
                user: own.clone(),
                name: "me".to_owned(),
                display_name: None,
                status: EntryStatus::Joined,
            }],
            ..MemberList::default()
        };
        let mut details_none = RoomDetails::default();
        localpart_only.apply(&mut details_none, None, &own, None);
        assert_eq!(details_none.own_display_name, None);

        // Explicitly cleared own_name (Some(None)) keeps own_display_name as None even if Entry had Old.
        let mut cleared_list = MemberList {
            entries: vec![Entry {
                user: own.clone(),
                name: "Old".to_owned(),
                display_name: Some("Old".to_owned()),
                status: EntryStatus::Joined,
            }],
            ..MemberList::default()
        };
        let mut details_cleared = RoomDetails::default();
        cleared_list.apply(&mut details_cleared, None, &own, Some(None));
        assert_eq!(details_cleared.own_display_name, None);
        assert_eq!(cleared_list.entries[0].display_name, None);
        assert_eq!(cleared_list.entries[0].name, "me");
    }

    #[test]
    fn members_are_ordered_and_made_safe() {
        let own = UserId::parse("@me:example.org").unwrap();
        let mut entries = vec![
            entry("zed", true),
            entry("Bob", false),
            entry("alice", false),
            entry("Me", false),
        ];
        entries[1].name = "Bob\u{1b}[31m".into();
        // No power levels known: everyone is an ordinary member, nobody removable.
        let shown = present(&entries, None, &own);
        let names: Vec<&str> = shown.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["alice", "Bob[31m", "Me", "zed"]);
        assert!(shown[3].invited && shown[2].own);
        assert!(
            shown
                .iter()
                .all(|m| !m.removable && m.role == MemberRole::User)
        );

        // The list for the screen is only rebuilt when the people changed.
        let mut list = MemberList {
            entries,
            ..MemberList::default()
        };
        assert!(**list.present(None, &own) == shown);
        Arc::make_mut(&mut list.shown)[0].name = "kept".into();
        assert_eq!(list.present(None, &own)[0].name, "kept");
        list.entries.pop();
        assert_eq!(list.present(None, &own).len(), 3);
        // As many people as the room has, but not us: not the list of a room we are in.
        assert!(!list.agrees((2, 1), &own));
        list.entries.push(entry("Me", false));
        assert!(list.agrees((3, 1), &own));
        assert!(!list.agrees((2, 1), &own));
    }

    /// The member list is made again only when what it shows can differ. Power levels
    /// read anew but the same are the same (they are compared as values, not by their
    /// debug text made on every look at the room), and while the list stays, the
    /// details watcher neither copies nor compares the people to tell it.
    #[test]
    fn the_member_list_is_made_again_only_for_other_power_levels() {
        use matrix_sdk::ruma::events::room::power_levels::{
            RoomPowerLevelsEventContent, RoomPowerLevelsSource,
        };
        use matrix_sdk::ruma::room_version_rules::AuthorizationRules;
        use std::collections::BTreeMap;

        let own = UserId::parse("@me:example.org").unwrap();
        let bob = UserId::parse("@bob:example.org").unwrap();
        let levels = |bobs: i32| {
            let mut content = RoomPowerLevelsEventContent::new(&AuthorizationRules::V11);
            content.users = BTreeMap::from([(bob.clone(), Int::from(bobs))]);
            RoomPowerLevels::new(
                RoomPowerLevelsSource::Original(content),
                &AuthorizationRules::V11,
                [],
            )
        };
        let mut list = MemberList {
            entries: vec![entry("bob", false), entry("Me", false)],
            ..MemberList::default()
        };
        let first = list.present(Some(&levels(50)), &own).clone();
        let again = list.present(Some(&levels(50)), &own).clone();
        assert!(
            Arc::ptr_eq(&first, &again),
            "the same levels: not made again"
        );
        let promoted = list.present(Some(&levels(100)), &own).clone();
        assert!(!Arc::ptr_eq(&first, &promoted));
        assert!(
            promoted
                .iter()
                .any(|m| m.name == "bob" && m.role == MemberRole::Admin)
        );
        let unknown = list.present(None, &own).clone();
        assert!(!Arc::ptr_eq(&promoted, &unknown));

        // What was sent stays sent while nothing changed; the list goes with it.
        let mut sent = Sent::default();
        let details = RoomDetails::default();
        assert!(sent.differs(&details, &unknown));
        assert!(sent.take(&details, &unknown).members == *unknown);
        assert!(!sent.differs(&details, &unknown));
        // The same people made again: nothing new to tell either.
        let remade = Arc::new(unknown.to_vec());
        assert!(!sent.differs(&details, &remade));
        assert!(sent.differs(&details, &promoted));
        let renamed = RoomDetails {
            name: "renamed".into(),
            ..RoomDetails::default()
        };
        assert!(sent.differs(&renamed, &unknown));
    }

    #[test]
    fn errors_in_words() {
        let other = || "something else".to_owned();
        let said = || Some("You are not invited".to_owned());
        assert_eq!(
            explain_kind(Some(&ErrorKind::NotFound), None, false, other),
            "not found"
        );
        assert_eq!(
            explain_kind(Some(&ErrorKind::Forbidden), said(), false, other),
            "not allowed (You are not invited)"
        );
        assert_eq!(
            explain_kind(Some(&ErrorKind::RoomInUse), said(), false, other),
            "that address is already taken"
        );
        assert_eq!(
            explain_kind(Some(&ErrorKind::Unknown), None, false, other),
            "the server refused"
        );
        assert_eq!(
            explain_kind(Some(&ErrorKind::Unknown), said(), false, other),
            "You are not invited"
        );
        assert_eq!(
            explain_kind(None, None, true, other),
            "the server could not be reached"
        );
        assert_eq!(explain_kind(None, None, false, other), "something else");
        // Notification settings: words of our own, nothing quoted.
        for err in [
            NotificationSettingsError::UnableToSavePushRules,
            NotificationSettingsError::UnableToUpdatePushRule,
            NotificationSettingsError::RuleNotFound("!secret:example.org".into()),
            NotificationSettingsError::InvalidParameter("!secret:example.org".into()),
        ] {
            let text = explain_notify(&err);
            assert!(!text.contains("secret") && !text.contains('`'), "{text}");
        }
    }

    #[test]
    fn servers_in_a_join_request() {
        let via: Vec<String> = [
            "a.org", "a.org", "b.org", "c.org", "d.org", "e.org", "f.org",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        assert_eq!(
            via_names(&via),
            ["a.org", "b.org", "c.org", "d.org", "e.org"]
        );
        assert_eq!(VIA_MAX, crate::manage::VIA_MAX);
    }

    #[tokio::test]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn low_priority_tag_syncs_and_clears_favourite() {
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let root = std::env::temp_dir().join(format!("matrix-rat-lowprio-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, mut events) = spawn(paths);
        handle.send(MatrixCmd::LoginPassword {
            homeserver,
            username,
            password: password.into(),
        });
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoggedIn { .. } => break,
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }

        handle.send(MatrixCmd::Manage(ManageCmd::Create {
            request: 0,
            name: format!("matrix-rat lowprio {}", std::process::id()),
            topic: None,
            alias: None,
            encrypted: false,
        }));
        let room_id = opened(&mut events).await.expect("created room");

        async fn wait_category(
            events: &mut crate::matrix::MatrixEventRx,
            room_id: &str,
            wanted: super::super::RoomCategory,
        ) {
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    match events.recv().await.expect("worker event") {
                        MatrixEvent::Rooms(list) => {
                            if list.iter().any(|r| r.id == room_id && r.category == wanted) {
                                return;
                            }
                        }
                        MatrixEvent::Error(err) => panic!("{err}"),
                        _ => {}
                    }
                }
            })
            .await
            .expect("timed out waiting for room category sync");
        }

        // 1. Favourite on -> RoomCategory::Favourite & details.favourite.
        handle.send(MatrixCmd::Manage(ManageCmd::SetFavourite {
            room_id: room_id.clone(),
            on: true,
        }));
        done(&mut events, Change::Favourite(true)).await;
        wait_category(&mut events, &room_id, super::super::RoomCategory::Favourite).await;

        // 2. Low priority on -> replaces Favourite (mutually exclusive).
        handle.send(MatrixCmd::Manage(ManageCmd::SetLowPriority {
            room_id: room_id.clone(),
            on: true,
        }));
        done(&mut events, Change::LowPriority(true)).await;
        wait_category(
            &mut events,
            &room_id,
            super::super::RoomCategory::LowPriority,
        )
        .await;
        handle.send(MatrixCmd::Manage(ManageCmd::Info {
            room_id: room_id.clone(),
        }));
        let d = info(&mut events, &room_id, |d| d.low_priority && !d.favourite).await;
        assert!(d.low_priority && !d.favourite);

        // 3. Favourite on -> clears LowPriority.
        handle.send(MatrixCmd::Manage(ManageCmd::SetFavourite {
            room_id: room_id.clone(),
            on: true,
        }));
        done(&mut events, Change::Favourite(true)).await;
        wait_category(&mut events, &room_id, super::super::RoomCategory::Favourite).await;
        handle.send(MatrixCmd::Manage(ManageCmd::Info {
            room_id: room_id.clone(),
        }));
        let d = info(&mut events, &room_id, |d| d.favourite && !d.low_priority).await;
        assert!(d.favourite && !d.low_priority);

        // Clean up.
        handle.send(MatrixCmd::Manage(ManageCmd::Leave { room_id }));
        let _ = next_manage(&mut events).await;
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(root);
    }

    /// Permissions not in the store yet (just joined) are said in words of ours, apart
    /// from a real failure to read them; levels that are there are checked as they are.
    #[test]
    fn permissions_that_have_not_arrived_are_said_in_our_words() {
        use matrix_sdk::ruma::events::room::power_levels::{
            RoomPowerLevelsEventContent, RoomPowerLevelsSource,
        };
        use matrix_sdk::ruma::room_version_rules::AuthorizationRules;

        assert_eq!(
            levels_or_why(Err(matrix_sdk_base::Error::InsufficientData)).err(),
            Some(crate::manage::PERMISSIONS_NOT_YET.to_owned())
        );
        let broken = serde_json::from_str::<u8>("not a number").unwrap_err();
        let why = levels_or_why(Err(matrix_sdk_base::Error::DeserializationError(broken)))
            .expect_err("a failure");
        assert!(
            why.starts_with("Could not read the room's permissions"),
            "{why}"
        );
        assert_ne!(why, crate::manage::PERMISSIONS_NOT_YET);
        assert!(!why.contains("InsufficientData"), "{why}");
        let levels = RoomPowerLevels::new(
            RoomPowerLevelsSource::Original(RoomPowerLevelsEventContent::new(
                &AuthorizationRules::V11,
            )),
            &AuthorizationRules::V11,
            [],
        );
        assert!(levels_or_why(Ok(levels)).is_ok());
    }

    /// The menu and the commands go by [`RoomPower`], the windows about a person by
    /// [`build_member`]: about every step they say the same, whoever does it to whom.
    #[test]
    fn both_sources_of_what_is_allowed_agree_about_everybody() {
        use matrix_sdk::ruma::events::room::power_levels::{
            RoomPowerLevelsEventContent, RoomPowerLevelsSource,
        };
        use matrix_sdk::ruma::room_version_rules::AuthorizationRules;

        /// What somebody is in the room: `None` is not listed.
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Rank {
            Creator,
            Level(i32),
            NotListed,
        }
        const RANKS: [Rank; 6] = [
            Rank::Creator,
            Rank::Level(100),
            Rank::Level(75),
            Rank::Level(50),
            Rank::Level(0),
            Rank::NotListed,
        ];

        let me = UserId::parse("@me:example.org").unwrap();
        let them = UserId::parse("@them:example.org").unwrap();
        let mut wrong = Vec::new();
        let mut allowed = 0;
        for (version, rules) in [(11, AuthorizationRules::V11), (12, AuthorizationRules::V12)] {
            for (kick, ban, default) in [
                (50, 50, 0),
                (50, 75, 0),
                (100, 50, 0),
                (0, 0, 0),
                (50, 50, 50),
            ] {
                for (own, theirs) in RANKS
                    .iter()
                    .flat_map(|own| RANKS.map(|theirs| (*own, theirs)))
                {
                    let mut content = RoomPowerLevelsEventContent::new(&rules);
                    (content.kick, content.ban) = (Int::from(kick), Int::from(ban));
                    content.users_default = Int::from(default);
                    let mut creators = Vec::new();
                    for (user, rank) in [(&me, own), (&them, theirs)] {
                        match rank {
                            Rank::Creator => creators.push(user.clone()),
                            Rank::Level(level) => {
                                content.users.insert(user.clone(), Int::from(level));
                            }
                            Rank::NotListed => {}
                        }
                    }
                    let source = RoomPowerLevelsSource::Original(content);
                    let levels = RoomPowerLevels::new(source, &rules, creators);
                    let power = room_power(&levels, &me);
                    for target in [&them, &me] {
                        let member =
                            |status| build_member(target, "them", status, Some(&levels), &me);
                        let (joined, banned) =
                            (member(EntryStatus::Joined), member(EntryStatus::Banned));
                        let (me, target) = (Some(me.as_str()), target.as_str());
                        let by_power = [
                            power.can_kick_user(me, target),
                            power.can_ban_user(me, target),
                            power.can_unban_user(me, target),
                            power.can_change_role_of(me, target),
                        ];
                        let by_member = [
                            joined.removable,
                            joined.bannable,
                            banned.unbannable,
                            joined.role_editable,
                        ];
                        allowed += by_member.iter().filter(|may| **may).count();
                        if by_power != by_member {
                            wrong.push(format!(
                                "version {version}, kick {kick}, ban {ban}, default {default}, \
                                 {own:?} to {theirs:?}: {by_power:?} and {by_member:?}"
                            ));
                        }
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        assert!(allowed > 0);
    }

    /// What is asked before somebody gets a role says whether we can take it back: we can where
    /// the room lets us change their role again once they have it.
    #[test]
    fn what_is_asked_before_a_role_says_whether_it_is_for_good() {
        use matrix_sdk::ruma::events::room::power_levels::{
            RoomPowerLevelsEventContent, RoomPowerLevelsSource,
        };
        use matrix_sdk::ruma::room_version_rules::AuthorizationRules;

        use crate::manage::{RoleAsks, RoleChooser};
        use crate::person::{Own, Person};

        let me = UserId::parse("@me:example.org").unwrap();
        let them = UserId::parse("@them:example.org").unwrap();
        let mut asked = std::collections::BTreeMap::new();
        for (version, rules) in [(11, AuthorizationRules::V11), (12, AuthorizationRules::V12)] {
            for (own, theirs) in [None, Some(150), Some(100), Some(75), Some(50)]
                .iter()
                .flat_map(|own| [100, 75, 50, 0].map(|theirs| (*own, theirs)))
            {
                // (`None`: the creator, who has the highest level where it is not above all.)
                let in_room = |level: i32| {
                    let mut content = RoomPowerLevelsEventContent::new(&rules);
                    content.users.insert(them.clone(), Int::from(level));
                    // Whoever may do anything else may change roles, too.
                    content
                        .events
                        .insert(TimelineEventType::RoomPowerLevels, Int::from(50));
                    let mut creators = Vec::new();
                    match own {
                        Some(own) => _ = content.users.insert(me.clone(), Int::from(own)),
                        None if version == 12 => creators.push(me.clone()),
                        None => _ = content.users.insert(me.clone(), Int::from(100)),
                    }
                    let source = RoomPowerLevelsSource::Original(content);
                    let levels = RoomPowerLevels::new(source, &rules, creators);
                    build_member(&them, "them", EntryStatus::Joined, Some(&levels), &me)
                };
                let member = in_room(theirs);
                if !member.role_editable {
                    continue;
                }
                let creator = own.is_none() && version == 12;
                let own = Own {
                    creator,
                    level: own.map_or(100, i64::from),
                    admins: 1,
                };
                let list = RoleChooser::new(&Person::from_member(&member, true), own);
                for &(level, _) in &list.options {
                    let what = format!("version {version}, {own:?}, {theirs} to {level}");
                    if level == member.power_level {
                        assert_eq!(list.asks(level), None, "{what}");
                        continue;
                    }
                    let then = in_room(i32::try_from(level).unwrap());
                    let expected = match (then.role_editable, level >= 100) {
                        (true, false) => None,
                        (true, true) => Some(RoleAsks::Raises { for_good: false }),
                        (false, _) => Some(RoleAsks::Raises { for_good: true }),
                    };
                    assert_eq!(list.asks(level), expected, "{what}");
                    *asked.entry(format!("{expected:?}")).or_insert(0) += 1;
                }
            }
        }
        assert_eq!(asked.len(), 3, "{asked:?}");
    }

    #[test]
    fn knock_requests_sort_and_power_gates_per_action() {
        use matrix_sdk::ruma::events::room::power_levels::{
            RoomPowerLevelsEventContent, RoomPowerLevelsSource,
        };
        use matrix_sdk::ruma::room_version_rules::AuthorizationRules;
        use std::collections::BTreeMap;

        let alice = UserId::parse("@alice:example.org").unwrap();
        let bob = UserId::parse("@bob:example.org").unwrap();
        let carol = UserId::parse("@carol:example.org").unwrap();
        let dave = UserId::parse("@dave:example.org").unwrap();
        let regular = UserId::parse("@user:example.org").unwrap();

        let mut content = RoomPowerLevelsEventContent::new(&AuthorizationRules::V11);
        content.invite = Int::from(50);
        content.kick = Int::from(50);
        content.ban = Int::from(75);
        content.users = BTreeMap::from([
            (alice.clone(), Int::from(50)),
            (carol.clone(), Int::from(60)),
        ]);
        let levels = RoomPowerLevels::new(
            RoomPowerLevelsSource::Original(content),
            &AuthorizationRules::V11,
            [],
        );

        let mut raw = vec![
            raw_knock(
                Some(UInt::from(200u32)),
                dave.clone(),
                None,
                Some("\tplease\n\x07add me "),
            ),
            raw_knock(
                Some(UInt::from(100u32)),
                carol.clone(),
                Some("Carol"),
                Some("   "),
            ),
            raw_knock(
                Some(UInt::from(100u32)),
                bob.clone(),
                Some("Bob\x07\u{202e}"),
                Some("hello"),
            ),
        ];
        sort_raw_knocks(&mut raw);
        // Tie on timestamp 100 breaks by user_id (@bob < @carol), then @dave at 200.
        assert_eq!(
            raw.iter().map(|k| k.user.as_str()).collect::<Vec<_>>(),
            [
                "@bob:example.org",
                "@carol:example.org",
                "@dave:example.org"
            ]
        );

        let mod_view = build_knock_requests(&raw, Some(&levels), &alice);
        assert_eq!(mod_view.len(), 3);
        assert_eq!(mod_view[0].name, "Bob");
        assert_eq!(mod_view[0].reason.as_deref(), Some("hello"));
        assert!(mod_view[0].acceptable && mod_view[0].declinable && !mod_view[0].bannable);

        // Target with PL 60 >= Alice's 50 cannot be declined by Alice, though invite is still allowed.
        assert_eq!(mod_view[1].user_id, "@carol:example.org");
        assert_eq!(mod_view[1].reason, None);
        assert!(mod_view[1].acceptable && !mod_view[1].declinable && !mod_view[1].bannable);

        // Localpart fallback & control-char sanitization on dave.
        assert_eq!(mod_view[2].name, "dave");
        assert_eq!(mod_view[2].reason.as_deref(), Some("please add me"));

        // Plain member with PL 0 below invite(50)/kick(50)/ban(75) sees no actionable requests.
        assert!(build_knock_requests(&raw, Some(&levels), &regular).is_empty());

        // Oversized reason (60 KB) is bounded to Deletion::REASON_MAX display columns at ingress.
        let huge = "a".repeat(60 * 1024);
        let bounded = raw_knock(Some(UInt::from(300u32)), dave, Some("Dave"), Some(&huge));
        let kept = bounded.reason.expect("reason kept");
        assert!(
            crate::text::width(&kept) <= crate::model::Deletion::REASON_MAX,
            "reason width {} exceeded REASON_MAX",
            crate::text::width(&kept)
        );
        assert_eq!(
            crate::text::width(&kept),
            crate::model::Deletion::REASON_MAX
        );
    }

    #[test]
    fn room_join_rule_history_and_alias_parsers() {
        use matrix_sdk::ruma::ServerName;
        use matrix_sdk::ruma::events::room::join_rules::AllowRule;

        assert_eq!(RoomJoinRule::from(JoinRule::Invite), RoomJoinRule::Invite);
        assert_eq!(RoomJoinRule::from(JoinRule::Knock), RoomJoinRule::Knock);
        assert_eq!(RoomJoinRule::from(JoinRule::Public), RoomJoinRule::Public);
        assert_eq!(RoomJoinRule::from(JoinRule::Private), RoomJoinRule::Private);
        let restricted =
            JoinRule::Restricted(matrix_sdk::ruma::events::room::join_rules::Restricted::new(
                vec![AllowRule::room_membership(
                    matrix_sdk::ruma::RoomId::parse("!space:example.org").unwrap(),
                )],
            ));
        assert_eq!(RoomJoinRule::from(restricted), RoomJoinRule::Restricted);

        assert_eq!(
            RoomHistory::from(HistoryVisibility::WorldReadable).to_ruma(),
            Some(HistoryVisibility::WorldReadable)
        );
        assert_eq!(
            RoomHistory::from(HistoryVisibility::Joined),
            RoomHistory::Joined
        );

        let hs = ServerName::parse("example.org").unwrap();
        assert_eq!(
            parse_local_alias("#chat:example.org", &hs)
                .unwrap()
                .as_str(),
            "#chat:example.org"
        );
        let wrong_hs = parse_local_alias("#chat:other.org", &hs).unwrap_err();
        assert!(wrong_hs.contains("homeserver"), "{wrong_hs}");
        assert!(parse_local_alias("bad alias", &hs).is_err());

        let (main, alts) = parse_room_aliases(
            Some("#main:example.org".to_owned()),
            vec![
                "#alt1:example.org".to_owned(),
                "#main:example.org".to_owned(),
                "#alt1:example.org".to_owned(),
                "#alt2:other.org".to_owned(),
            ],
        )
        .unwrap();
        assert_eq!(main.as_ref().map(|a| a.as_str()), Some("#main:example.org"));
        assert_eq!(
            alts.iter().map(|a| a.as_str()).collect::<Vec<_>>(),
            ["#alt1:example.org", "#alt2:other.org"]
        );
    }

    #[test]
    fn room_settings_debug_redacts_private_fields() {
        let cmds = [
            ManageCmd::SetJoinRule {
                room_id: "!secret_r:example.org".into(),
                rule: RoomJoinRule::Knock,
                add: Vec::new(),
                remove: Vec::new(),
            },
            ManageCmd::SetJoinRule {
                room_id: "!secret_r:example.org".into(),
                rule: RoomJoinRule::Restricted,
                add: vec!["!secret_added:example.org".into()],
                remove: vec!["!secret_removed:example.org".into()],
            },
            ManageCmd::SetGuestAccess {
                room_id: "!secret_r:example.org".into(),
                access: RoomGuestAccess::CanJoin,
            },
            ManageCmd::SetListed {
                room_id: "!secret_r:example.org".into(),
                listed: true,
            },
            ManageCmd::Access {
                request: 1,
                room_id: "!secret_r:example.org".into(),
            },
            ManageCmd::SetHistoryVisibility {
                room_id: "!secret_r:example.org".into(),
                visibility: RoomHistory::Joined,
            },
            ManageCmd::EnableEncryption {
                room_id: "!secret_r:example.org".into(),
            },
            ManageCmd::SetRoomAvatar {
                metadata: Metadata::Keep,
                room_id: "!secret_r:example.org".into(),
                source: std::path::PathBuf::from("/tmp/secret-room-avatar.png").into(),
            },
            ManageCmd::SetRoomAvatar {
                metadata: Metadata::Keep,
                room_id: "!secret_r:example.org".into(),
                source: crate::files::Source::Bytes {
                    name: "secret-room-avatar.png".into(),
                    mime: "image/png".into(),
                    data: b"secret bytes".to_vec().into(),
                    video: None,
                    small: None,
                },
            },
            ManageCmd::RemoveRoomAvatar {
                room_id: "!secret_r:example.org".into(),
            },
            ManageCmd::SetAddresses {
                room_id: "!secret_r:example.org".into(),
                canonical: Some("#secret-main:example.org".into()),
                alt_aliases: vec!["#secret-alt:example.org".into()],
            },
            ManageCmd::CreateLocalAlias {
                room_id: "!secret_r:example.org".into(),
                alias: "#secret-local:example.org".into(),
            },
            ManageCmd::DeleteLocalAlias {
                room_id: "!secret_r:example.org".into(),
                alias: "#secret-local:example.org".into(),
            },
            ManageCmd::SetDirect {
                room_id: "!secret_r:example.org".into(),
                direct: true,
            },
            ManageCmd::SetPermissions {
                room_id: "!secret_r:example.org".into(),
                edit: PermissionsEdit::default(),
            },
        ];
        let details = RoomDetails {
            name: "SecretRoom".into(),
            topic: "SecretTopic".into(),
            avatar_url: Some("mxc://example.org/secret-mxc".into()),
            canonical_alias: Some("#secret-main:example.org".into()),
            alt_aliases: vec!["#secret-alt:example.org".into()],
            local_aliases: vec!["#secret-local:example.org".into()],
            own_homeserver: Some("secret-hs.org".into()),
            in_spaces: vec![
                "SecretParentSpace".into(),
                "!secret_space:example.org".into(),
            ],
            allow: RoomAllow {
                spaces: vec![super::super::access::AllowedSpace {
                    id: "!secret_allowed:example.org".into(),
                    name: Some("SecretAllowedSpace".into()),
                }],
                others: 2,
                locked: None,
            },
            retention: Some(RoomRetention {
                min_lifetime: Some(Duration::from_secs(3600)),
                max_lifetime: Some(Duration::from_secs(86400)),
            }),
            ..RoomDetails::default()
        };
        let cmds_dbg = format!("{cmds:?}");
        for secret in [
            "secret-room-avatar",
            "secret bytes",
            "secret-main",
            "secret-alt",
            "secret-local",
            "secret_r",
            "secret_added",
            "secret_removed",
        ] {
            assert!(!cmds_dbg.contains(secret), "{secret} leaked in {cmds_dbg}");
        }
        let details_dbg = format!("{details:?}");
        for secret in [
            "secret-main",
            "secret-alt",
            "secret-local",
            "SecretRoom",
            "SecretTopic",
            "secret-mxc",
            "secret-hs",
            "SecretParentSpace",
            "!secret_space:example.org",
            "secret_allowed",
            "SecretAllowedSpace",
        ] {
            assert!(
                !details_dbg.contains(secret),
                "{secret} leaked in {details_dbg}"
            );
        }
        assert!(details_dbg.contains("2 spaces"), "{details_dbg}");
        assert!(
            details_dbg.contains("RoomAllow(1 spaces, 2 others, locked: None)"),
            "{details_dbg}"
        );
        assert!(details_dbg.contains("retention: Some("), "{details_dbg}");
        assert!(
            RoomRetention {
                min_lifetime: None,
                max_lifetime: None,
            }
            .is_empty()
        );
        assert!(
            !RoomRetention {
                min_lifetime: Some(Duration::from_secs(1)),
                max_lifetime: None,
            }
            .is_empty()
        );
    }

    #[test]
    fn parse_member_events_separates_members_and_knocks() {
        let raw_events: Vec<Raw<RoomMemberEvent>> = [
            r#"{"type":"m.room.member","state_key":"@alice:example.org","sender":"@alice:example.org","event_id":"$e1","origin_server_ts":100,"room_id":"!r:example.org","content":{"membership":"join","displayname":"Alice"}}"#,
            r#"{"type":"m.room.member","state_key":"@bob:example.org","sender":"@bob:example.org","event_id":"$e2","origin_server_ts":250,"room_id":"!r:example.org","content":{"membership":"knock","displayname":"Bob\u0007","reason":"  let me in  "}}"#,
            r#"{"type":"m.room.member","state_key":"@carol:example.org","sender":"@carol:example.org","event_id":"$e3","origin_server_ts":150,"room_id":"!r:example.org","content":{"membership":"knock"}}"#,
            r#"{"type":"m.room.member","state_key":"@dave:example.org","sender":"@alice:example.org","event_id":"$e4","origin_server_ts":300,"room_id":"!r:example.org","content":{"membership":"ban"}}"#,
            r#"{"type":"m.room.member","state_key":"@eve:example.org","sender":"@eve:example.org","event_id":"$e5","origin_server_ts":350,"room_id":"!r:example.org","content":{"membership":"leave"}}"#,
            r#"{"not":"a valid member event"}"#,
        ]
        .into_iter()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();

        let parsed = parse_member_events(&raw_events);
        assert_eq!(parsed.entries.len(), 2);
        assert_eq!(parsed.entries[0].user, "@alice:example.org");
        assert!(matches!(parsed.entries[0].status, EntryStatus::Joined));
        assert_eq!(parsed.entries[1].user, "@dave:example.org");
        assert!(matches!(parsed.entries[1].status, EntryStatus::Banned));

        assert_eq!(parsed.knocks.len(), 2);
        // Sorted oldest timestamp first (@carol at 150, then @bob at 250).
        assert_eq!(parsed.knocks[0].user, "@carol:example.org");
        assert_eq!(parsed.knocks[0].name, "carol");
        assert_eq!(parsed.knocks[0].reason, None);
        assert_eq!(parsed.knocks[1].user, "@bob:example.org");
        assert_eq!(parsed.knocks[1].name, "Bob");
        assert_eq!(parsed.knocks[1].reason.as_deref(), Some("let me in"));
    }

    pub(in crate::matrix) struct ServerWorker {
        pub(in crate::matrix) root: std::path::PathBuf,
        pub(in crate::matrix) handle: crate::matrix::MatrixHandle,
        pub(in crate::matrix) events: crate::matrix::MatrixEventRx,
        pub(in crate::matrix) user_id: String,
    }

    impl ServerWorker {
        pub(in crate::matrix) async fn login(
            tag: &str,
            homeserver: &str,
            username: &str,
            password: &str,
        ) -> Self {
            let root = crate::matrix::test_folder(&format!("srv-{tag}"));
            let _ = std::fs::remove_dir_all(&root);
            let paths = Paths {
                config_dir: root.join("config"),
                data_dir: root.join("data"),
                log_dir: root.join("log"),
                runtime_dir: root.join("run"),
                profile: "it".into(),
            };
            paths.create_dirs().unwrap();
            let (handle, mut events) = spawn(paths);
            handle.send(MatrixCmd::LoginPassword {
                homeserver: homeserver.to_owned(),
                username: username.to_owned(),
                password: password.to_owned().into(),
            });
            let user_id = loop {
                match tokio::time::timeout(Duration::from_secs(60), events.recv())
                    .await
                    .expect("timed out logging in")
                    .expect("worker stopped")
                {
                    MatrixEvent::LoggedIn { user_id } => break user_id,
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            };
            Self {
                root,
                handle,
                events,
                user_id,
            }
        }

        pub(in crate::matrix) fn manage(&self, cmd: ManageCmd) {
            self.handle.send(MatrixCmd::Manage(cmd));
        }

        pub(in crate::matrix) async fn cleanup(mut self, room_ids: &[String]) {
            self.manage(ManageCmd::StopInfo);
            for room_id in room_ids {
                self.manage(ManageCmd::Leave {
                    room_id: room_id.clone(),
                });
                let _ = tokio::time::timeout(Duration::from_secs(15), async {
                    while let Some(ev) = self.events.recv().await {
                        if matches!(
                            ev,
                            MatrixEvent::Manage(ManageEvent::Left { room_id: id, .. })
                                if id == *room_id
                        ) {
                            break;
                        }
                    }
                })
                .await;
            }
            self.handle.send(MatrixCmd::Logout);
            let _ = tokio::time::timeout(Duration::from_secs(10), async {
                while let Some(ev) = self.events.recv().await {
                    if matches!(ev, MatrixEvent::NeedLogin { .. }) {
                        break;
                    }
                }
            })
            .await;
            self.handle.send(MatrixCmd::Shutdown);
            while self.events.recv().await.is_some() {}
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    pub(in crate::matrix) fn test_server_and_accounts() -> (String, String, String, String, String)
    {
        let hs = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let alice_user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let alice_pass =
            std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let bob_user = std::env::var("MATRIX_RAT_TEST_USER2").unwrap_or_else(|_| "bob".to_owned());
        let bob_pass =
            std::env::var("MATRIX_RAT_TEST_PASSWORD2").unwrap_or_else(|_| "bobpass".to_owned());
        (hs, alice_user, alice_pass, bob_user, bob_pass)
    }

    async fn wait_knocked(events: &mut crate::matrix::MatrixEventRx, wanted_req: u64) {
        loop {
            if let ManageEvent::Knocked { request, result } = next_manage(events).await
                && request == wanted_req
            {
                result.expect("knock failed");
                return;
            }
        }
    }

    /// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
    /// `MATRIX_RAT_TEST_PASSWORD`): Alice sets knock join rule, Bob previews
    /// and knocks with a reason, Alice sees the request and accepts it, and
    /// Bob joins the room.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn knock_room_bob_knocks_alice_sees_and_accepts() {
        use std::panic::AssertUnwindSafe;

        use futures::FutureExt;

        let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
        let mut alice = ServerWorker::login("knock-alice", &hs, &alice_user, &alice_pass).await;
        let mut bob = ServerWorker::login("knock-bob", &hs, &bob_user, &bob_pass).await;
        let mut cleanup_rooms = Vec::new();
        let bob_id = bob.user_id.clone();

        let outcome = AssertUnwindSafe(async {
            let tag = std::process::id();
            alice.manage(ManageCmd::Create {
                request: 1,
                name: format!("matrix-rat knock {tag}"),
                topic: None,
                alias: None,
                encrypted: false,
            });
            let room_id = opened(&mut alice.events).await.unwrap();
            cleanup_rooms.push(room_id.clone());

            alice.manage(ManageCmd::SetJoinRule {
                room_id: room_id.clone(),
                rule: RoomJoinRule::Knock,
                add: Vec::new(),
                remove: Vec::new(),
            });
            done(&mut alice.events, Change::JoinRule).await;

            alice.manage(ManageCmd::Info {
                room_id: room_id.clone(),
            });
            info(&mut alice.events, &room_id, |d| {
                d.join_rule == Some(RoomJoinRule::Knock)
            })
            .await;

            let server = alice
                .user_id
                .split_once(':')
                .map(|(_, s)| s.to_owned())
                .unwrap();
            bob.manage(ManageCmd::Preview {
                request: 10,
                target: room_id.clone(),
                via: vec![server.clone()],
            });
            let preview = loop {
                if let ManageEvent::Preview {
                    request: 10,
                    result,
                } = next_manage(&mut bob.events).await
                {
                    break result.expect("preview knock room");
                }
            };
            assert_eq!(
                preview.join_rule,
                super::super::directory::PreviewJoinRule::Knock
            );

            bob.manage(ManageCmd::Knock {
                request: 11,
                target: room_id.clone(),
                via: vec![server.clone()],
                reason: Some("let me in please".into()),
            });
            wait_knocked(&mut bob.events, 11).await;

            let details = info(&mut alice.events, &room_id, |d| {
                d.knock_requests.iter().any(|k| k.user_id == bob_id)
            })
            .await;
            let knock = details
                .knock_requests
                .iter()
                .find(|k| k.user_id == bob_id)
                .unwrap();
            assert_eq!(knock.reason.as_deref(), Some("let me in please"));

            alice.manage(ManageCmd::AcceptKnock {
                request: 13,
                room_id: room_id.clone(),
                user_id: bob_id.clone(),
                share: true,
                despite: None,
            });
            done(&mut alice.events, Change::AcceptKnock).await;

            bob.manage(ManageCmd::Join {
                request: 12,
                target: room_id.clone(),
                via: vec![server],
            });
            let joined = opened(&mut bob.events).await.unwrap();
            assert_eq!(joined, room_id);

            info(&mut alice.events, &room_id, |d| {
                d.joined == 2 && d.knock_requests.is_empty()
            })
            .await;
        })
        .catch_unwind()
        .await;

        bob.cleanup(&cleanup_rooms).await;
        alice.cleanup(&cleanup_rooms).await;
        if let Err(payload) = outcome {
            std::panic::resume_unwind(payload);
        }
    }

    /// A room picture from bytes in memory (the browser's, web phase 2 step 8): bytes
    /// that are no picture are refused by the worker too, a picture is set (the
    /// room's details show it, its content is what was given) and removed again.
    /// Setup as for the other end-to-end tests.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_room_picture_from_bytes_is_set_and_removed() {
        use std::panic::AssertUnwindSafe;

        use futures::FutureExt;
        use matrix_sdk::media::{MediaFormat, MediaRequestParameters};
        use matrix_sdk::ruma::OwnedMxcUri;
        use matrix_sdk::ruma::events::room::MediaSource;

        use crate::files::Source;

        let (hs, alice_user, alice_pass, _, _) = test_server_and_accounts();
        let mut alice = ServerWorker::login("picture-bytes", &hs, &alice_user, &alice_pass).await;
        let mut cleanup_rooms = Vec::new();
        let bytes = |name: &str, data: &[u8]| Source::Bytes {
            name: name.to_owned(),
            mime: "image/png".to_owned(),
            data: data.into(),
            video: None,
            small: None,
        };

        let outcome = AssertUnwindSafe(async {
            let tag = std::process::id();
            alice.manage(ManageCmd::Create {
                request: 1,
                name: format!("matrix-rat picture {tag}"),
                topic: None,
                alias: None,
                encrypted: false,
            });
            let room_id = opened(&mut alice.events).await.unwrap();
            cleanup_rooms.push(room_id.clone());

            // Called a picture, typed as one by the browser, and none: refused.
            alice.manage(ManageCmd::SetRoomAvatar {
                metadata: Metadata::Keep,
                room_id: room_id.clone(),
                source: bytes("crest.png", b"no picture at all"),
            });
            let refused = loop {
                if let ManageEvent::Done {
                    change: Change::RoomAvatar,
                    result,
                    ..
                } = next_manage(&mut alice.events).await
                {
                    break result.expect_err("bytes that are no picture were taken");
                }
            };
            assert_eq!(refused, "crest.png is not a supported image");

            let mut png = Vec::new();
            crate::images::demo_picture(48, 30)
                .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .unwrap();
            alice.manage(ManageCmd::SetRoomAvatar {
                metadata: Metadata::Keep,
                room_id: room_id.clone(),
                source: bytes("Pictures/crest.png", &png),
            });
            done(&mut alice.events, Change::RoomAvatar).await;
            alice.manage(ManageCmd::Info {
                room_id: room_id.clone(),
            });
            let details = info(&mut alice.events, &room_id, |d| d.avatar_url.is_some()).await;
            // What the server holds is what was given.
            let mxc = details.avatar_url.unwrap();
            let checker = matrix_sdk::Client::builder()
                .homeserver_url(&hs)
                .build()
                .await
                .unwrap();
            checker
                .matrix_auth()
                .login_username(&alice_user, &alice_pass)
                .initial_device_display_name("matrix-rat picture test")
                .send()
                .await
                .unwrap();
            let request = MediaRequestParameters {
                source: MediaSource::Plain(OwnedMxcUri::from(mxc)),
                format: MediaFormat::File,
            };
            let held = checker.media().get_media_content(&request, false).await;
            let _ = checker.logout().await;
            assert_eq!(held.expect("the room picture could not be fetched"), png);

            alice.manage(ManageCmd::RemoveRoomAvatar {
                room_id: room_id.clone(),
            });
            done(&mut alice.events, Change::RemoveRoomAvatar).await;
            info(&mut alice.events, &room_id, |d| d.avatar_url.is_none()).await;
        })
        .catch_unwind()
        .await;

        alice.cleanup(&cleanup_rooms).await;
        if let Err(payload) = outcome {
            std::panic::resume_unwind(payload);
        }
    }

    /// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
    /// `MATRIX_RAT_TEST_PASSWORD`): join-rule and history-visibility changes
    /// push live `ManageEvent::Info` updates to another joined member.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn room_settings_join_rule_and_history_sync_to_member() {
        use std::panic::AssertUnwindSafe;

        use futures::FutureExt;

        let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
        let mut alice = ServerWorker::login("sync-alice", &hs, &alice_user, &alice_pass).await;
        let mut bob = ServerWorker::login("sync-bob", &hs, &bob_user, &bob_pass).await;
        let mut cleanup_rooms = Vec::new();
        let bob_id = bob.user_id.clone();

        // Shown when the test fails: what bob saw of the room each time (no ids).
        let seen = |d: &RoomDetails| {
            eprintln!(
                "bob saw: in={} joined={} invited={} members={} loading={} error={} rule={:?} history={:?}",
                d.history_visibility.is_some(),
                d.joined,
                d.invited,
                d.members.len(),
                d.members_loading,
                d.members_error.is_some(),
                d.join_rule,
                d.history_visibility,
            );
        };
        let outcome = AssertUnwindSafe(async {
            let tag = std::process::id();
            alice.manage(ManageCmd::Create {
                request: 1,
                name: format!("matrix-rat settings sync {tag}"),
                topic: None,
                alias: None,
                encrypted: false,
            });
            let room_id = opened(&mut alice.events).await.unwrap();
            cleanup_rooms.push(room_id.clone());

            alice.manage(ManageCmd::Invite {
                request: 1,
                room_id: room_id.clone(),
                user_id: bob_id,
                share: true,
                despite: None,
            });
            done(&mut alice.events, Change::Invite).await;

            bob.manage(ManageCmd::Join {
                request: 2,
                target: room_id.clone(),
                via: Vec::new(),
            });
            assert_eq!(opened(&mut bob.events).await.unwrap(), room_id);

            bob.manage(ManageCmd::Info {
                room_id: room_id.clone(),
            });
            // Until a sync brings bob's join, his counts are (0, 0): the server's
            // member list answers that (see `MemberList::agrees`).
            info(&mut bob.events, &room_id, |d| {
                seen(d);
                d.joined == 2
            })
            .await;

            alice.manage(ManageCmd::SetJoinRule {
                room_id: room_id.clone(),
                rule: RoomJoinRule::Knock,
                add: Vec::new(),
                remove: Vec::new(),
            });
            done(&mut alice.events, Change::JoinRule).await;
            info(&mut bob.events, &room_id, |d| {
                seen(d);
                d.join_rule == Some(RoomJoinRule::Knock)
            })
            .await;

            alice.manage(ManageCmd::SetJoinRule {
                room_id: room_id.clone(),
                rule: RoomJoinRule::Public,
                add: Vec::new(),
                remove: Vec::new(),
            });
            done(&mut alice.events, Change::JoinRule).await;
            info(&mut bob.events, &room_id, |d| {
                seen(d);
                d.join_rule == Some(RoomJoinRule::Public)
            })
            .await;

            alice.manage(ManageCmd::SetHistoryVisibility {
                room_id: room_id.clone(),
                visibility: RoomHistory::Invited,
            });
            done(&mut alice.events, Change::HistoryVisibility).await;
            info(&mut bob.events, &room_id, |d| {
                seen(d);
                d.history_visibility == Some(RoomHistory::Invited)
            })
            .await;
        })
        .catch_unwind()
        .await;

        bob.cleanup(&cleanup_rooms).await;
        alice.cleanup(&cleanup_rooms).await;
        if let Err(payload) = outcome {
            std::panic::resume_unwind(payload);
        }
    }

    /// What the server says of the room's access, asked with `request`.
    async fn access(
        worker: &mut ServerWorker,
        request: u64,
        room_id: &str,
    ) -> (bool, RoomGuestAccess) {
        worker.manage(ManageCmd::Access {
            request,
            room_id: room_id.to_owned(),
        });
        loop {
            if let ManageEvent::Access {
                request: about,
                room_id: room,
                listed,
                guests,
            } = next_manage(&mut worker.events).await
                && about == request
            {
                assert_eq!(room, room_id);
                return (listed.unwrap(), guests.unwrap());
            }
        }
    }

    /// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
    /// `MATRIX_RAT_TEST_PASSWORD`): guest access is changed, and read back from the
    /// server, which the sync does not tell of.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn guest_access_is_changed_and_read_back() {
        use std::panic::AssertUnwindSafe;

        use futures::FutureExt;

        let (hs, alice_user, alice_pass, ..) = test_server_and_accounts();
        let mut alice = ServerWorker::login("guests", &hs, &alice_user, &alice_pass).await;
        let mut cleanup_rooms = Vec::new();
        let outcome = AssertUnwindSafe(async {
            alice.manage(ManageCmd::Create {
                request: 1,
                name: format!("matrix-rat guests {}", std::process::id()),
                topic: None,
                alias: None,
                encrypted: false,
            });
            let room_id = opened(&mut alice.events).await.unwrap();
            cleanup_rooms.push(room_id.clone());
            // A new room says something of its own: only the changes are looked at.
            for (request, guests) in [
                (2, RoomGuestAccess::Forbidden),
                (3, RoomGuestAccess::CanJoin),
                (4, RoomGuestAccess::Forbidden),
            ] {
                alice.manage(ManageCmd::SetGuestAccess {
                    room_id: room_id.clone(),
                    access: guests,
                });
                done(&mut alice.events, Change::GuestAccess(guests)).await;
                assert_eq!(access(&mut alice, request, &room_id).await.1, guests);
            }
        })
        .catch_unwind()
        .await;
        alice.cleanup(&cleanup_rooms).await;
        if let Err(payload) = outcome {
            std::panic::resume_unwind(payload);
        }
    }

    /// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
    /// `MATRIX_RAT_TEST_PASSWORD`): a room is put into the server's public directory,
    /// where another account finds it, and taken out again.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_room_is_listed_in_the_public_directory_and_taken_off() {
        use std::panic::AssertUnwindSafe;

        use futures::FutureExt;

        let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
        let mut alice = ServerWorker::login("listed-alice", &hs, &alice_user, &alice_pass).await;
        let mut bob = ServerWorker::login("listed-bob", &hs, &bob_user, &bob_pass).await;
        let mut cleanup_rooms = Vec::new();
        let outcome = AssertUnwindSafe(async {
            let name = format!("matrix-rat listing {}", std::process::id());
            alice.manage(ManageCmd::Create {
                request: 1,
                name: name.clone(),
                topic: None,
                alias: None,
                encrypted: false,
            });
            let room_id = opened(&mut alice.events).await.unwrap();
            cleanup_rooms.push(room_id.clone());
            assert!(!access(&mut alice, 2, &room_id).await.0);
            for (request, listed) in [(3, true), (4, false)] {
                alice.manage(ManageCmd::SetListed {
                    room_id: room_id.clone(),
                    listed,
                });
                done(&mut alice.events, Change::Listed(listed)).await;
                assert_eq!(access(&mut alice, request, &room_id).await.0, listed);
                // As someone else on the server finds it, or does not: the server's search
                // may take a moment to follow.
                let mut generation = request * 1000;
                tokio::time::timeout(Duration::from_secs(60), async {
                    loop {
                        generation += 1;
                        bob.handle.send(MatrixCmd::SearchDirectory {
                            generation,
                            query: name.clone(),
                            server: None,
                        });
                        let found = loop {
                            match bob.events.recv().await.expect("worker stopped") {
                                MatrixEvent::DirectoryResults(page)
                                    if page.generation == generation =>
                                {
                                    break page.rooms.iter().any(|room| room.room_id == room_id);
                                }
                                MatrixEvent::DirectoryError {
                                    generation: about,
                                    message,
                                } if about == generation => panic!("{message}"),
                                _ => {}
                            }
                        };
                        if found == listed {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(300)).await;
                    }
                })
                .await
                .expect("the directory did not follow");
            }
        })
        .catch_unwind()
        .await;
        bob.cleanup(&[]).await;
        alice.cleanup(&cleanup_rooms).await;
        if let Err(payload) = outcome {
            std::panic::resume_unwind(payload);
        }
    }

    /// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
    /// `MATRIX_RAT_TEST_PASSWORD`): a room that lets the members of a space in is
    /// joined by one of them without an invitation, which was refused before; and the
    /// space is taken out of the rule again.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_member_of_a_space_joins_a_room_that_lets_them_in() {
        use std::panic::AssertUnwindSafe;

        use futures::FutureExt;

        let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
        let mut alice = ServerWorker::login("spaces-alice", &hs, &alice_user, &alice_pass).await;
        let mut bob = ServerWorker::login("spaces-bob", &hs, &bob_user, &bob_pass).await;
        let mut cleanup_rooms = Vec::new();
        let bob_id = bob.user_id.clone();
        let outcome = AssertUnwindSafe(async {
            let tag = std::process::id();
            alice.manage(ManageCmd::CreateSpace {
                request: 1,
                name: format!("matrix-rat members {tag}"),
                topic: None,
                alias: None,
            });
            let space_id = loop {
                if let ManageEvent::SpaceCreated { result, .. } =
                    next_manage(&mut alice.events).await
                {
                    break result.unwrap();
                }
            };
            cleanup_rooms.push(space_id.clone());
            alice.manage(ManageCmd::Create {
                request: 2,
                name: format!("matrix-rat for members {tag}"),
                topic: None,
                alias: None,
                encrypted: false,
            });
            let room_id = opened(&mut alice.events).await.unwrap();
            cleanup_rooms.push(room_id.clone());

            alice.manage(ManageCmd::Invite {
                request: 1,
                room_id: space_id.clone(),
                user_id: bob_id,
                share: true,
                despite: None,
            });
            done(&mut alice.events, Change::Invite).await;
            let join = |request, target: &str| ManageCmd::Join {
                request,
                target: target.to_owned(),
                via: Vec::new(),
            };
            bob.manage(join(3, &space_id));
            assert_eq!(opened(&mut bob.events).await.as_ref(), Ok(&space_id));
            // In the space, and still not let into the room.
            bob.manage(join(4, &room_id));
            assert!(opened(&mut bob.events).await.is_err());

            alice.manage(ManageCmd::Info {
                room_id: room_id.clone(),
            });
            let before = info(&mut alice.events, &room_id, |d| {
                d.join_rule == Some(RoomJoinRule::Invite)
            })
            .await;
            assert_eq!(before.allow, RoomAllow::default());
            assert!(before.known_rules.is_some_and(|rules| rules.restricted));
            alice.manage(ManageCmd::SetJoinRule {
                room_id: room_id.clone(),
                rule: RoomJoinRule::Restricted,
                add: vec![space_id.clone()],
                remove: Vec::new(),
            });
            done(&mut alice.events, Change::JoinRule).await;
            let after = info(&mut alice.events, &room_id, |d| {
                d.join_rule == Some(RoomJoinRule::Restricted)
            })
            .await;
            assert_eq!(after.allow.spaces.len(), 1);
            assert_eq!(after.allow.spaces[0].id, space_id);
            assert!(after.allow.spaces[0].name.is_some());

            bob.manage(join(5, &room_id));
            assert_eq!(opened(&mut bob.events).await.as_ref(), Ok(&room_id));

            // Without the space the rule would name nobody.
            alice.manage(ManageCmd::SetJoinRule {
                room_id: room_id.clone(),
                rule: RoomJoinRule::Restricted,
                add: Vec::new(),
                remove: vec![space_id.clone()],
            });
            loop {
                if let ManageEvent::Done {
                    change: Change::JoinRule,
                    result,
                    ..
                } = next_manage(&mut alice.events).await
                {
                    assert_eq!(result, Err(crate::manage::NO_SPACE_CHOSEN.to_owned()));
                    break;
                }
            }
        })
        .catch_unwind()
        .await;
        bob.cleanup(&cleanup_rooms).await;
        alice.cleanup(&cleanup_rooms).await;
        if let Err(payload) = outcome {
            std::panic::resume_unwind(payload);
        }
    }

    /// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
    /// `MATRIX_RAT_TEST_PASSWORD`): enabling encryption on a fresh unencrypted
    /// room succeeds and updates `RoomDetails.encrypted` to `Some(true)`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn enabling_encryption_in_fresh_room() {
        use std::panic::AssertUnwindSafe;

        use futures::FutureExt;

        let (hs, alice_user, alice_pass, _, _) = test_server_and_accounts();
        let mut alice = ServerWorker::login("enc-alice", &hs, &alice_user, &alice_pass).await;
        let mut cleanup_rooms = Vec::new();

        let outcome = AssertUnwindSafe(async {
            let tag = std::process::id();
            alice.manage(ManageCmd::Create {
                request: 1,
                name: format!("matrix-rat enc {tag}"),
                topic: None,
                alias: None,
                encrypted: false,
            });
            let room_id = opened(&mut alice.events).await.unwrap();
            cleanup_rooms.push(room_id.clone());

            alice.manage(ManageCmd::Info {
                room_id: room_id.clone(),
            });
            let before = info(&mut alice.events, &room_id, |d| {
                d.encrypted == Some(false) && d.settings_power.can_encrypt
            })
            .await;
            assert_eq!(before.encrypted, Some(false));

            alice.manage(ManageCmd::EnableEncryption {
                room_id: room_id.clone(),
            });
            done(&mut alice.events, Change::EnableEncryption).await;

            let after = info(&mut alice.events, &room_id, |d| d.encrypted == Some(true)).await;
            assert_eq!(after.encrypted, Some(true));
        })
        .catch_unwind()
        .await;

        alice.cleanup(&cleanup_rooms).await;
        if let Err(payload) = outcome {
            std::panic::resume_unwind(payload);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn joined_ancestor_space_names_orders_dedups_and_skips_left() {
        use super::super::spaces::fake;
        use serde_json::json;

        const TOP: &str = "!top:localhost";
        const NEAR: &str = "!near:localhost";
        const DUP: &str = "!dup:localhost";
        const LEFT: &str = "!left:localhost";
        const CHILD: &str = "!child:localhost";

        let server = fake::Server::start(json!({
            "join": {
                TOP: fake::joined(true, vec![
                    fake::state("m.room.name", "", json!({ "name": "Top Org" })),
                    fake::state("m.space.child", NEAR, json!({ "via": ["localhost"] })),
                ]),
                NEAR: fake::joined(true, vec![
                    fake::state("m.room.name", "", json!({ "name": "Team Room\u{0007}" })),
                    fake::state("m.space.child", CHILD, json!({ "via": ["localhost"] })),
                ]),
                DUP: fake::joined(true, vec![
                    fake::state("m.room.name", "", json!({ "name": "Team Room" })),
                    fake::state("m.space.child", CHILD, json!({ "via": ["localhost"] })),
                ]),
                LEFT: fake::joined(true, vec![
                    fake::state("m.room.name", "", json!({ "name": "Left Space" })),
                    fake::state("m.space.child", CHILD, json!({ "via": ["localhost"] })),
                ]),
                CHILD: fake::joined(false, vec![]),
            }
        }))
        .await;
        let client = fake::client(&server).await;
        let space_service = SpaceService::new(client.clone()).await;
        let left = LeftRooms::default();
        left.mark(room_id!("!left:localhost"));

        let names = joined_ancestor_space_names(
            &client,
            &space_service,
            room_id!("!child:localhost"),
            &left,
        )
        .await;
        // Direct parent "Team Room" appears before ancestor "Top Org", duplicate
        // "Team Room" is collapsed, and the space marked left is omitted.
        assert_eq!(names, vec!["Team Room", "Top Org"]);
    }

    /// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
    /// `MATRIX_RAT_TEST_PASSWORD`): create a space and a child room, link the room
    /// under the space, and verify `ManageCmd::Info` reports the space in
    /// `RoomDetails.in_spaces`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn room_info_reports_joined_ancestor_spaces() {
        use std::panic::AssertUnwindSafe;

        use futures::FutureExt;

        let (hs, alice_user, alice_pass, _, _) = test_server_and_accounts();
        let mut alice = ServerWorker::login("spaces-alice", &hs, &alice_user, &alice_pass).await;
        let mut cleanup_rooms = Vec::new();

        let outcome = AssertUnwindSafe(async {
            let tag = std::process::id();
            let space_name = format!("matrix-rat info space {tag}");
            alice.manage(ManageCmd::CreateSpace {
                request: 1,
                name: space_name.clone(),
                topic: None,
                alias: None,
            });
            let space_id = loop {
                if let ManageEvent::SpaceCreated { request: 1, result } =
                    next_manage(&mut alice.events).await
                {
                    break result.expect("create space");
                }
            };
            cleanup_rooms.push(space_id.clone());

            // Wait until the sync brings the newly created space into the local store
            // so `EditSpace` sees `is_space() == true` and `RoomState::Joined`.
            alice.manage(ManageCmd::Info {
                room_id: space_id.clone(),
            });
            info(&mut alice.events, &space_id, |d| {
                d.space.is_some() && d.joined == 1
            })
            .await;

            alice.manage(ManageCmd::Create {
                request: 2,
                name: format!("matrix-rat info child {tag}"),
                topic: None,
                alias: None,
                encrypted: false,
            });
            let child_id = opened(&mut alice.events).await.unwrap();
            cleanup_rooms.push(child_id.clone());

            alice.manage(ManageCmd::Info {
                room_id: child_id.clone(),
            });
            let initial = info(&mut alice.events, &child_id, |d| d.joined == 1).await;
            assert!(initial.in_spaces.is_empty(), "{:?}", initial.in_spaces);

            alice.manage(ManageCmd::EditSpace {
                request: 3,
                space_id: space_id.clone(),
                child_id: child_id.clone(),
                edit: SpaceEdit::Add,
            });
            loop {
                if let ManageEvent::SpaceEdited {
                    request: 3, result, ..
                } = next_manage(&mut alice.events).await
                {
                    result.expect("add child to space");
                    break;
                }
            }

            let linked = info(&mut alice.events, &child_id, |d| {
                d.in_spaces.iter().any(|s| s == &space_name)
            })
            .await;
            assert_eq!(linked.in_spaces, vec![space_name]);
        })
        .catch_unwind()
        .await;

        alice.cleanup(&cleanup_rooms).await;
        if let Err(payload) = outcome {
            std::panic::resume_unwind(payload);
        }
    }

    /// The answer to the request numbered `wanted` that opens a room.
    async fn answer(
        events: &mut crate::matrix::MatrixEventRx,
        wanted: u64,
    ) -> Result<String, String> {
        loop {
            if let ManageEvent::Opened { request, result } = next_manage(events).await
                && request == wanted
            {
                return result;
            }
        }
    }

    /// The first room list that is `ready`.
    async fn rooms_until(
        events: &mut crate::matrix::MatrixEventRx,
        ready: impl Fn(&[crate::matrix::RoomSummary]) -> bool,
    ) -> Vec<crate::matrix::RoomSummary> {
        let wait = async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Rooms(rooms) if ready(&rooms) => return rooms,
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(60), wait)
            .await
            .expect("timed out waiting for the room list")
    }

    /// The rooms of `rooms` the app leaves out of its list as replaced.
    fn left_out(rooms: &[crate::matrix::RoomSummary]) -> std::collections::HashSet<String> {
        crate::replaced::superseded(rooms.iter().map(|room| {
            let joined = !matches!(
                room.category,
                crate::matrix::RoomCategory::Invite | crate::matrix::RoomCategory::Knock
            );
            (room.id.as_str(), &room.lineage, joined)
        }))
    }

    /// Replaced rooms end to end (setup as for the other end-to-end tests): Alice makes
    /// a public room and Bob joins it; Bob may not upgrade it, Alice does. Bob's old
    /// room then says where it continues (the banner, with its button), and stays in
    /// his list until "Go to new room" joins him to the new room, which leads back.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn an_upgraded_room_is_followed_into_its_new_room() {
        use std::panic::AssertUnwindSafe;

        use futures::FutureExt;

        let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
        let mut alice = ServerWorker::login("upgrade-alice", &hs, &alice_user, &alice_pass).await;
        let mut bob = ServerWorker::login("upgrade-bob", &hs, &bob_user, &bob_pass).await;
        let mut cleanup_rooms = Vec::new();

        let outcome = AssertUnwindSafe(async {
            let tag = std::process::id();
            alice.manage(ManageCmd::Create {
                request: 1,
                name: format!("matrix-rat upgrade {tag}"),
                topic: None,
                alias: None,
                encrypted: false,
            });
            let old = opened(&mut alice.events).await.unwrap();
            cleanup_rooms.push(old.clone());
            alice.manage(ManageCmd::SetJoinRule {
                room_id: old.clone(),
                rule: RoomJoinRule::Public,
                add: Vec::new(),
                remove: Vec::new(),
            });
            done(&mut alice.events, Change::JoinRule).await;
            let server = alice
                .user_id
                .split_once(':')
                .map(|(_, s)| s.to_owned())
                .unwrap();
            bob.manage(ManageCmd::Join {
                request: 2,
                target: old.clone(),
                via: vec![server],
            });
            assert_eq!(opened(&mut bob.events).await.unwrap(), old);

            // Bob may not close the room. Just after his join his client may not have
            // the room's permissions yet: that is said, and asked again until they are
            // there, so that what is checked is his rights, not the timing.
            let mut request = 100;
            let refused = loop {
                bob.manage(ManageCmd::Upgrade {
                    request,
                    room_id: old.clone(),
                });
                match answer(&mut bob.events, request).await {
                    Err(err) if err == crate::manage::PERMISSIONS_NOT_YET && request < 130 => {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        request += 1;
                    }
                    other => break other,
                }
            };
            assert_eq!(refused, Err(crate::manage::NO_UPGRADE_RIGHTS.to_owned()));

            // Alice may. (Whether a new room is bridged may still be looked up, and her
            // client may not have the room's permissions yet either.)
            let mut request = 10;
            let new = loop {
                alice.manage(ManageCmd::Upgrade {
                    request,
                    room_id: old.clone(),
                });
                match answer(&mut alice.events, request).await {
                    Ok(new) => break new,
                    Err(err)
                        if (err.contains("still looking")
                            || err == crate::manage::PERMISSIONS_NOT_YET)
                            && request < 20 =>
                    {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        request += 1;
                    }
                    Err(err) => panic!("{err}"),
                }
            };
            cleanup_rooms.push(new.clone());
            assert_ne!(new, old);

            // Bob's list: the old room says where it continues, and stays while he
            // is not in the new one.
            let rooms = rooms_until(&mut bob.events, |rooms| {
                rooms
                    .iter()
                    .any(|r| r.id == old && r.lineage.successor.as_deref() == Some(new.as_str()))
            })
            .await;
            let summary = rooms.iter().find(|r| r.id == old).unwrap();
            assert!(summary.lineage.tombstoned);
            let (text, go) = crate::replaced::banner(&summary.lineage, None).unwrap();
            assert!(text.contains("continues in"), "{text}");
            assert!(go);
            assert!(!left_out(&rooms).contains(&old));

            // Closed once: not again (once Alice's client knows it is closed).
            rooms_until(&mut alice.events, |rooms| {
                rooms.iter().any(|r| r.id == old && r.lineage.tombstoned)
            })
            .await;
            alice.manage(ManageCmd::Upgrade {
                request: 21,
                room_id: old.clone(),
            });
            assert_eq!(
                answer(&mut alice.events, 21).await,
                Err(crate::manage::UPGRADED_ALREADY.to_owned())
            );

            // "Go to new room": Bob joins it; then the old room leaves his list, and
            // the new one leads back.
            bob.manage(ManageCmd::FollowTombstone {
                request: 30,
                room_id: old.clone(),
            });
            assert_eq!(answer(&mut bob.events, 30).await, Ok(new.clone()));
            let rooms = rooms_until(&mut bob.events, |rooms| {
                rooms.iter().any(|r| {
                    r.id == new
                        && !matches!(r.category, crate::matrix::RoomCategory::Invite)
                        && r.lineage.predecessor.as_deref() == Some(old.as_str())
                })
            })
            .await;
            assert!(left_out(&rooms).contains(&old));
            let summary = rooms.iter().find(|r| r.id == new).unwrap();
            assert!(!summary.lineage.tombstoned);
            assert!(!summary.lineage.predecessor_via.is_empty());
        })
        .catch_unwind()
        .await;

        bob.cleanup(&cleanup_rooms).await;
        alice.cleanup(&cleanup_rooms).await;
        if let Err(payload) = outcome {
            std::panic::resume_unwind(payload);
        }
    }
}
