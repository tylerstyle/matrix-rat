//! What may be done to a person in a room, decided once: for Room info, user info, the menu of
//! a message and the commands. Here stands what a step needs, what it leads to before anything
//! is sent, what is said where it cannot be done, and what is sent. (Where it is pressed, and
//! whether that was the answer to a question, is for the app: `crate::app::person`.)

use crate::manage::{BanPrompt, Confirm, PERMISSIONS_NOT_YET, RoleChooser};
use crate::matrix::{ManageCmd, MatrixCmd, MemberRole, RoomKnockRequest, RoomMember};
use crate::text::sanitize_line;

/// Something to do to somebody.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersonStep {
    Remove,
    Ban,
    Unban,
    Role,
    /// Let somebody in who asked to join.
    Accept,
    Decline,
    /// Ban somebody who asked to join.
    BanKnock,
    /// About our account, not about a room.
    Ignore,
    Unignore,
}

/// What somebody is in the room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    Member,
    Invited,
    Banned,
    /// They asked to join.
    Asks,
}

/// What we may do to somebody by the room's permissions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct May {
    pub remove: bool,
    pub ban: bool,
    pub unban: bool,
    pub role: bool,
    pub accept: bool,
}

/// What we are in the room ourselves, for the roles that we can give there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Own {
    /// A creator above all levels.
    pub creator: bool,
    pub level: i64,
    /// How many admins the room has.
    pub admins: usize,
}

/// Somebody a step is about, as far as they are known.
#[derive(Clone, PartialEq, Eq)]
pub struct Person {
    pub user_id: String,
    /// What they are called in a question or a heading.
    pub name: String,
    pub own: bool,
    /// A creator above all levels, whose role nobody can change.
    pub creator: bool,
    pub level: i64,
    /// `None`: not known, as for whoever a command names.
    pub standing: Option<Standing>,
    pub may: May,
    /// The room's permissions are here. Until then `may` goes by the defaults, and says nothing.
    pub levels_known: bool,
}

/// Hand-written: who it is stays out of logs.
impl std::fmt::Debug for Person {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Person")
            .field("own", &self.own)
            .field("creator", &self.creator)
            .field("level", &self.level)
            .field("standing", &self.standing)
            .field("may", &self.may)
            .field("levels_known", &self.levels_known)
            .finish_non_exhaustive()
    }
}

impl Person {
    /// Somebody who is in the room, invited or banned, by what the worker says of them.
    pub fn from_member(member: &RoomMember, levels_known: bool) -> Self {
        Self {
            user_id: member.user_id.clone(),
            name: label(&member.name, &member.user_id),
            own: member.own,
            creator: member.role == MemberRole::Owner,
            level: member.power_level,
            standing: Some(if member.banned {
                Standing::Banned
            } else if member.invited {
                Standing::Invited
            } else {
                Standing::Member
            }),
            may: May {
                remove: member.removable,
                ban: member.bannable,
                unban: member.unbannable,
                role: member.role_editable,
                accept: false,
            },
            levels_known,
        }
    }

    /// Somebody who asked to join.
    pub fn from_knock(request: &RoomKnockRequest, levels_known: bool) -> Self {
        Self {
            user_id: request.user_id.clone(),
            name: label(&request.name, &request.user_id),
            own: false,
            creator: false,
            level: 0,
            standing: Some(Standing::Asks),
            may: May {
                remove: request.declinable,
                ban: request.bannable,
                accept: request.acceptable,
                ..May::default()
            },
            levels_known,
        }
    }

    /// Somebody who is not in the room, or of whom nothing is known there: only what is about
    /// our account can be done to them.
    pub fn outside(user_id: &str, name: String, own: bool) -> Self {
        Self {
            user_id: user_id.to_owned(),
            name,
            own,
            creator: false,
            level: 0,
            standing: None,
            may: May::default(),
            levels_known: true,
        }
    }
}

/// What somebody is called: their name, or their ID where they have none.
fn label(name: &str, user_id: &str) -> String {
    if name.is_empty() {
        user_id.to_owned()
    } else {
        sanitize_line(name)
    }
}

/// Why `step` cannot be done to somebody, if it cannot: in the same words wherever it was asked
/// for. `leave` is the way out for whoever is about to remove themselves, as it is called there.
pub fn refusal(step: PersonStep, who: &Person, leave: &str) -> Option<String> {
    use PersonStep::{Accept, Ban, BanKnock, Decline, Ignore, Remove, Role, Unban, Unignore};
    let ours = match step {
        _ if !who.own => None,
        Remove | Decline => Some(format!("To go yourself, use {leave}.")),
        Ban | BanKnock => Some("You cannot ban yourself.".to_owned()),
        Ignore | Unignore => Some("You cannot ignore your own account.".to_owned()),
        Role | Unban | Accept => None,
    };
    if ours.is_some() {
        return ours;
    }
    let (may, not_allowed) = match step {
        // (That is about our account, not about the room.)
        Ignore | Unignore => return None,
        Ban if who.standing == Some(Standing::Banned) => {
            return Some("This user is already banned.".to_owned());
        }
        Remove => (who.may.remove, "remove this member"),
        Ban => (who.may.ban, "ban this member"),
        BanKnock => (who.may.ban, "ban this user"),
        Unban => (who.may.unban, "unban this user"),
        Role => (who.may.role, "change this member's role"),
        Accept => (who.may.accept, "accept this request"),
        Decline => (who.may.remove, "decline this request"),
    };
    if !who.levels_known {
        Some(PERMISSIONS_NOT_YET.to_owned())
    } else if may {
        None
    } else {
        Some(format!("You are not allowed to {not_allowed}."))
    }
}

