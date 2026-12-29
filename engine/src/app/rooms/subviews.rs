//! The pages behind the lines of a room's settings, and what they change: who may join and see
//! the room, encryption, a new version of the room, its picture, its addresses and who may do
//! what.

use crate::app::question::{About, Pressed};
use crate::app::{App, validate_avatar_source};
use crate::files::Source;
use crate::input::{KeyCode, KeyModifiers};
use crate::lineedit::{EditKeys, LineEdit};
use crate::manage::{
    FIELD_MAX, NO_SPACE_CHOSEN, OnTop, Pending, PermAction, RoomSetting, SettingSubview,
    address_entries, normalize_alias_input, space_choices, validate_permissions_draft,
};
use crate::matrix::{
    Change, ManageCmd, PermissionsEdit, RoomGuestAccess, RoomHistory, RoomJoinRule,
};
use crate::modal::Modal;
use crate::rowguard::RowGuard;
use crate::time::Instant;

/// How far Page Up and Page Down go in the text of a confirmation.
const UPGRADE_PAGE: usize = 5;

impl App {
    fn send_room_setting(&mut self, change: Change, cmd: ManageCmd, busy: &'static str) -> bool {
        if !self.worker_live() {
            let offline_reason = self.offline_or_demo_reason();
            self.setting_view_error(offline_reason);
            return false;
        }
        if let Some(Modal::RoomInfo(info)) = &mut self.modal {
            info.error = None;
            info.notice = None;
            info.wait_for(Pending::Change(change), busy);
        }
        self.manage(cmd)
    }

    pub(in crate::app) fn setting_view_error(&mut self, message: impl Into<String>) {
        // (A question about an address.)
        self.asking.withdraw();
        let message = message.into();
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        match info.on_top.page_mut() {
            Some(SettingSubview::EncryptConfirm { error, .. }) => *error = Some(message),
            Some(SettingSubview::Picture { error, notice, .. }) => {
                *error = Some(message);
                *notice = None;
            }
            Some(SettingSubview::Addresses { error, notice, .. }) => {
                *error = Some(message);
                *notice = None;
            }
            Some(SettingSubview::Permissions { error, .. }) => *error = Some(message),
            Some(SettingSubview::UpgradeConfirm { error, .. }) => *error = Some(message),
            Some(SettingSubview::JoinSpaces { error, .. }) => *error = Some(message),
            _ => info.error = Some(message),
        }
    }

    /// Asks the server for what the room settings show and the sync does not bring, now
    /// that they are open. Where nothing can be asked, that is what they say.
    pub(in crate::app) fn ask_access(&mut self) {
        let demo = self.is_demo();
        let room_id = match &self.modal {
            Some(Modal::RoomInfo(info)) if info.settings_open && !demo => info.room_id.clone(),
            _ => return,
        };
        let request = self.next_request();
        let sent = self.manage(ManageCmd::Access { request, room_id });
        let offline_reason = self.offline_or_demo_reason();
        if let Some(Modal::RoomInfo(info)) = &mut self.modal {
            info.ask_access(request);
            if !sent {
                info.answer_access(
                    request,
                    Err(offline_reason.to_owned()),
                    Err(offline_reason.to_owned()),
                );
            }
        }
    }

