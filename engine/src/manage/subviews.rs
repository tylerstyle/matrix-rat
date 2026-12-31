//! The settings of a room and the pages behind them (`SettingSubview`): who may join, the spaces
//! whose members may, the room's addresses, who may do what, a new version of the room. With them
//! stands what cannot be changed, and why, and what only the server knows of them (`Asked`).
//!
//! What a change sends is in `app/rooms/subviews.rs`; the pages are drawn in
//! `ui/roominfo/subviews.rs`.

use matrix_sdk::ruma::RoomAliasId;

use super::info::{InfoPopup, OnTop};
use crate::lineedit::LineEdit;
use crate::matrix::{
    AllowLock, PermissionsEdit, RoomAllow, RoomDetails, RoomGuestAccess, RoomJoinRule,
    RoomPermissions,
};

/// Admin-editable or inspectable room settings inside the collapsible Room settings section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoomSetting {
    JoinRule,
    GuestAccess,
    /// Listed in the public directory of the user's homeserver.
    Directory,
    History,
    Encryption,
    Picture,
    Addresses,
    Direct,
    Permissions,
    /// Replace the room with a new one of the server's current room version.
    Upgrade,
}

impl RoomSetting {
    pub const ALL: [Self; 10] = [
        Self::JoinRule,
        Self::GuestAccess,
        Self::Directory,
        Self::History,
        Self::Encryption,
        Self::Picture,
        Self::Addresses,
        Self::Direct,
        Self::Permissions,
        Self::Upgrade,
    ];
}

/// Why a room that is bridged cannot be upgraded from here: a bridge may follow the new
/// room or may not, and there is no way to find out short of trying on a real chat.
pub const BRIDGED_NO_UPGRADE: &str = "A bridged room can't be upgraded here.";
/// Why a room cannot be upgraded by someone whose power level does not allow it.
pub const NO_UPGRADE_RIGHTS: &str = "You do not have permission to upgrade this room.";
/// Why a room that was upgraded (or closed) already cannot be upgraded again.
pub const UPGRADED_ALREADY: &str = "This room has been replaced already.";
/// Why who may upgrade is not known yet: the room's permissions (or its creation, which
/// names its creators) have not arrived, as just after joining it.
pub const PERMISSIONS_NOT_YET: &str =
    "This room's permissions have not arrived yet. Try again in a moment.";

/// Said when a join rule that lets the members of a space in would name none.
pub const NO_SPACE_CHOSEN: &str = "Choose at least one space.";
/// What stands for a space the user is not in: its id says nothing to a person, and its
/// name is not known here.
pub const UNKNOWN_SPACE: &str = "a space you are not in";

/// A space in the list of those whose members may join.
#[derive(Clone, PartialEq, Eq)]
pub struct SpaceChoice {
    pub id: String,
    /// Safe to show; `None` for a space the user is not in.
    pub name: Option<String>,
    /// Ticked.
    pub on: bool,
    /// In the room's own list, as far as it is known here.
    pub was: bool,
}

/// Which spaces it is about stays out of logs.
impl std::fmt::Debug for SpaceChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SpaceChoice(on: {}, was: {})", self.on, self.was)
    }
}

/// The spaces to choose from: those the room lets in already, then the others the user is
/// in (`joined`, id and name, in the order of the room list).
pub fn space_choices(
    allow: &RoomAllow,
    joined: impl IntoIterator<Item = (String, String)>,
) -> Vec<SpaceChoice> {
    let mut rows: Vec<SpaceChoice> = allow
        .spaces
        .iter()
        .map(|space| SpaceChoice {
            id: space.id.clone(),
            name: space.name.clone(),
            on: true,
            was: true,
        })
        .collect();
    for (id, name) in joined {
        match rows.iter_mut().find(|row| row.id == id) {
            // As the room list calls it.
            Some(row) => row.name = Some(name),
            None => rows.push(SpaceChoice {
                id,
                name: Some(name),
                on: false,
                was: false,
            }),
        }
    }
    rows
}

