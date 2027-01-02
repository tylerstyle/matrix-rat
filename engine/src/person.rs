//! What may be done to a person in a room, decided once: for Room info, user info, the menu of
//! a message and the commands. Here stands what a step needs, what it leads to before anything
//! is sent, what is said where it cannot be done, and what is sent. (Where it is pressed, and
//! whether that was the answer to a question, is for the app: `crate::app::person`.)

use crate::manage::{BanPrompt, Confirm, OnTop, PERMISSIONS_NOT_YET, RoleChooser};
use crate::matrix::{ManageCmd, MatrixCmd, MemberRole, RoomKnockRequest, RoomMember};
use crate::model::Room;
use crate::not_yet::UNREACHED;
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

    /// Somebody who is only named, by a command or as the sender of a message: what they are in
    /// the room is not known here.
    pub fn in_room(room: &Room, own: Option<&str>, user_id: &str, name: String) -> Self {
        let power = &room.power;
        let creator = power.is_creator(user_id);
        Self {
            user_id: user_id.to_owned(),
            name,
            own: own == Some(user_id),
            creator,
            level: match creator {
                true => i64::MAX,
                false => power.user_level(user_id),
            },
            standing: None,
            may: May {
                remove: power.can_kick_user(own, user_id),
                ban: power.can_ban_user(own, user_id),
                unban: power.can_unban_user(own, user_id),
                role: power.can_change_role_of(own, user_id),
                accept: false,
            },
            // (Where we are not in the room, there are none on their way.)
            levels_known: power.levels_known || room.is_pending(),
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
        Unban | Accept => Some("That is you.".to_owned()),
        Role => None,
    };
    if ours.is_some() {
        return ours;
    }
    // Whoever is only named is told apart by their name, and need not be a member.
    let whom = |here: &str| match who.standing {
        Some(_) => here.to_owned(),
        None => format!("{} here", who.name),
    };
    let (may, not_allowed) = match step {
        // (That is about our account, not about the room.)
        Ignore | Unignore => return None,
        Ban if who.standing == Some(Standing::Banned) => {
            return Some("This user is already banned.".to_owned());
        }
        Role if who.creator => {
            return Some("The creator of a room has no role to change.".to_owned());
        }
        Remove => (who.may.remove, format!("remove {}", whom("this member"))),
        Ban => (who.may.ban, format!("ban {}", whom("this member"))),
        BanKnock => (who.may.ban, format!("ban {}", whom("this user"))),
        Unban => (who.may.unban, format!("unban {}", whom("this user"))),
        Role => (who.may.role, "change this member's role".to_owned()),
        Accept => (who.may.accept, "accept this request".to_owned()),
        Decline => (who.may.remove, "decline this request".to_owned()),
    };
    if !who.levels_known {
        Some(PERMISSIONS_NOT_YET.to_owned())
    } else if may {
        None
    } else {
        Some(format!("You are not allowed to {not_allowed}."))
    }
}

