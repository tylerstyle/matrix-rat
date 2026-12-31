//! What is asked about a person in a room: the reason for a ban, and which role they get, with what
//! is asked again before some of the roles are given. Also what a role is called.
//!
//! What may be done to somebody at all is decided in `person.rs`; how these questions look is in
//! `ui/moderation.rs`.

use crate::lineedit::LineEdit;
use crate::matrix::MemberRole;
use crate::person::{Own, Person};

/// Inline reason prompt for banning the selected member or knocker inside room info.
#[derive(Clone)]
pub struct BanPrompt {
    pub user_id: String,
    pub name: String,
    pub reason: LineEdit,
    pub knock: bool,
}

impl BanPrompt {
    pub fn new(user_id: String, name: String) -> Self {
        Self {
            user_id,
            name,
            reason: LineEdit::new().with_max_bytes(256),
            knock: false,
        }
    }

    pub fn for_knock(user_id: String, name: String) -> Self {
        Self {
            knock: true,
            ..Self::new(user_id, name)
        }
    }
}

impl std::fmt::Debug for BanPrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BanPrompt({} reason bytes)", self.reason.as_str().len())
    }
}

/// Inline role picker for a member row (`Admin` / `Moderator` / `Default`, and the level they
/// have where it is none of these).
#[derive(Clone)]
pub struct RoleChooser {
    pub user_id: String,
    pub name: String,
    pub current_level: i64,
    pub is_self: bool,
    /// What we are in the room ourselves.
    pub own: Own,
    pub options: Vec<(i64, &'static str)>,
    pub selected: usize,
    /// First line of the options shown, where not all of them fit (as of the last draw).
    pub scroll: usize,
}

impl std::fmt::Debug for RoleChooser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "RoleChooser(current: {}, self: {}, admins: {})",
            self.current_level, self.is_self, self.own.admins
        )
    }
}

/// Said where a list of roles does not offer what can be given now.
pub const OTHER_ROLES: &str = "The roles that you can give have changed.";

impl RoleChooser {
    pub fn new(who: &Person, own: Own) -> Self {
        let roles = [(100, "Admin"), (50, "Moderator"), (0, "Default")];
        let mut options: Vec<(i64, &'static str)> = roles
            .into_iter()
            .filter(|(lvl, _)| own.creator || own.level >= *lvl)
            .collect();
        // The level they have is always one of them, and highlighted: whoever opens the list
        // and presses Enter changes nothing.
        let current = who.level;
        let selected = match options.iter().position(|(lvl, _)| *lvl == current) {
            Some(at) => at,
            None => {
                let above = options.iter().filter(|(lvl, _)| *lvl > current).count();
                let name = roles.iter().find(|(lvl, _)| *lvl == current);
                // Without a role to give there is no list.
                if !options.is_empty() {
                    options.insert(above, (current, name.map_or("Custom", |(_, name)| *name)));
                }
                above
            }
        };
        Self {
            user_id: who.user_id.clone(),
            name: who.name.clone(),
            current_level: current,
            is_self: who.own,
            own,
            options,
            selected,
            scroll: 0,
        }
    }

    /// Whether `level` is one of the roles in the list.
    pub fn offers(&self, level: i64) -> bool {
        self.options.iter().any(|(offered, _)| *offered == level)
    }

    /// Takes what they are now, `who`, and what we are, `own`. Gives what to say where the list
    /// is to close instead: other roles can be given than those it shows, and a highlight or a
    /// tap would end on another one than the one meant; or nothing was chosen yet, and Enter
    /// would no longer leave them what they are.
    pub fn follow(&mut self, who: &Person, own: Own) -> Option<String> {
        let now = Self::new(who, own);
        let changed = now.current_level != self.current_level;
        let untouched = self.chosen().map(|(level, _)| level) == Some(self.current_level);
        if now.options != self.options || (changed && untouched) {
            return Some(match (changed, self.is_self) {
                (true, true) => "Your role has changed.".to_owned(),
                (true, false) => "Their role has changed.".to_owned(),
                (false, _) => OTHER_ROLES.to_owned(),
            });
        }
        (self.current_level, self.own) = (now.current_level, own);
        None
    }

    pub fn step(&mut self, delta: isize) {
        if self.options.is_empty() {
            return;
        }
        let max = (self.options.len() - 1) as isize;
        self.selected = (self.selected as isize + delta).clamp(0, max) as usize;
    }

    pub fn chosen(&self) -> Option<(i64, &'static str)> {
        self.options.get(self.selected).copied()
    }

    pub fn select(&mut self, index: usize) -> bool {
        if index < self.options.len() {
            self.selected = index;
            true
        } else {
            false
        }
    }

    pub fn needs_last_admin_confirm(&self, new_level: i64) -> bool {
        self.is_self && self.current_level >= 100 && new_level < 100 && self.own.admins <= 1
    }

    /// What is asked before they get `level`, if anything is. We can lower somebody again only
    /// while we stand above them, as the creator of a room always does.
    pub fn asks(&self, level: i64) -> Option<RoleAsks> {
        if self.needs_last_admin_confirm(level) {
            return Some(RoleAsks::LastAdmin);
        }
        let for_good = !self.own.creator && level >= self.own.level;
        let raises = !self.is_self && level != self.current_level && (level >= 100 || for_good);
        raises.then_some(RoleAsks::Raises { for_good })
    }
}

/// What is asked before a role is given: see [`RoleChooser::asks`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoleAsks {
    /// We are the last admin, and would be none any more.
    LastAdmin,
    /// Somebody else becomes an admin, or stands as high as we do: then it is for good, for us.
    Raises { for_good: bool },
}

/// Formats a member's power level for display: `owner`/`admin`/`moderator` for standard
/// levels, empty for `0` (default), and the exact integer string for custom levels.
pub fn member_role_display(role: MemberRole, power_level: i64) -> std::borrow::Cow<'static, str> {
    use std::borrow::Cow;
    match role {
        MemberRole::Owner => Cow::Borrowed("owner"),
        MemberRole::Admin | MemberRole::Moderator | MemberRole::User => match power_level {
            100 => Cow::Borrowed("admin"),
            50 => Cow::Borrowed("moderator"),
            0 => Cow::Borrowed(""),
            _ => Cow::Owned(power_level.to_string()),
        },
    }
}

#[cfg(test)]
mod tests;