/// Brings the choices up to date with the room's list, changed by someone else while the
/// user chooses. What the user ticked or unticked stays so, and so does a name as the room
/// list has it; one not known until now is filled in.
pub(super) fn follow_allow(rows: &mut Vec<SpaceChoice>, allow: &RoomAllow) {
    for row in rows.iter_mut() {
        let theirs = allow.spaces.iter().find(|space| space.id == row.id);
        let is = theirs.is_some();
        if row.on == row.was {
            row.on = is;
        }
        row.was = is;
        if row.name.is_none() {
            row.name = theirs.and_then(|space| space.name.clone());
        }
    }
    for space in &allow.spaces {
        if !rows.iter().any(|row| row.id == space.id) {
            rows.push(SpaceChoice {
                id: space.id.clone(),
                name: space.name.clone(),
                on: true,
                was: true,
            });
        }
    }
}

/// Something only the server knows, asked for when the room settings are opened.
#[derive(Clone)]
pub struct Asked<T> {
    /// The request whose answer is waited for: any other is about another room, or older.
    request: Option<u64>,
    value: Option<Result<T, String>>,
}

impl<T> Default for Asked<T> {
    fn default() -> Self {
        Self {
            request: None,
            value: None,
        }
    }
}

impl<T> Asked<T> {
    /// What is known: `None` while nothing is, or why it could not be read.
    pub fn value(&self) -> Option<&Result<T, String>> {
        self.value.as_ref()
    }

    pub fn known(&self) -> Option<&T> {
        self.value.as_ref()?.as_ref().ok()
    }

    /// Asked for (again). What was known stays until the answer; a failure does not.
    fn ask(&mut self, request: u64) {
        self.request = Some(request);
        if matches!(self.value, Some(Err(_))) {
            self.value = None;
        }
    }

    fn answer(&mut self, request: u64, value: Result<T, String>) {
        if self.request == Some(request) {
            self.request = None;
            self.value = Some(value);
        }
    }

    /// Known without asking: a change of ours went through, or nothing can be asked. An
    /// answer still on its way may be from before.
    pub fn set(&mut self, value: Result<T, String>) {
        self.request = None;
        self.value = Some(value);
    }

    /// The answer will not come any more.
    fn give_up(&mut self) {
        if self.request.take().is_some() && self.value.is_none() {
            self.value = Some(Err("The connection was interrupted.".to_owned()));
        }
    }
}

/// One combined row in the Room Addresses subview.
#[derive(Clone, PartialEq, Eq)]
pub struct AddressEntry {
    pub alias: String,
    pub is_canonical: bool,
    pub is_alt: bool,
    pub is_local: bool,
}

impl std::fmt::Debug for AddressEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddressEntry")
            .field("is_canonical", &self.is_canonical)
            .field("is_alt", &self.is_alt)
            .field("is_local", &self.is_local)
            .finish_non_exhaustive()
    }
}

/// Combines canonical, alternate, and local homeserver aliases into a stable list.
pub fn address_entries(details: &RoomDetails) -> Vec<AddressEntry> {
    let mut entries = Vec::<AddressEntry>::new();
    let push =
        |entries: &mut Vec<AddressEntry>, alias: &str, canonical: bool, alt: bool, local: bool| {
            if let Some(existing) = entries.iter_mut().find(|e| e.alias == alias) {
                existing.is_canonical |= canonical;
                existing.is_alt |= alt;
                existing.is_local |= local;
            } else {
                entries.push(AddressEntry {
                    alias: alias.to_owned(),
                    is_canonical: canonical,
                    is_alt: alt,
                    is_local: local,
                });
            }
        };
    if let Some(main) = &details.canonical_alias {
        push(&mut entries, main, true, false, false);
    }
    for alt in &details.alt_aliases {
        push(&mut entries, alt, false, true, false);
    }
    for local in &details.local_aliases {
        push(&mut entries, local, false, false, true);
    }
    entries
}