/// What is done to somebody in the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Doing {
    Remove,
    Ban,
    BanKnock,
    Unban,
    /// The level they get.
    Role(i64),
    Accept,
    Decline,
    /// Ignore them, or no longer.
    Ignore(bool),
}

/// What the first press of a step leads to.
#[derive(Clone)]
pub enum First {
    /// It is asked whether to do it: another press does it.
    Asks(Confirm, Doing),
    /// The reason is typed first.
    Reason(BanPrompt),
    /// The role is chosen first.
    Roles(RoleChooser),
    /// It is done.
    Does(Doing),
}

/// Hand-written: whom it is about stays out of logs.
impl std::fmt::Debug for First {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Asks(question, doing) => write!(f, "First::Asks({question:?}, {doing:?})"),
            Self::Reason(_) => f.write_str("First::Reason"),
            Self::Roles(_) => f.write_str("First::Roles"),
            Self::Does(doing) => write!(f, "First::Does({doing:?})"),
        }
    }
}

/// What a press of `step` leads to, or why it cannot be done (see [`refusal`]).
pub fn first(step: PersonStep, who: &Person, own: Own, leave: &str) -> Result<First, String> {
    if let Some(why) = refusal(step, who, leave) {
        return Err(why);
    }
    let id = || who.user_id.clone();
    Ok(match step {
        PersonStep::Remove => First::Asks(Confirm::Remove(id()), Doing::Remove),
        PersonStep::Unban => First::Asks(Confirm::Unban(id()), Doing::Unban),
        PersonStep::Decline => First::Asks(Confirm::DeclineKnock(id()), Doing::Decline),
        PersonStep::Ignore => First::Asks(Confirm::Ignore(id()), Doing::Ignore(true)),
        PersonStep::Unignore => First::Asks(Confirm::Unignore(id()), Doing::Ignore(false)),
        PersonStep::Accept => First::Does(Doing::Accept),
        PersonStep::Ban => First::Reason(BanPrompt::new(id(), who.name.clone())),
        PersonStep::BanKnock => First::Reason(BanPrompt::for_knock(id(), who.name.clone())),
        PersonStep::Role => {
            let roles = RoleChooser::new(who, own);
            if roles.options.is_empty() {
                return Err("You are not allowed to change this member's role.".to_owned());
            }
            First::Roles(roles)
        }
    })
}

/// What was typed as a reason, as it is sent.
pub fn reason(typed: &str) -> Option<String> {
    let reason = sanitize_line(typed).trim().to_owned();
    (!reason.is_empty()).then_some(reason)
}

/// The command for the worker, and what the window says while it waits for the answer.
/// `typed`: the reason, where there can be one.
pub fn send(
    doing: Doing,
    request: u64,
    room_id: String,
    user_id: String,
    typed: &str,
) -> (MatrixCmd, &'static str) {
    let reason = reason(typed);
    let (command, busy) = match doing {
        Doing::Remove => (
            ManageCmd::Kick {
                request,
                room_id,
                user_id,
                reason,
            },
            "Removing…",
        ),
        Doing::Ban => (
            ManageCmd::Ban {
                request,
                room_id,
                user_id,
                reason,
            },
            "Banning…",
        ),
        Doing::BanKnock => (
            ManageCmd::BanKnock {
                request,
                room_id,
                user_id,
                reason,
            },
            "Banning…",
        ),
        Doing::Unban => (
            ManageCmd::Unban {
                request,
                room_id,
                user_id,
                reason,
            },
            "Unbanning…",
        ),
        Doing::Role(level) => (
            ManageCmd::SetRole {
                request,
                room_id,
                user_id,
                level,
            },
            "Updating role…",
        ),
        Doing::Accept => (
            ManageCmd::AcceptKnock {
                request,
                room_id,
                user_id,
                share: true,
                despite: None,
            },
            "Accepting…",
        ),
        Doing::Decline => (
            ManageCmd::DeclineKnock {
                request,
                room_id,
                user_id,
            },
            "Declining…",
        ),
        Doing::Ignore(true) => return (MatrixCmd::IgnoreUser { user_id }, "Ignoring…"),
        Doing::Ignore(false) => return (MatrixCmd::UnignoreUser { user_id }, "Unignoring…"),
    };
    (MatrixCmd::Manage(command), busy)
}
