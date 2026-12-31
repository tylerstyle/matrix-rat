//! What the user may do in a room, as its power levels say. The worker reads them
//! (`matrix/manage/watching.rs`) when the room is opened or when they change; until then nothing is
//! known ([`RoomPower::levels_known`]).

use std::collections::HashMap;
use std::fmt;

/// Effective moderation and state permissions derived from the room's power levels.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RoomPower {
    /// The room's power levels are here. Until then (just joined, or not opened yet) the rest
    /// says nothing, least of all that something is not allowed: see [`super::Room::refusal`].
    pub levels_known: bool,
    pub own_level: i64,
    pub own_is_creator: bool,
    pub can_redact_other: bool,
    pub can_ban: bool,
    pub can_unban: bool,
    pub can_kick: bool,
    pub can_pin: bool,
    pub can_change_roles: bool,
    pub can_invite: bool,
    /// May change the room's name (`m.room.name`).
    pub can_rename: bool,
    /// May change the room's topic (`m.room.topic`).
    pub can_set_topic: bool,
    pub users_default: i64,
    pub creators: Vec<String>,
    pub member_levels: HashMap<String, i64>,
}

impl RoomPower {
    /// Whether an invitation is refused before its form opens: only where it is known that the
    /// user may not invite anybody. A room's permissions come when it is opened or when they
    /// change, so for one that was not opened yet "try again in a moment" could stand for
    /// good: there the form opens, and the server decides.
    pub fn may_not_invite(&self) -> bool {
        self.levels_known && !self.can_invite
    }

    pub fn is_creator(&self, user_id: &str) -> bool {
        self.creators.iter().any(|c| c == user_id)
    }

    pub fn user_level(&self, user_id: &str) -> i64 {
        self.member_levels
            .get(user_id)
            .copied()
            .unwrap_or(self.users_default)
    }

    /// Whether the current user strictly outranks `target_user_id`.
    pub fn outranks(&self, target_user_id: &str) -> bool {
        if self.is_creator(target_user_id) {
            return false;
        }
        if self.own_is_creator {
            return true;
        }
        self.own_level > self.user_level(target_user_id)
    }

    /// Whether the current user can ban `target_user_id` right now.
    pub fn can_ban_user(&self, own_user_id: Option<&str>, target_user_id: &str) -> bool {
        self.can_ban && own_user_id != Some(target_user_id) && self.outranks(target_user_id)
    }

    /// Whether the current user can remove `target_user_id` from the room right now.
    pub fn can_kick_user(&self, own_user_id: Option<&str>, target_user_id: &str) -> bool {
        self.can_kick && own_user_id != Some(target_user_id) && self.outranks(target_user_id)
    }

    /// Whether the current user can lift the ban on `target_user_id` right now.
    pub fn can_unban_user(&self, own_user_id: Option<&str>, target_user_id: &str) -> bool {
        self.can_unban && own_user_id != Some(target_user_id) && self.outranks(target_user_id)
    }

    /// Whether the current user can change the role of `target_user_id` right now, their own
    /// too. (The room's default level is nobody's to outrank: whoever has no level of their own
    /// can be given one.)
    pub fn can_change_role_of(&self, own_user_id: Option<&str>, target_user_id: &str) -> bool {
        let outranks = |level: &i64| self.own_is_creator || self.own_level > *level;
        self.can_change_roles
            && !self.is_creator(target_user_id)
            && (own_user_id == Some(target_user_id)
                || (self.member_levels.get(target_user_id)).is_none_or(outranks))
    }
}

/// Counts and flags only: never puts user IDs in logs.
impl fmt::Debug for RoomPower {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RoomPower")
            .field("levels_known", &self.levels_known)
            .field("own_level", &self.own_level)
            .field("own_is_creator", &self.own_is_creator)
            .field("can_redact_other", &self.can_redact_other)
            .field("can_ban", &self.can_ban)
            .field("can_unban", &self.can_unban)
            .field("can_kick", &self.can_kick)
            .field("can_pin", &self.can_pin)
            .field("can_change_roles", &self.can_change_roles)
            .field("can_invite", &self.can_invite)
            .field("can_rename", &self.can_rename)
            .field("can_set_topic", &self.can_set_topic)
            .field("users_default", &self.users_default)
            .field("creators", &self.creators.len())
            .field("member_levels", &self.member_levels.len())
            .finish()
    }
}