/// Validates and expands `#name` or `#name:server` typed in the Addresses subview.
pub fn normalize_alias_input(raw: &str, own_homeserver: Option<&str>) -> Result<String, String> {
    let mut text = crate::text::sanitize_line(raw).trim().to_owned();
    if let Some(inner) = text
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        && !inner.is_empty()
    {
        text = inner.trim().to_owned();
    }
    if text.is_empty() {
        return Err("Enter a room address like #name:server.".to_owned());
    }
    if text.chars().any(char::is_whitespace) {
        return Err("A room address cannot contain spaces.".to_owned());
    }
    if !text.starts_with('#') {
        text.insert(0, '#');
    }
    if !text.contains(':') {
        let Some(hs) = own_homeserver.filter(|s| !s.is_empty()) else {
            return Err("Include the homeserver, like #name:example.org.".to_owned());
        };
        text.push(':');
        text.push_str(hs);
    }
    RoomAliasId::parse(&text)
        .map(|a| a.to_string())
        .map_err(|_| "That is not a valid room address (use #name:server).".to_owned())
}

/// Actions exposed in the Room Permissions subview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermAction {
    SendMessages,
    Invite,
    Kick,
    Ban,
    Redact,
    ChangeSettings,
}

impl PermAction {
    pub const ALL: [Self; 6] = [
        Self::SendMessages,
        Self::Invite,
        Self::Kick,
        Self::Ban,
        Self::Redact,
        Self::ChangeSettings,
    ];

    pub const LEVELS: [(i64, &'static str); 3] = [
        (0, "Default (0)"),
        (50, "Moderator (50)"),
        (100, "Admin (100)"),
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::SendMessages => "Send messages",
            Self::Invite => "Invite members",
            Self::Kick => "Kick members",
            Self::Ban => "Ban members",
            Self::Redact => "Delete messages",
            Self::ChangeSettings => "Change settings",
        }
    }

    pub fn get(self, p: &RoomPermissions) -> i64 {
        match self {
            Self::SendMessages => p.send_messages,
            Self::Invite => p.invite,
            Self::Kick => p.kick,
            Self::Ban => p.ban,
            Self::Redact => p.redact,
            Self::ChangeSettings => p.change_settings,
        }
    }

    pub fn set(self, p: &mut RoomPermissions, value: i64) {
        match self {
            Self::SendMessages => p.send_messages = value,
            Self::Invite => p.invite = value,
            Self::Kick => p.kick = value,
            Self::Ban => p.ban = value,
            Self::Redact => p.redact = value,
            Self::ChangeSettings => p.change_settings = value,
        }
    }
}

/// Checks power-level cap and non-creator self-lockout before sending permission updates.
pub fn validate_permissions_draft(
    details: &RoomDetails,
    draft: &PermissionsEdit,
) -> Result<(), String> {
    if !details.settings_power.can_permissions {
        return Err("You do not have permission to edit room permissions.".to_owned());
    }
    for action in PermAction::ALL {
        let value = action.get(&draft.next);
        if value != action.get(&draft.shown)
            && !details.own_is_creator
            && value > details.own_power_level
        {
            return Err(format!(
                "You cannot set a permission above your own level ({}).",
                details.own_power_level
            ));
        }
    }
    let effective_pl_req = if details.permissions.explicit_power_levels_rule {
        details.permissions.power_levels_event_level
    } else if draft.next.change_settings == draft.shown.change_settings {
        // Left alone, it stays what it is by now.
        details.permissions.change_settings
    } else {
        draft.next.change_settings
    };
    if !details.own_is_creator && effective_pl_req > details.own_power_level {
        return Err("That change would lock you out of editing room permissions.".to_owned());
    }
    Ok(())
}