    /// Lists the room in the public directory, as confirmed, or takes it out.
    fn set_listed(&mut self, listed: bool) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        let room_id = info.room_id.clone();
        self.send_room_setting(
            Change::Listed(listed),
            ManageCmd::SetListed { room_id, listed },
            "Asking the server…",
        );
    }

    /// The spaces whose members may join under `rule`, to be ticked.
    fn open_join_spaces(&mut self, rule: RoomJoinRule) {
        let joined: Vec<(String, String)> = self
            .spaces
            .iter()
            .enumerate()
            .map(|(at, space)| {
                let name = self
                    .space_display_name(at)
                    .unwrap_or_else(|| space.name.clone());
                (space.id.clone(), name)
            })
            .collect();
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        let Some(details) = &info.details else {
            return;
        };
        // A room is not let in by itself. Another client may have said so all the same:
        // then it is in the list, and can be taken out.
        let rows = space_choices(
            &details.allow,
            joined.into_iter().filter(|(id, _)| *id != info.room_id),
        );
        info.on_top = OnTop::Page(SettingSubview::JoinSpaces {
            rule,
            rows,
            selected: 0,
            focus: 0,
            error: None,
        });
    }

    fn toggle_join_space(&mut self, idx: usize) {
        if let Some(Modal::RoomInfo(info)) = &mut self.modal
            && info.busy.is_none()
            && let Some(SettingSubview::JoinSpaces {
                rows,
                selected,
                focus,
                error,
                ..
            }) = info.on_top.page_mut()
            && let Some(row) = rows.get_mut(idx)
        {
            row.on = !row.on;
            *selected = idx;
            *focus = 0;
            *error = None;
        }
    }

    fn submit_join_spaces(&mut self) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        let Some(SettingSubview::JoinSpaces { rule, rows, .. }) = info.on_top.page() else {
            return;
        };
        let rule = *rule;
        if !rows.iter().any(|row| row.on) {
            self.setting_view_error(NO_SPACE_CHOSEN);
            return;
        }
        let ids = |on: bool| -> Vec<String> {
            rows.iter()
                .filter(|row| row.on == on && row.was != on)
                .map(|row| row.id.clone())
                .collect()
        };
        let (add, remove) = (ids(true), ids(false));
        let current = info.details.as_ref().and_then(|d| d.join_rule);
        if current == Some(rule) && add.is_empty() && remove.is_empty() {
            info.on_top = OnTop::Nothing;
            return;
        }
        let room_id = info.room_id.clone();
        self.send_room_setting(
            Change::JoinRule,
            ManageCmd::SetJoinRule {
                room_id,
                rule,
                add,
                remove,
            },
            "Saving…",
        );
    }

    pub(super) fn activate_room_setting(&mut self, setting: RoomSetting) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        let Some(details) = &info.details else {
            return;
        };
        let editable = info.setting_editable(setting);
        match setting {
            RoomSetting::JoinRule => {
                if !editable {
                    info.error = Some(
                        info.join_rule_locked()
                            .unwrap_or("You do not have permission to change who can join.")
                            .to_owned(),
                    );
                    return;
                }
                info.on_top = OnTop::Page(join_rule_view(details.join_rule));
            }
            RoomSetting::GuestAccess => {
                if !editable {
                    info.error =
                        Some("You do not have permission to change guest access.".to_owned());
                    return;
                }
                let selected = info
                    .guests
                    .known()
                    .and_then(|cur| RoomGuestAccess::ALL.iter().position(|g| g == cur))
                    .unwrap_or(0);
                info.on_top = OnTop::Page(SettingSubview::GuestAccess { selected });
            }
            RoomSetting::Directory => match info.listed.value() {
                // On Cancel: making a room public takes a step more.
                Some(Ok(false)) => {
                    info.on_top = OnTop::Page(SettingSubview::ListConfirm {
                        focus: 2,
                        scroll: 0,
                    });
                }
                Some(Ok(true)) => self.set_listed(false),
                Some(Err(_)) => self.ask_access(),
                None => {
                    info.error = Some("The server has not answered yet.".to_owned());
                }
            },
            RoomSetting::History => {
                if !editable {
                    info.error =
                        Some("You do not have permission to change history visibility.".to_owned());
                    return;
                }
                let selected = details
                    .history_visibility
                    .and_then(|cur| RoomHistory::ALL.iter().position(|h| *h == cur))
                    .unwrap_or(0);
                info.on_top = OnTop::Page(SettingSubview::History { selected });
            }
            RoomSetting::Encryption => {
                if details.encrypted == Some(true) {
                    info.error =
                        Some("End-to-end encryption cannot be turned off once enabled.".to_owned());
                    return;
                }
                if details.encrypted.is_none() {
                    info.error = Some("Encryption status is not known yet.".to_owned());
                    return;
                }
                if !editable {
                    info.error =
                        Some("You do not have permission to turn on encryption.".to_owned());
                    return;
                }
                info.on_top = OnTop::Page(SettingSubview::EncryptConfirm {
                    confirm: LineEdit::new().with_max_bytes(16),
                    focus: 0,
                    error: None,
                });
            }
            RoomSetting::Picture => {
                if !editable {
                    info.error =
                        Some("You do not have permission to change the room picture.".to_owned());
                    return;
                }
                info.on_top = OnTop::Page(SettingSubview::Picture {
                    path: LineEdit::new().with_max_bytes(FIELD_MAX),
                    focus: 0,
                    error: None,
                    notice: None,
                    picked: None,
                });
            }
            RoomSetting::Addresses => {
                info.address_guard = RowGuard::default();
                info.on_top = OnTop::Page(SettingSubview::Addresses {
                    input: LineEdit::new().with_max_bytes(FIELD_MAX),
                    focus: 0,
                    selected: 0,
                    error: None,
                    notice: None,
                });
            }
            RoomSetting::Permissions => {
                info.on_top = OnTop::Page(SettingSubview::Permissions {
                    draft: PermissionsEdit::of(details.permissions),
                    selected: 0,
                    error: None,
                });
            }
            RoomSetting::Direct => {}
            RoomSetting::Upgrade => {
                if let Some(why) = info.upgrade_refused() {
                    info.error = Some(why.to_owned());
                    return;
                }
                // On Cancel: upgrading is for good, it takes a step more to do it.
                info.on_top = OnTop::Page(SettingSubview::UpgradeConfirm {
                    focus: 2,
                    error: None,
                    scroll: 0,
                });
            }
        }
    }

    pub(super) fn on_setting_view_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let browser = self.platform.is_browser();
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.busy.is_some() {
            return;
        }
        let can_edit_addresses = info.setting_editable(RoomSetting::Addresses);
        let can_edit_permissions = info.setting_editable(RoomSetting::Permissions);
        let has_avatar = info
            .details
            .as_ref()
            .is_some_and(|d| d.avatar_url.is_some());
        let has_canonical = info
            .details
            .as_ref()
            .is_some_and(|d| d.canonical_alias.is_some());
        match info.on_top.page_mut() {
            Some(
                SettingSubview::JoinRule { selected }
                | SettingSubview::GuestAccess { selected }
                | SettingSubview::History { selected },
            ) => {
                if code == KeyCode::Enter && plain {
                    let choice = *selected;
                    self.on_setting_choice(choice);
                }
            }
            Some(SettingSubview::EncryptConfirm {
                confirm,
                focus,
                error,
            }) =>
            {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Tab if mods.is_empty() => {
                        *focus = step_focus(*focus, &[0, 1, 2], 1);
                    }
                    KeyCode::BackTab => {
                        *focus = step_focus(*focus, &[0, 1, 2], -1);
                    }
                    KeyCode::Left | KeyCode::Right if *focus >= 1 && plain => {
                        let step = if code == KeyCode::Left { -1 } else { 1 };
                        *focus = step_focus(*focus, &[1, 2], step);
                    }
                    KeyCode::Enter if plain => {
                        if *focus == 2 {
                            info.on_top = OnTop::Nothing;
                        } else {
                            self.submit_enable_encryption();
                        }
                    }
                    _ if *focus == 0
                        && confirm.handle_key(code, mods, EditKeys::FULL).changed() =>
                    {
                        *error = None;
                    }
                    _ => {}
                }
            }
            Some(SettingSubview::JoinSpaces {
                selected, focus, ..
            }) =>
            {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Tab if mods.is_empty() => {
                        *focus = step_focus(*focus, &[0, 1, 2], 1);
                    }
                    KeyCode::BackTab => {
                        *focus = step_focus(*focus, &[0, 1, 2], -1);
                    }
                    KeyCode::Left | KeyCode::Right if *focus >= 1 && plain => {
                        let step = if code == KeyCode::Left { -1 } else { 1 };
                        *focus = step_focus(*focus, &[1, 2], step);
                    }
                    KeyCode::Char(' ') if *focus == 0 && plain => {
                        let choice = *selected;
                        self.toggle_join_space(choice);
                    }
                    KeyCode::Enter | KeyCode::Char(' ') if plain => {
                        let slot = if *focus == 0 { 1 } else { *focus };
                        self.on_setting_slot(slot);
                    }
                    _ => {}
                }
            }
            Some(
                SettingSubview::UpgradeConfirm { focus, scroll, .. }
                | SettingSubview::ListConfirm { focus, scroll },
            ) => {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Tab if mods.is_empty() => {
                        *focus = step_focus(*focus, &[1, 2], 1);
                    }
                    KeyCode::Right if plain => {
                        *focus = step_focus(*focus, &[1, 2], 1);
                    }
                    KeyCode::BackTab => {
                        *focus = step_focus(*focus, &[1, 2], -1);
                    }
                    KeyCode::Left if plain => {
                        *focus = step_focus(*focus, &[1, 2], -1);
                    }
                    // The text, where the window is too low for all of it (kept in
                    // bounds when drawn).
                    KeyCode::Up => *scroll = scroll.saturating_sub(1),
                    KeyCode::Down => *scroll = scroll.saturating_add(1),
                    KeyCode::PageUp => *scroll = scroll.saturating_sub(UPGRADE_PAGE),
                    KeyCode::PageDown => *scroll = scroll.saturating_add(UPGRADE_PAGE),
                    KeyCode::Enter if plain => {
                        let slot = *focus;
                        self.on_setting_slot(slot);
                    }
                    _ => {}
                }
            }
            Some(SettingSubview::Picture {
                path,
                focus,
                error,
                notice,
                picked,
            }) => {
                let stops: &[usize] = if has_avatar {
                    &[0, 1, 2, 3]
                } else {
                    &[0, 1, 3]
                };
                let btn_stops: &[usize] = if has_avatar { &[1, 2, 3] } else { &[1, 3] };
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    // In the browser the field is the file picker's: nothing to complete
                    // or type, and Backspace or Delete takes the picture picked off again.
                    KeyCode::Tab
                        if mods.is_empty() && *focus == 0 && !path.is_empty() && !browser =>
                    {
                        self.complete_room_avatar_path();
                    }
                    KeyCode::Tab if mods.is_empty() => {
                        *focus = step_focus(*focus, stops, 1);
                    }
                    KeyCode::BackTab => {
                        *focus = step_focus(*focus, stops, -1);
                    }
                    KeyCode::Left | KeyCode::Right if *focus >= 1 && plain => {
                        let step = if code == KeyCode::Left { -1 } else { 1 };
                        *focus = step_focus(*focus, btn_stops, step);
                    }
                    KeyCode::Enter if plain => {
                        let slot = if *focus == 0 { 1 } else { *focus };
                        self.on_setting_slot(slot);
                    }
                    KeyCode::Backspace | KeyCode::Delete if browser && *focus == 0 => {
                        path.clear();
                        *picked = None;
                        *error = None;
                        *notice = None;
                    }
                    _ if browser => {}
                    _ if *focus == 0 && path.handle_key(code, mods, EditKeys::FULL).changed() => {
                        *error = None;
                        *notice = None;
                    }
                    _ => {}
                }
            }
            Some(SettingSubview::Addresses {
                input,
                focus,
                selected,
                error,
                notice,
            }) => {
                if !can_edit_addresses {
                    return;
                }
                let stops: &[usize] = if has_canonical {
                    &[0, 1, 2, 3]
                } else {
                    &[0, 1, 2]
                };
                let btn_stops: &[usize] = if has_canonical { &[1, 2, 3] } else { &[1, 2] };
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Tab if mods.is_empty() => {
                        *focus = step_focus(*focus, stops, 1);
                    }
                    KeyCode::BackTab => {
                        *focus = step_focus(*focus, stops, -1);
                    }
                    KeyCode::Left | KeyCode::Right if *focus >= 1 && plain => {
                        let step = if code == KeyCode::Left { -1 } else { 1 };
                        *focus = step_focus(*focus, btn_stops, step);
                    }
                    KeyCode::Enter if plain => {
                        let slot = if *focus == 0 { 1 } else { *focus };
                        self.on_setting_slot(slot);
                    }
                    KeyCode::Char('m') if *focus != 0 && plain => {
                        let idx = *selected;
                        if self.row_key_counts() {
                            self.make_main_alias_at(idx);
                        }
                    }
                    KeyCode::Char('u') if *focus != 0 && plain => {
                        let idx = *selected;
                        if self.row_key_counts() {
                            self.unpublish_alias_at(idx);
                        }
                    }
                    // Asks first, by the address.
                    KeyCode::Delete if *focus != 0 && plain => {
                        let highlighted = info.address_guard.highlighted(*selected);
                        if let Some(idx) = highlighted {
                            self.delete_local_alias_at(idx);
                        }
                    }
                    _ if *focus == 0 && input.handle_key(code, mods, EditKeys::FULL).changed() => {
                        *error = None;
                        *notice = None;
                    }
                    _ => {}
                }
            }
            Some(SettingSubview::Permissions {
                draft,
                selected,
                error,
            }) => {
                if !can_edit_permissions {
                    if code == KeyCode::Enter && plain {
                        info.on_top = OnTop::Nothing;
                    }
                    return;
                }
                let rows = PermAction::ALL.len();
                let max_sel = rows + 1;
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Tab if mods.is_empty() => {
                        *selected = if *selected < rows {
                            rows
                        } else if *selected == rows {
                            rows + 1
                        } else {
                            0
                        };
                    }
                    KeyCode::BackTab => {
                        *selected = if *selected == rows + 1 {
                            rows
                        } else if *selected == rows {
                            rows.saturating_sub(1)
                        } else if *selected == 0 {
                            rows + 1
                        } else {
                            *selected - 1
                        };
                    }
                    KeyCode::Left | KeyCode::Right if plain => {
                        let step = if code == KeyCode::Left { -1 } else { 1 };
                        if let Some(action) = PermAction::ALL.get(*selected).copied() {
                            let next = step_perm_level(action.get(&draft.next), step);
                            action.set(&mut draft.next, next);
                            *error = None;
                        } else if *selected >= rows {
                            *selected = if *selected == rows { rows + 1 } else { rows };
                        }
                    }
                    KeyCode::Enter if plain => {
                        if *selected == max_sel {
                            info.on_top = OnTop::Nothing;
                        } else {
                            self.submit_permissions();
                        }
                    }
                    _ => {}
                }
            }
            None => {}
        }
    }

    pub(super) fn on_setting_choice(&mut self, idx: usize) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.busy.is_some() {
            return;
        }
        let room_id = info.room_id.clone();
        match info.on_top.page_mut() {
            Some(SettingSubview::JoinRule { selected }) => {
                let Some(&rule) = RoomJoinRule::EDITABLE.get(idx) else {
                    return;
                };
                *selected = idx;
                info.error = None;
                if let Some(why) = info.join_rule_refused(rule) {
                    info.error = Some(format!("Not possible in this room: {why}."));
                    return;
                }
                // Which spaces, or which other ones.
                if rule.through_spaces() {
                    self.open_join_spaces(rule);
                    return;
                }
                if info.details.as_ref().and_then(|d| d.join_rule) == Some(rule) {
                    info.on_top = OnTop::Nothing;
                    return;
                }
                self.send_room_setting(
                    Change::JoinRule,
                    ManageCmd::SetJoinRule {
                        room_id,
                        rule,
                        add: Vec::new(),
                        remove: Vec::new(),
                    },
                    "Saving…",
                );
            }
            Some(SettingSubview::JoinSpaces { .. }) => self.toggle_join_space(idx),
            Some(SettingSubview::GuestAccess { selected }) => {
                let Some(&access) = RoomGuestAccess::ALL.get(idx) else {
                    return;
                };
                *selected = idx;
                if info.guests.known() == Some(&access) {
                    info.on_top = OnTop::Nothing;
                    return;
                }
                self.send_room_setting(
                    Change::GuestAccess(access),
                    ManageCmd::SetGuestAccess { room_id, access },
                    "Saving…",
                );
            }
            Some(SettingSubview::History { selected }) => {
                let Some(&visibility) = RoomHistory::ALL.get(idx) else {
                    return;
                };
                *selected = idx;
                if info.details.as_ref().and_then(|d| d.history_visibility) == Some(visibility) {
                    info.on_top = OnTop::Nothing;
                    return;
                }
                self.send_room_setting(
                    Change::HistoryVisibility,
                    ManageCmd::SetHistoryVisibility {
                        room_id,
                        visibility,
                    },
                    "Saving…",
                );
            }
            _ => {}
        }
    }

    pub(super) fn on_setting_slot(&mut self, slot: usize) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.busy.is_some() {
            return;
        }
        match info.on_top.page() {
            Some(SettingSubview::EncryptConfirm { .. }) => match slot {
                1 => self.submit_enable_encryption(),
                2 => info.on_top = OnTop::Nothing,
                _ => {}
            },
            Some(SettingSubview::Picture { .. }) => match slot {
                1 => self.submit_room_avatar(),
                2 => self.submit_remove_room_avatar(),
                3 => {
                    info.on_top = OnTop::Nothing;
                    self.bump_modal_gen();
                    self.fs_queries.clear_avatar_and_drops();
                }
                _ => {}
            },
            Some(SettingSubview::Addresses { .. }) => match slot {
                1 => self.create_local_alias(),
                2 => self.publish_input_alt_alias(),
                3 => self.clear_main_alias(),
                _ => {}
            },
            Some(SettingSubview::Permissions { .. }) => match slot {
                0 => self.submit_permissions(),
                1 => info.on_top = OnTop::Nothing,
                _ => {}
            },
            Some(SettingSubview::UpgradeConfirm { .. }) => match slot {
                1 => self.submit_upgrade(),
                2 => info.on_top = OnTop::Nothing,
                _ => {}
            },
            Some(SettingSubview::ListConfirm { .. }) => match slot {
                1 => self.set_listed(true),
                2 => info.on_top = OnTop::Nothing,
                _ => {}
            },
            Some(SettingSubview::JoinSpaces { .. }) => match slot {
                1 => self.submit_join_spaces(),
                2 => self.manage_escape(),
                _ => {}
            },
            _ => {}
        }
    }

    /// Upgrades the room of the room info, as confirmed: answered with the new room,
    /// which is opened (see `on_upgraded`).
    fn submit_upgrade(&mut self) {
        let (why, room_id) = match &self.modal {
            Some(Modal::RoomInfo(info)) => (info.upgrade_refused(), info.room_id.clone()),
            _ => return,
        };
        if let Some(why) = why {
            self.setting_view_error(why);
            return;
        }
        if !self.worker_live() {
            let offline_reason = self.offline_or_demo_reason();
            self.setting_view_error(offline_reason);
            return;
        }
        let request = self.next_request();
        if let Some(Modal::RoomInfo(info)) = &mut self.modal {
            info.error = None;
            info.notice = None;
            if let Some(SettingSubview::UpgradeConfirm { error, .. }) = info.on_top.page_mut() {
                *error = None;
            }
            info.wait_for(Pending::Upgrade(request), "Upgrading the room…");
        }
        self.note_upgrade(request);
        self.manage(ManageCmd::Upgrade { request, room_id });
    }

    fn submit_enable_encryption(&mut self) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if !info.setting_editable(RoomSetting::Encryption) {
            self.setting_view_error("Encryption cannot be turned on in this room.");
            return;
        }
        let room_id = info.room_id.clone();
        let typed = match info.on_top.page() {
            Some(SettingSubview::EncryptConfirm { confirm, .. }) => {
                confirm.as_str().trim().to_owned()
            }
            _ => return,
        };
        if typed != "ENCRYPT" {
            self.setting_view_error("Type ENCRYPT in capitals to turn encryption on.");
            return;
        }
        self.send_room_setting(
            Change::EnableEncryption,
            ManageCmd::EnableEncryption { room_id },
            "Turning encryption on…",
        );
    }

    pub(in crate::app) fn finish_room_picture_drop(
        &mut self,
        focus: usize,
        field_snapshot: &str,
        first_line: &str,
        result: Result<Option<std::path::PathBuf>, &'static str>,
    ) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.busy.is_some() {
            return;
        }
        let Some(SettingSubview::Picture {
            path,
            focus: cur_focus,
            error,
            notice,
            ..
        }) = info.on_top.page_mut()
        else {
            return;
        };
        if notice.as_deref() == Some("Looking…") {
            *notice = None;
        }
        match result {
            Ok(Some(dropped)) => {
                path.set(dropped.display().to_string());
                *cur_focus = 0;
                *error = None;
                *notice = Some("Image file ready — press Enter to upload.".to_owned());
            }
            Ok(None) => {
                if *cur_focus == 0
                    && focus == 0
                    && path.as_str() == field_snapshot
                    && path.paste(first_line).changed()
                {
                    *error = None;
                    *notice = None;
                }
            }
            Err(msg) => {
                *error = Some(msg.to_owned());
                *notice = None;
            }
        }
    }

    fn complete_room_avatar_path(&mut self) {
        let current = match &mut self.modal {
            Some(Modal::RoomInfo(info)) => match info.on_top.page_mut() {
                Some(SettingSubview::Picture {
                    path,
                    error,
                    notice,
                    ..
                }) => {
                    let current = path.as_str().to_owned();
                    if current.is_empty() {
                        *error = Some("Type the beginning of a file path first.".to_owned());
                        *notice = None;
                        return;
                    }
                    current
                }
                _ => return,
            },
            _ => return,
        };
        if self.fs_queries.path_complete.as_ref().is_some_and(|p| {
            p.target == crate::app::fs_query::PathFieldTarget::RoomPicture && p.current == current
        }) {
            return;
        }
        if let Some(Modal::RoomInfo(info)) = &mut self.modal
            && let Some(SettingSubview::Picture { error, notice, .. }) = info.on_top.page_mut()
        {
            *error = None;
            *notice = Some("Looking…".to_owned());
        }
        let id = self.fs_queries.alloc_id();
        self.fs_queries.path_complete = Some(crate::app::fs_query::PendingPathComplete {
            id,
            started_at: Instant::now(),
            modal_gen: self.modal_gen,
            target: crate::app::fs_query::PathFieldTarget::RoomPicture,
            current: current.clone(),
        });
        self.dispatch_fs_query(crate::app::fs_query::FsQuery {
            id,
            kind: crate::app::fs_query::FsQueryKind::PathFieldComplete {
                target: crate::app::fs_query::PathFieldTarget::RoomPicture,
                current,
            },
        });
    }

    pub(in crate::app) fn finish_room_avatar_complete(
        &mut self,
        current: &str,
        completion: Option<crate::upload::Completion>,
    ) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.busy.is_some() {
            return;
        }
        let Some(SettingSubview::Picture {
            path,
            error,
            notice,
            ..
        }) = info.on_top.page_mut()
        else {
            return;
        };
        if path.as_str() != current {
            return;
        }
        match completion {
            Some(completion) => {
                let changed = completion.text != current;
                let has_options = !completion.options.is_empty();
                if changed {
                    path.set(&completion.text);
                }
                if changed || has_options {
                    *error = None;
                    *notice = crate::app::format_completion_options(&completion.options);
                } else {
                    *error = Some("No file or folder starts with that path.".to_owned());
                    *notice = None;
                }
            }
            None => {
                *error = Some("No file or folder starts with that path.".to_owned());
                *notice = None;
            }
        }
    }

    fn submit_room_avatar(&mut self) {
        let limit = self.attach.limit;
        let browser = self.platform.is_browser();
        let (room_id, raw, picked) = match &self.modal {
            Some(Modal::RoomInfo(info)) => {
                if info.busy.is_some() {
                    return;
                }
                if !info.setting_editable(RoomSetting::Picture) {
                    self.setting_view_error(
                        "You do not have permission to change the room picture.",
                    );
                    return;
                }
                match info.on_top.page() {
                    Some(SettingSubview::Picture { path, picked, .. }) => (
                        info.room_id.clone(),
                        path.as_str().to_owned(),
                        picked.clone(),
                    ),
                    _ => return,
                }
            }
            _ => return,
        };
        if browser {
            // Nothing picked yet: Set picture (or Enter) opens the picker for one.
            let Some(source) = picked else {
                self.pick_files(true, false);
                return;
            };
            let source = match validate_avatar_source(&source, limit).map(|()| source) {
                Ok(source) => source,
                Err(err) => {
                    self.setting_view_error(err);
                    return;
                }
            };
            self.send_room_setting(
                Change::RoomAvatar,
                ManageCmd::SetRoomAvatar {
                    room_id,
                    source,
                    metadata: self.picture_metadata(),
                },
                "Uploading picture…",
            );
            return;
        }
        if raw.trim().is_empty() {
            self.setting_view_error("Enter an image file path first.");
            return;
        }
        if let Some(Modal::RoomInfo(info)) = &mut self.modal {
            info.busy = Some("Checking picture…");
            if let Some(SettingSubview::Picture { error, notice, .. }) = info.on_top.page_mut() {
                *error = None;
                *notice = None;
            }
        }
        let id = self.fs_queries.alloc_id();
        self.fs_queries.avatar_prepare = Some(crate::app::fs_query::PendingAvatarPrepare {
            id,
            started_at: Instant::now(),
            decoding_since: None,
            modal_gen: self.modal_gen,
            target: crate::app::fs_query::PathFieldTarget::RoomPicture,
            room_id: Some(room_id),
            raw: raw.clone(),
        });
        self.dispatch_fs_query(crate::app::fs_query::FsQuery {
            id,
            kind: crate::app::fs_query::FsQueryKind::AvatarPrepare {
                target: crate::app::fs_query::PathFieldTarget::RoomPicture,
                raw,
                limit,
            },
        });
    }

    pub(in crate::app) fn finish_room_avatar_prepare(
        &mut self,
        room_id: String,
        result: Result<std::path::PathBuf, String>,
    ) {
        let matches = match &mut self.modal {
            Some(Modal::RoomInfo(info))
                if info.room_id == room_id
                    && info.pending.is_none()
                    && matches!(info.on_top.page(), Some(SettingSubview::Picture { .. })) =>
            {
                info.busy = None;
                true
            }
            _ => false,
        };
        if !matches {
            return;
        }
        let path = match result {
            Ok(path) => path,
            Err(err) => {
                self.setting_view_error(err);
                return;
            }
        };
        self.send_room_setting(
            Change::RoomAvatar,
            ManageCmd::SetRoomAvatar {
                room_id,
                source: Source::Path(path),
                metadata: self.picture_metadata(),
            },
            "Uploading picture…",
        );
    }

    fn submit_remove_room_avatar(&mut self) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        if !info.setting_editable(RoomSetting::Picture) {
            self.setting_view_error("You do not have permission to change the room picture.");
            return;
        }
        if info.details.as_ref().is_none_or(|d| d.avatar_url.is_none()) {
            self.setting_view_error("This room has no picture to remove.");
            return;
        }
        let room_id = info.room_id.clone();
        self.send_room_setting(
            Change::RemoveRoomAvatar,
            ManageCmd::RemoveRoomAvatar { room_id },
            "Removing picture…",
        );
    }

    fn normalized_address_input(&mut self) -> Option<NormalizedAddressInput> {
        let (room_id, raw, own_hs, canonical, alts) = {
            let Some(Modal::RoomInfo(info)) = &self.modal else {
                return None;
            };
            let Some(details) = &info.details else {
                return None;
            };
            let Some(SettingSubview::Addresses { input, .. }) = info.on_top.page() else {
                return None;
            };
            (
                info.room_id.clone(),
                input.as_str().to_owned(),
                details.own_homeserver.clone(),
                details.canonical_alias.clone(),
                details.alt_aliases.clone(),
            )
        };
        match normalize_alias_input(&raw, own_hs.as_deref()) {
            Ok(alias) => Some(NormalizedAddressInput {
                room_id,
                alias,
                canonical,
                alts,
                own_hs,
            }),
            Err(err) => {
                self.setting_view_error(err);
                None
            }
        }
    }

    fn submit_addresses_update(&mut self, canonical: Option<String>, alt_aliases: Vec<String>) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        if !info.setting_editable(RoomSetting::Addresses) {
            self.setting_view_error("You do not have permission to edit room addresses.");
            return;
        }
        let room_id = info.room_id.clone();
        self.send_room_setting(
            Change::Addresses,
            ManageCmd::SetAddresses {
                room_id,
                canonical,
                alt_aliases,
            },
            "Saving addresses…",
        );
    }

    fn create_local_alias(&mut self) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        if !info.setting_editable(RoomSetting::Addresses) {
            self.setting_view_error("You do not have permission to edit room addresses.");
            return;
        }
        let Some(parsed) = self.normalized_address_input() else {
            return;
        };
        if let Some(hs) = parsed.own_hs.as_deref()
            && !parsed.alias.ends_with(&format!(":{hs}"))
        {
            self.setting_view_error(format!(
                "Local addresses must be on your homeserver (:{hs})."
            ));
            return;
        }
        self.send_room_setting(
            Change::CreateLocalAlias,
            ManageCmd::CreateLocalAlias {
                room_id: parsed.room_id,
                alias: parsed.alias,
            },
            "Creating local address…",
        );
    }

    fn publish_input_alt_alias(&mut self) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        if !info.setting_editable(RoomSetting::Addresses) {
            self.setting_view_error("You do not have permission to edit room addresses.");
            return;
        }
        let Some(mut parsed) = self.normalized_address_input() else {
            return;
        };
        if parsed.canonical.as_deref() == Some(parsed.alias.as_str()) {
            self.setting_view_error("That address is already the main address.");
            return;
        }
        if parsed.alts.contains(&parsed.alias) {
            self.setting_view_error("That address is already published as an alternate.");
            return;
        }
        parsed.alts.push(parsed.alias);
        self.submit_addresses_update(parsed.canonical, parsed.alts);
    }

    fn clear_main_alias(&mut self) {
        // The main address is the first of the list: the one that was shown goes, and not one
        // that has just taken its place.
        if !self.row_click_counts(Some(0)) {
            return;
        }
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        if !info.setting_editable(RoomSetting::Addresses) {
            self.setting_view_error("You do not have permission to edit room addresses.");
            return;
        }
        let Some(details) = &info.details else {
            return;
        };
        if details.canonical_alias.is_none() {
            return;
        }
        let alts = details.alt_aliases.clone();
        self.submit_addresses_update(None, alts);
    }

    pub(super) fn make_main_alias_at(&mut self, idx: usize) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        if info.busy.is_some() || !info.setting_editable(RoomSetting::Addresses) {
            return;
        }
        let Some(details) = &info.details else {
            return;
        };
        let entries = address_entries(details);
        let Some(entry) = entries.get(idx) else {
            return;
        };
        if entry.is_canonical {
            return;
        }
        let next_main = entry.alias.clone();
        let mut alts: Vec<String> = details
            .alt_aliases
            .iter()
            .filter(|a| *a != &next_main)
            .cloned()
            .collect();
        if let Some(prev) = &details.canonical_alias
            && prev != &next_main
            && !alts.contains(prev)
        {
            alts.push(prev.clone());
        }
        self.submit_addresses_update(Some(next_main), alts);
    }

    pub(super) fn publish_alt_alias_at(&mut self, idx: usize) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        if info.busy.is_some() || !info.setting_editable(RoomSetting::Addresses) {
            return;
        }
        let Some(details) = &info.details else {
            return;
        };
        let entries = address_entries(details);
        let Some(entry) = entries.get(idx) else {
            return;
        };
        if entry.is_canonical || entry.is_alt {
            return;
        }
        let canonical = details.canonical_alias.clone();
        let mut alts = details.alt_aliases.clone();
        alts.push(entry.alias.clone());
        self.submit_addresses_update(canonical, alts);
    }

    pub(super) fn unpublish_alias_at(&mut self, idx: usize) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        if info.busy.is_some() || !info.setting_editable(RoomSetting::Addresses) {
            return;
        }
        let Some(details) = &info.details else {
            return;
        };
        let entries = address_entries(details);
        let Some(entry) = entries.get(idx) else {
            return;
        };
        if !entry.is_canonical && !entry.is_alt {
            return;
        }
        let canonical = details
            .canonical_alias
            .clone()
            .filter(|a| a != &entry.alias);
        let alts = details
            .alt_aliases
            .iter()
            .filter(|a| *a != &entry.alias)
            .cloned()
            .collect();
        self.submit_addresses_update(canonical, alts);
    }

    pub(super) fn delete_local_alias_at(&mut self, idx: usize) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.busy.is_some() || !info.setting_editable(RoomSetting::Addresses) {
            return;
        }
        let room_id = info.room_id.clone();
        let Some(details) = &info.details else {
            return;
        };
        let entries = address_entries(details);
        let Some(entry) = entries.get(idx) else {
            return;
        };
        let own_hs = details.own_homeserver.as_deref();
        let local_on_own_hs =
            entry.is_local && own_hs.is_none_or(|hs| entry.alias.ends_with(&format!(":{hs}")));
        if !local_on_own_hs {
            self.setting_view_error("Only local addresses on your homeserver can be deleted here.");
            return;
        }
        let alias = entry.alias.clone();
        // (Asked is about the one that is highlighted.)
        if !info.may_delete(&alias) {
            return;
        }
        let Some(SettingSubview::Addresses { error, notice, .. }) = info.on_top.page_mut() else {
            return;
        };
        *error = None;
        *notice = None;
        if self.pressed(About::Address(alias.clone())) != Pressed::Yes {
            return;
        }
        self.send_room_setting(
            Change::DeleteLocalAlias,
            ManageCmd::DeleteLocalAlias { room_id, alias },
            "Deleting local address…",
        );
    }

    fn submit_permissions(&mut self) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        let Some(details) = &info.details else {
            return;
        };
        let Some(SettingSubview::Permissions { draft, .. }) = info.on_top.page() else {
            return;
        };
        if let Err(err) = validate_permissions_draft(details, draft) {
            self.setting_view_error(err);
            return;
        }
        let room_id = info.room_id.clone();
        let edit = *draft;
        self.send_room_setting(
            Change::Permissions,
            ManageCmd::SetPermissions { room_id, edit },
            "Saving permissions…",
        );
    }
}

struct NormalizedAddressInput {
    room_id: String,
    alias: String,
    canonical: Option<String>,
    alts: Vec<String>,
    own_hs: Option<String>,
}

fn step_focus(current: usize, stops: &[usize], step: isize) -> usize {
    let idx = stops.iter().position(|&s| s == current).unwrap_or(0) as isize;
    stops[(idx + step).rem_euclid(stops.len() as isize) as usize]
}

fn step_perm_level(current: i64, step: isize) -> i64 {
    let levels = PermAction::LEVELS;
    let idx = levels
        .iter()
        .position(|(level, _)| *level >= current)
        .unwrap_or(levels.len() - 1) as isize;
    let next_idx = (idx + step).clamp(0, levels.len() as isize - 1) as usize;
    levels[next_idx].0
}

/// The choice of who can join, on `rule` if it is one of them.
pub(super) fn join_rule_view(rule: Option<RoomJoinRule>) -> SettingSubview {
    let selected = rule
        .and_then(|rule| RoomJoinRule::EDITABLE.iter().position(|r| *r == rule))
        .unwrap_or(0);
    SettingSubview::JoinRule { selected }
}

#[cfg(test)]
mod tests;
