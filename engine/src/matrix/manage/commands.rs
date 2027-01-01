//! What the app can ask the worker to do with rooms and the people in them, and what comes back:
//! the commands, the changes they name, and the events that answer them.
//!
//! How they are carried out is in `actions.rs` and in the `Manager`; what an answer says about a
//! room is in `details.rs`.

use super::details::{NotifyLevel, PermissionsEdit, RoomDetails, RoomHistory, RoomJoinRule};
use crate::matrix::access::RoomGuestAccess;
use crate::matrix::invite::{Doubt, InviteFailed, PastMessages, PastShared};
use crate::matrix::spaces::SpaceEdit;
use crate::picture_metadata::Metadata;
use crate::way_out::WayOut;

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
    pub(in crate::matrix) fn shown(&self, ids: bool) -> String {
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
        result: Result<Box<crate::matrix::directory::RoomPreview>, crate::matrix::NoPreview>,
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