/// Interactive Room Settings subview opened from an
/// [`InfoRow::Setting`](crate::manage::InfoRow::Setting).
#[derive(Clone)]
pub enum SettingSubview {
    JoinRule {
        selected: usize,
    },
    /// The spaces whose members may join, for a join `rule` that names some. `focus`: 0
    /// the list, 1 save, 2 back.
    JoinSpaces {
        rule: RoomJoinRule,
        rows: Vec<SpaceChoice>,
        selected: usize,
        focus: usize,
        error: Option<String>,
    },
    GuestAccess {
        selected: usize,
    },
    /// What being in the public directory means, before the room is listed there: `focus`
    /// 1 lists it, 2 cancels. The text scrolls as the upgrade's does.
    ListConfirm {
        focus: usize,
        scroll: usize,
    },
    History {
        selected: usize,
    },
    EncryptConfirm {
        confirm: LineEdit,
        focus: usize,
        error: Option<String>,
    },
    Picture {
        /// The path typed or dropped; in the browser the name of the picture picked.
        path: LineEdit,
        focus: usize,
        error: Option<String>,
        notice: Option<String>,
        /// In the browser: the picture picked (or pasted, or dropped), checked, waiting
        /// for Set picture.
        picked: Option<crate::files::Source>,
    },
    Addresses {
        input: LineEdit,
        focus: usize,
        selected: usize,
        error: Option<String>,
        notice: Option<String>,
    },
    Permissions {
        draft: PermissionsEdit,
        selected: usize,
        error: Option<String>,
    },
    /// What an upgrade does, and the two buttons: `focus` 1 upgrades, 2 cancels. The
    /// text scrolls where the window is too low for it (`scroll`: its first row shown,
    /// kept in bounds when drawn).
    UpgradeConfirm {
        focus: usize,
        error: Option<String>,
        scroll: usize,
    },
}

impl std::fmt::Debug for SettingSubview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::JoinRule { .. } => "SettingSubview::JoinRule",
            Self::JoinSpaces { .. } => "SettingSubview::JoinSpaces",
            Self::GuestAccess { .. } => "SettingSubview::GuestAccess",
            Self::ListConfirm { .. } => "SettingSubview::ListConfirm",
            Self::History { .. } => "SettingSubview::History",
            Self::EncryptConfirm { .. } => "SettingSubview::EncryptConfirm",
            Self::Picture { .. } => "SettingSubview::Picture",
            Self::Addresses { .. } => "SettingSubview::Addresses",
            Self::Permissions { .. } => "SettingSubview::Permissions",
            Self::UpgradeConfirm { .. } => "SettingSubview::UpgradeConfirm",
        })
    }
}

impl InfoPopup {
    /// The settings that apply: a space has no messages to encrypt and is no chat, and
    /// the rooms in it would stay with the old one if it were upgraded.
    pub fn settings(&self) -> Vec<RoomSetting> {
        RoomSetting::ALL
            .into_iter()
            .filter(|setting| {
                !self.space
                    || !matches!(
                        setting,
                        RoomSetting::Encryption | RoomSetting::Direct | RoomSetting::Upgrade
                    )
            })
            .collect()
    }