/// A [`refusal`] as a notice: without the full stop, but where it is two sentences. (Those are
/// known: a full stop within may also be one of somebody's name.)
pub fn as_notice(refusal: String) -> String {
    let two = [PERMISSIONS_NOT_YET, UNREACHED].contains(&refusal.as_str());
    match refusal.strip_suffix('.') {
        Some(alone) if !two => alone.to_owned(),
        _ => refusal,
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

impl Doing {
    /// The step it is the end of.
    pub fn step(self) -> PersonStep {
        match self {
            Self::Remove => PersonStep::Remove,
            Self::Ban => PersonStep::Ban,
            Self::BanKnock => PersonStep::BanKnock,
            Self::Unban => PersonStep::Unban,
            Self::Role(_) => PersonStep::Role,
            Self::Accept => PersonStep::Accept,
            Self::Decline => PersonStep::Decline,
            Self::Ignore(true) => PersonStep::Ignore,
            Self::Ignore(false) => PersonStep::Unignore,
        }
    }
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

/// Closes the reason that is typed for somebody, or the list of roles that is open for them,
/// where that is for nothing now: they are gone, it may not be done any more, or whether it may
/// is not known. The list closes also where it is not the one that would open now: see
/// [`RoleChooser::follow`]. Gives what to say of it. `who`: somebody as they are now, `None` if
/// they are gone; `own`: what we are now.
pub fn follow(
    on_top: &mut OnTop,
    own: Own,
    who: impl Fn(PersonStep, &str) -> Option<Person>,
) -> Option<String> {
    let still = |step, user_id: &str, what: &str| match who(step, user_id) {
        Some(who) if !who.levels_known => Err(PERMISSIONS_NOT_YET.to_owned()),
        Some(who) if refusal(step, &who, "").is_none() => Ok(who),
        _ => Err(format!("You are no longer allowed to {what}.")),
    };
    let why = match on_top {
        OnTop::Reason(prompt) => {
            let (step, what) = match prompt.knock {
                true => (PersonStep::BanKnock, "ban this user"),
                false => (PersonStep::Ban, "ban this member"),
            };
            still(step, &prompt.user_id, what).err()
        }
        OnTop::Roles(chooser) => {
            match still(PersonStep::Role, &chooser.user_id, "change this role") {
                Ok(who) => chooser.follow(&who, own),
                Err(why) => Some(why),
            }
        }
        OnTop::Nothing | OnTop::Field(..) | OnTop::Page(_) => None,
    };
    if why.is_some() {
        *on_top = OnTop::Nothing;
    }
    why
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
        Doing::Ignore(true) => {
            return (MatrixCmd::IgnoreUser { request, user_id }, "Ignoring…");
        }
        Doing::Ignore(false) => {
            return (MatrixCmd::UnignoreUser { request, user_id }, "Unignoring…");
        }
    };
    (MatrixCmd::Manage(command), busy)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bob() -> Person {
        Person::from_member(
            &RoomMember {
                user_id: "@bob:example.org".into(),
                name: "Bob".into(),
                removable: true,
                bannable: true,
                role_editable: true,
                ..RoomMember::default()
            },
            true,
        )
    }

    /// Below everybody else there is no role that we could give.
    #[test]
    fn a_list_with_no_role_in_it_does_not_open() {
        let own = |level| Own {
            level,
            ..Own::default()
        };
        let opens = |level| match first(PersonStep::Role, &bob(), own(level), "") {
            Ok(First::Roles(roles)) => Ok(roles.options.len()),
            Ok(other) => panic!("{other:?}"),
            Err(why) => Err(why),
        };
        assert_eq!(opens(0), Ok(1));
        let why = "You are not allowed to change this member's role.";
        assert_eq!(opens(-1), Err(why.to_owned()));
    }

    #[test]
    fn a_refusal_as_a_notice_has_no_full_stop_of_its_own() {
        let mut who = Person {
            standing: None,
            may: May::default(),
            ..bob()
        };
        let told = |who: &Person| as_notice(refusal(PersonStep::Ban, who, "/leave").unwrap());
        assert_eq!(told(&who), "You are not allowed to ban Bob here");
        who.name = "Bob Jr.".into();
        assert_eq!(told(&who), "You are not allowed to ban Bob Jr. here");
        who.levels_known = false;
        assert_eq!(told(&who), PERMISSIONS_NOT_YET);
        // Two sentences keep theirs, but not one in which a name has one.
        assert_eq!(as_notice(UNREACHED.to_owned()), UNREACHED);
        (who.name, who.levels_known) = ("Dr. Bob".into(), true);
        assert_eq!(told(&who), "You are not allowed to ban Dr. Bob here");
    }

    #[test]
    fn a_reason_of_blanks_is_none() {
        assert_eq!(reason("  \t "), None);
        assert_eq!(reason(" too\nloud "), Some("too loud".to_owned()));
    }

    #[test]
    fn a_step_prints_nobody() {
        let own = Own {
            level: 100,
            ..Own::default()
        };
        let steps = [PersonStep::Remove, PersonStep::Ban, PersonStep::Role];
        let printed = format!(
            "{:?} {:?}",
            bob(),
            steps.map(|it| first(it, &bob(), own, ""))
        );
        assert!(!printed.to_lowercase().contains("bob"), "{printed}");
        assert!(!printed.contains("example.org"), "{printed}");
    }
}