    /// Why the room cannot be upgraded from here, if it cannot; `None` while its details
    /// are not in too (nothing can be done then anyway).
    pub fn upgrade_refused(&self) -> Option<&'static str> {
        let details = self.details.as_ref()?;
        if details.tombstoned {
            Some(UPGRADED_ALREADY)
        } else if details.permissions_pending {
            Some(PERMISSIONS_NOT_YET)
        } else if !details.settings_power.can_upgrade {
            Some(NO_UPGRADE_RIGHTS)
        } else if self.bridged {
            Some(BRIDGED_NO_UPGRADE)
        } else {
            None
        }
    }

    /// What the settings show of the server's is asked for with `request`.
    pub fn ask_access(&mut self, request: u64) {
        self.listed.ask(request);
        self.guests.ask(request);
    }

    /// The server's answer; one that is not waited for (any more) changes nothing.
    pub fn answer_access(
        &mut self,
        request: u64,
        listed: Result<bool, String>,
        guests: Result<RoomGuestAccess, String>,
    ) {
        self.listed.answer(request, listed);
        self.guests.answer(request, guests);
        // Listed meanwhile, from elsewhere: nothing is left to confirm. (Our own request
        // under way has an answer of its own.)
        if self.busy.is_none()
            && self.listed.known() == Some(&true)
            && matches!(self.on_top.page(), Some(SettingSubview::ListConfirm { .. }))
        {
            self.on_top = OnTop::Nothing;
            self.notice = Some("Listed in the public directory already.".to_owned());
        }
    }

    /// What the demo says: there is no server to ask.
    pub fn demo_access(&mut self) {
        self.listed.set(Ok(false));
        self.guests.set(Ok(RoomGuestAccess::Forbidden));
    }

    /// The worker that was asked is gone, and its answer with it.
    pub fn give_up_access(&mut self) {
        self.listed.give_up();
        self.guests.give_up();
    }

    /// Whether the server may well refuse to list the room: it is not known which power
    /// level it asks for, only that the common servers look at these two.
    pub fn listing_doubtful(&self) -> bool {
        self.details.as_ref().is_some_and(|details| {
            !details.settings_power.can_aliases || !details.settings_power.can_history
        })
    }

    /// Why this join rule cannot be chosen in this room, in a few words, if it cannot. The
    /// rule the room has already was possible, whatever is known of its version here.
    pub fn join_rule_refused(&self, rule: RoomJoinRule) -> Option<&'static str> {
        let details = self.details.as_ref()?;
        if !rule.through_spaces() {
            // In a version not known here it is left to the server.
            let too_old = rule == RoomJoinRule::Knock
                && details.join_rule != Some(rule)
                && details.known_rules.is_some_and(|rules| !rules.knock);
            return too_old.then_some("needs room version 7 or newer");
        }
        if details.join_rule != Some(rule) {
            let Some(rules) = details.known_rules else {
                return Some("unknown room version");
            };
            if rule == RoomJoinRule::Restricted && !rules.restricted {
                return Some("needs room version 8 or newer");
            }
            if rule == RoomJoinRule::KnockRestricted && !rules.knock_restricted {
                return Some("needs room version 10 or newer");
            }
        }
        details.allow.locked.map(|lock| match lock {
            AllowLock::TooLong => "its list of spaces is too long",
            AllowLock::Unreadable => "its list of spaces can't be read",
        })
    }

    /// Why who can join is not changed here though the user may do so, if it is not.
    pub fn join_rule_locked(&self) -> Option<&'static str> {
        let details = self.details.as_ref()?;
        let rule = details.join_rule?;
        if !RoomJoinRule::EDITABLE.contains(&rule) {
            return Some(
                "This room uses a private or custom join rule that cannot be edited here.",
            );
        }
        details
            .allow
            .locked
            .filter(|_| rule.through_spaces())
            .map(AllowLock::reason)
    }

    /// Whether the viewer can edit `setting` given cached details and power levels.
    /// Why the levels of `draft`, as they are picked by now, cannot be saved.
    pub fn levels_refused(&self, draft: &PermissionsEdit) -> Option<String> {
        let details = self.details.as_ref()?;
        self.setting_editable(RoomSetting::Permissions)
            .then(|| validate_permissions_draft(details, draft).err())?
    }

    pub fn setting_editable(&self, setting: RoomSetting) -> bool {
        let Some(details) = &self.details else {
            return false;
        };
        match setting {
            RoomSetting::JoinRule => {
                details.settings_power.can_join_rule && self.join_rule_locked().is_none()
            }
            RoomSetting::GuestAccess => details.settings_power.can_guests,
            // Who may list a room is each server's own rule (some ask for a power level,
            // each for another, and let their admins do it without): it is asked, and
            // may say no. Only what is not known cannot be changed.
            RoomSetting::Directory => self.listed.known().is_some(),
            RoomSetting::History => details.settings_power.can_history,
            RoomSetting::Encryption => {
                details.encrypted == Some(false) && details.settings_power.can_encrypt
            }
            RoomSetting::Picture => details.settings_power.can_avatar,
            RoomSetting::Addresses => details.settings_power.can_aliases,
            RoomSetting::Direct => true,
            RoomSetting::Permissions => details.settings_power.can_permissions,
            RoomSetting::Upgrade => !self.space && self.upgrade_refused().is_none(),
        }
    }
}

#[cfg(test)]
mod tests;
