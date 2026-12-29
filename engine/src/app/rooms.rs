//! Room management on `App`: joining, direct chats, creating, inviting, leaving, and
//! the room info view. The popups' state lives in `crate::manage`.

mod answers;
mod invite;
mod new_room;
mod subviews;

use super::App;
use super::question::By;
use crate::action::{Action, Pane};
use crate::input::{InputEvent, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind};
use crate::lineedit::{EditKeys, LineEdit};
use crate::manage::{
    Click, Confirm, FIELD_MAX, InfoPopup, InfoRow, NAME_MAX, OnTop, Pending, PermAction,
    RoomSetting, SettingSubview, Stage, clean_input,
};
use crate::matrix::{
    Change, ManageCmd, MatrixCmd, MemberRole, NotifyLevel, RoomDetails, RoomMember,
};
use crate::modal::Modal;
use crate::model::{MsgKind, RoomKind};
use crate::person::PersonStep;
use crate::time::Instant;
use crate::ui::hit::InputTarget;
use crate::way_out::WayOut;
pub(super) use answers::TELL_LATER_MAX;
use std::time::Duration;
use subviews::join_rule_view;

/// A room that was joined or created shows up in the room list a moment later. Longer
/// than this and opening it by itself would come as a surprise.
pub(super) const OPEN_WITHIN: Duration = Duration::from_secs(60);
/// Said when the window was closed before the chat it had asked for could open.
const CHAT_MADE: &str = "Done: the room is in your room list";
pub(super) const NO_ACCOUNT: &str = "The demo has no account to do this with.";
/// Said where it is known that the user may not invite anybody to the room.
pub(super) const NO_INVITING: &str = "You are not allowed to invite people here";

#[derive(Default)]
pub struct ManageState {
    /// The room to open as soon as the room list has it, and since when. The chat that a
    /// "New chat" window waits for is that window's own ([`NewPopup::made`]).
    pending_open: Option<(String, Instant)>,
    /// Numbers the requests whose answers have to find the popup that asked.
    requests: u64,
    /// The space to select as soon as the room list has it, and since when.
    pub(super) pending_space: Option<(String, Instant)>,
    /// The demo's suggested rooms, by space and room id.
    pub(super) demo_suggested: Vec<(String, String)>,
    /// Leaving the app or the page with a message begun in the "New chat" window.
    pub(super) leaving: super::begun::Leaving,
}

/// Hand-written: the rooms and spaces waited for are named by their ids.
impl std::fmt::Debug for ManageState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManageState")
            .field("pending_open", &self.pending_open.is_some())
            .field("requests", &self.requests)
            .field("pending_space", &self.pending_space.is_some())
            .field("demo_suggested", &self.demo_suggested.len())
            .field("leaving", &self.leaving)
            .finish()
    }
}

impl ManageState {
    /// A session ended, and what was waited for in it with it.
    pub(super) fn reset_session(&mut self) {
        let Self {
            pending_open,
            // Counts on: a late answer is not the next session's.
            requests: _,
            pending_space,
            demo_suggested,
            leaving,
        } = self;
        *pending_open = None;
        *pending_space = None;
        demo_suggested.clear();
        *leaving = Default::default();
    }

    pub(super) fn record_pending_open(&mut self, room_id: String) {
        self.pending_open = Some((room_id, Instant::now()));
    }

    /// The number of the request made last.
    #[cfg(test)]
    pub(super) fn requests_for_test(&self) -> u64 {
        self.requests
    }
}

impl App {
    /// The room that room-level commands are about: the one under the cursor while
    /// the room list has the focus, otherwise the open one. The command palette
    /// describes its entries by the same rule.
    pub(super) fn target_room(&self) -> Option<usize> {
        if self.focus == Pane::Sidebar {
            self.cursor_room()
        } else {
            self.open_index()
        }
    }

    /// Name and kind of the room the room-level commands would act on now.
    pub(super) fn manage_target(&self) -> Option<(String, RoomKind)> {
        let room = self.rooms.get(self.target_room()?)?;
        Some((room.name.clone(), room.kind))
    }

    /// Sends a command to the worker; false in the demo or while the worker is down/restarting.
    pub(super) fn manage(&mut self, command: ManageCmd) -> bool {
        if !self.worker_live() {
            return false;
        }
        self.send_matrix(MatrixCmd::Manage(command));
        true
    }

    pub(super) fn next_request(&mut self) -> u64 {
        self.manage.requests += 1;
        self.manage.requests
    }

    pub(super) fn perform_manage(&mut self, action: Action) {
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "only called from App::perform for room-management actions"
        )]
        match action {
            Action::NewRoom => self.open_new(Stage::Choose),
            Action::InviteUser => self.open_new(Stage::Invite),
            Action::RoomInfo => self.open_info(self.target_room(), None),
            Action::SpaceInfo => self.open_selected_space_info(),
            Action::LeaveRoom => self.open_info(self.target_room(), Some(InfoRow::Leave)),
            Action::Manage(click) => self.manage_click(click),
            _ => {}
        }
    }

    // ----- room info -----------------------------------------------------------------

    /// Shows the room info for the room at `index`, with `select` selected.
    pub(super) fn open_info(&mut self, index: Option<usize>, select: Option<InfoRow>) {
        if self.modal.is_some() || self.images.viewer_open() {
            return;
        }
        let Some(room) = index.and_then(|index| self.rooms.get(index)) else {
            self.show_toast("No room is open");
            return;
        };
        let mut popup = InfoPopup::new(&room.id, &room.name, room.kind);
        popup.bridged = !room.bridges.is_empty();
        if self.is_demo() {
            popup.details = Some(demo_details(room));
            popup.demo_access();
        }
        let (in_space, can_add) = self.space_context(&room.id);
        popup.set_space_context(in_space, can_add);
        if let Some(row) = select {
            popup.select(row);
        }
        let room_id = room.id.clone();
        self.open_modal(Modal::RoomInfo(Box::new(popup)));
        self.manage(ManageCmd::Info { room_id });
    }

    /// "Decline" at the invitation that is open, "Withdraw" at the request to join: asks as
    /// the row for it in the room's Room info does, and there.
    pub(super) fn ask_to_give_up(&mut self, kind: RoomKind) {
        let there = self.room().is_some_and(|room| room.kind == kind);
        if !there || self.modal.is_some() {
            return;
        }
        if !self.is_demo() && !self.worker_live() {
            self.show_toast("Not connected; try again once reconnected");
            return;
        }
        self.ask_to_leave(self.open_index());
    }

    /// Room info of the room at `index` with the question whether to leave it, for a button
    /// or a command outside of that window.
    pub(super) fn ask_to_leave(&mut self, index: Option<usize>) {
        self.open_info(index, Some(InfoRow::Leave));
        if matches!(self.modal, Some(Modal::RoomInfo(_))) {
            self.row_asks(Confirm::Leave, By::Outside);
        }
    }

    /// Closes either room popup. What is under way on the server carries on.
    pub(super) fn close_manage(&mut self) {
        if matches!(self.modal, Some(Modal::New(_))) {
            self.cancel_user_search();
            self.cancel_dir_search();
        }
        if matches!(self.modal, Some(Modal::RoomInfo(_))) {
            self.manage(ManageCmd::StopInfo);
        }
        if matches!(self.modal, Some(Modal::New(_) | Modal::RoomInfo(_))) {
            self.modal = None;
            self.bump_modal_gen();
            self.fs_queries.clear_avatar_and_drops();
        }
    }

    /// Esc: one step back. A message that was written goes only when asked twice.
    pub(super) fn manage_escape(&mut self) {
        if self.message_holds_window() || self.escapes_question() {
            return;
        }
        if let Some(Modal::RoomInfo(info)) = &mut self.modal
            && info.pending.is_none()
            && info.busy.is_some()
            && self.fs_queries.avatar_prepare.is_some()
        {
            info.busy = None;
            self.fs_queries.clear_avatar_and_drops();
            return;
        }
        if let Some(Modal::New(popup)) = &mut self.modal
            && popup.busy.is_none()
            && popup.stage == Stage::Preview
            && popup.preview_from_browse
        {
            popup.go(Stage::Browse);
            return;
        }
        let back_to_choose = matches!(
            &self.modal,
            Some(Modal::New(popup))
                if popup.busy.is_none() && !popup.single && popup.stage != Stage::Choose
        );
        if back_to_choose {
            self.cancel_user_search();
            self.cancel_dir_search();
            if let Some(Modal::New(popup)) = &mut self.modal {
                popup.go(Stage::Choose);
            }
            return;
        }
        match &mut self.modal {
            Some(Modal::New(popup)) => {
                let made = popup.made.is_some();
                self.close_manage();
                if made {
                    self.show_toast(CHAT_MADE);
                }
            }
            Some(Modal::RoomInfo(info)) => {
                match std::mem::take(&mut info.on_top) {
                    // The spaces were opened from the join rules: back to those.
                    OnTop::Page(SettingSubview::JoinSpaces { rule, .. }) => {
                        info.error = None;
                        info.on_top = OnTop::Page(join_rule_view(Some(rule)));
                    }
                    OnTop::Page(_) => {
                        self.bump_modal_gen();
                        self.fs_queries.clear_avatar_and_drops();
                    }
                    OnTop::Field(..) | OnTop::Reason(_) | OnTop::Roles(_) => {}
                    OnTop::Nothing if !info.filter.is_empty() => {
                        info.set_filter(String::new());
                    }
                    OnTop::Nothing => self.close_manage(),
                }
            }
            _ => {}
        }
    }

    pub(super) fn on_manage_paste(&mut self, full_text: &str, first_line: &str) {
        let browser = self.platform.is_browser();
        match &mut self.modal {
            // All of it, as into the message box.
            Some(Modal::New(popup)) if popup.takes_message() => {
                popup.message.paste(full_text);
            }
            Some(Modal::New(popup)) if popup.busy.is_none() => {
                let search_stage = matches!(popup.stage, Stage::Direct | Stage::Invite);
                let browse_stage = popup.stage == Stage::Browse;
                if let Some(field) = popup.field_mut()
                    && field.paste(first_line).changed()
                {
                    popup.error = None;
                    if search_stage {
                        self.on_user_search_input_changed();
                    } else if browse_stage {
                        self.on_dir_search_input_changed();
                    }
                }
            }
            Some(Modal::RoomInfo(info)) => {
                if let Some(subview) = info.on_top.page_mut() {
                    if info.busy.is_some() {
                        return;
                    }
                    match subview {
                        SettingSubview::EncryptConfirm {
                            confirm,
                            focus,
                            error,
                        } => {
                            if *focus == 0 && confirm.paste(first_line).changed() {
                                *error = None;
                            }
                        }
                        // In the browser no pasted text names a file, and the field
                        // shows the name of the picture picked: files come through
                        // `on_files`.
                        SettingSubview::Picture { .. } if browser => {}
                        SettingSubview::Picture {
                            path,
                            focus,
                            error,
                            notice,
                            ..
                        } => {
                            if crate::upload::looks_like_dropped_paths(full_text) {
                                let snapshot = path.as_str().to_owned();
                                let cur_focus = *focus;
                                *error = None;
                                *notice = Some("Looking…".to_owned());
                                let id = self.fs_queries.alloc_id();
                                self.fs_queries.drop_single_file =
                                    Some(super::fs_query::PendingDropFile {
                                        id,
                                        started_at: Instant::now(),
                                        modal_gen: self.modal_gen,
                                        target: super::fs_query::DropFileTarget::RoomPicture,
                                        focus: cur_focus,
                                        field_snapshot: snapshot,
                                    });
                                self.dispatch_fs_query(super::fs_query::FsQuery {
                                    id,
                                    kind: super::fs_query::FsQueryKind::DropSingleFile {
                                        target: super::fs_query::DropFileTarget::RoomPicture,
                                        full_text: full_text.to_owned(),
                                        first_line: first_line.to_owned(),
                                    },
                                });
                            } else if *focus == 0 && path.paste(first_line).changed() {
                                *error = None;
                                *notice = None;
                            }
                        }
                        SettingSubview::Addresses {
                            input,
                            focus,
                            error,
                            notice,
                            ..
                        } => {
                            if *focus == 0 && input.paste(first_line).changed() {
                                *error = None;
                                *notice = None;
                            }
                        }
                        SettingSubview::JoinRule { .. }
                        | SettingSubview::JoinSpaces { .. }
                        | SettingSubview::GuestAccess { .. }
                        | SettingSubview::ListConfirm { .. }
                        | SettingSubview::History { .. }
                        | SettingSubview::Permissions { .. }
                        | SettingSubview::UpgradeConfirm { .. } => {}
                    }
                } else if let Some(prompt) = info.on_top.reason_mut() {
                    prompt.reason.paste(first_line);
                } else if let Some((_, edit)) = info.on_top.field_mut() {
                    edit.paste(first_line);
                } else {
                    info.apply_filter(|f| f.paste(first_line));
                }
            }
            _ => {}
        }
    }

    /// After a look around with the wheel, or in a window of a new size, the field that is
    /// open in the room info may be out of sight, and still has the keys. What is done next
    /// brings it back.
    pub(super) fn show_open_field(&mut self, event: &InputEvent) {
        let acts = match event {
            InputEvent::Mouse(mouse) => matches!(mouse.kind, MouseEventKind::Down(_)),
            InputEvent::Scroll { .. } | InputEvent::FocusGained | InputEvent::FocusLost => false,
            InputEvent::Key(key) => key.kind != KeyEventKind::Release,
            InputEvent::Paste(_)
            | InputEvent::Edit { .. }
            | InputEvent::Shell(_)
            | InputEvent::Resize(..) => true,
        };
        if acts
            && let Some(Modal::RoomInfo(info)) = &mut self.modal
            && info.on_top.field().is_some()
        {
            info.reveal = true;
        }
    }

    pub(super) fn on_manage_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        if matches!(self.modal, Some(Modal::New(_))) {
            return self.on_new_key(code, mods);
        }
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.on_top.page().is_some() {
            return self.on_setting_view_key(code, mods);
        }
        if info.on_top.reason().is_some() {
            if code == KeyCode::Enter && plain {
                self.person_reason_given();
            } else {
                self.type_in(InputTarget::BanReason, code, mods);
            }
            return;
        }
        if info.on_top.roles().is_some() {
            if code == KeyCode::Enter && plain {
                self.person_role_chosen();
            }
            return;
        }
        if let Some((row, _)) = info.on_top.field() {
            if code == KeyCode::Enter {
                self.submit_edit();
            } else {
                self.type_in(InputTarget::InfoEdit(row), code, mods);
            }
            return;
        }
        let row = info.current();
        // While the selected row is out of view for a filter that nobody matches,
        // the keys that would act on it edit the filter.
        let blind = info.typing_blind();
        let nobody = info.guard.nobody();
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Left | KeyCode::Right
                if matches!(row, Some(InfoRow::Notify | InfoRow::ImagePack(_)))
                    && plain
                    && !blind =>
            {
                if let Some(row) = row
                    && self.row_key_counts()
                {
                    self.info_activate(row, if code == KeyCode::Left { -1 } else { 1 });
                }
            }
            KeyCode::Left if row == Some(InfoRow::SettingsToggle) && plain && !blind => {
                if info.settings_open {
                    info.show_settings(false);
                    info.error = None;
                    info.notice = None;
                }
            }
            KeyCode::Right if row == Some(InfoRow::SettingsToggle) && plain && !blind => {
                if !info.settings_open {
                    info.show_settings(true);
                    info.error = None;
                    info.notice = None;
                    self.ask_access();
                }
            }
            // While a member filter is typed, a space belongs to it.
            KeyCode::Char(' ')
                if matches!(
                    row,
                    Some(
                        InfoRow::SettingsToggle
                            | InfoRow::Setting(RoomSetting::Direct | RoomSetting::Directory)
                            | InfoRow::ImagePack(_)
                    )
                ) && plain
                    && info.filter.is_empty() =>
            {
                if let Some(row) = row
                    && self.row_key_counts()
                {
                    self.info_activate(row, 0);
                }
            }
            // Not on a row that is out of view behind a filter nobody matches.
            KeyCode::Enter if !blind => {
                if let Some(row) = row
                    && self.row_key_counts()
                {
                    self.info_activate(row, 0);
                }
            }
            // Meant for the row that is gone, and no text for the filter.
            KeyCode::Delete if nobody && plain => {}
            KeyCode::Char(' ') if nobody && plain && info.filter.is_empty() => {}
            KeyCode::Delete if matches!(row, Some(InfoRow::Member(_))) && plain && !blind => {
                self.remove_or_unban_member()
            }
            KeyCode::Delete if matches!(row, Some(InfoRow::Child(_))) && plain && !blind => {
                self.remove_child()
            }
            KeyCode::Char(' ')
                if matches!(row, Some(InfoRow::Child(_))) && plain && info.filter.is_empty() =>
            {
                if self.row_key_counts() {
                    self.toggle_child_suggested();
                }
            }
            KeyCode::Delete if matches!(row, Some(InfoRow::KnockRequest(_))) && plain && !blind => {
                self.person_pressed(PersonStep::Decline)
            }
            // Keep App::binds in step with any Ctrl/Alt/F-key chord handled here.
            KeyCode::Char('i')
                if mods == KeyModifiers::ALT && matches!(row, Some(InfoRow::Member(_))) =>
            {
                self.toggle_ignore_member();
            }
            KeyCode::Char('b')
                if mods == KeyModifiers::ALT
                    && !blind
                    && matches!(row, Some(InfoRow::Member(_) | InfoRow::KnockRequest(_))) =>
            {
                self.ban_or_decline_for_good();
            }
            KeyCode::Char('r')
                if mods == KeyModifiers::ALT && matches!(row, Some(InfoRow::Member(_))) =>
            {
                self.person_pressed(PersonStep::Role);
            }
            _ => {
                let keys = EditKeys {
                    arrows: !info.row_has_arrows(),
                    home_end: false,
                    delete: blind
                        || !matches!(
                            row,
                            Some(InfoRow::Member(_) | InfoRow::KnockRequest(_) | InfoRow::Child(_))
                        ),
                    kill_to_end: true,
                };
                self.edit_line(InputTarget::InfoFilter, |field| {
                    field.handle_key(code, mods, keys)
                });
            }
        }
    }

    fn manage_click(&mut self, click: Click) {
        match click {
            Click::Stage(stage) => self.open_new(stage),
            Click::Slot(slot) => {
                if let Some(Modal::New(popup)) = &mut self.modal
                    && popup.busy.is_none()
                    && slot < popup.slots()
                {
                    if popup.stage == Stage::Choose {
                        popup.choice = slot;
                    } else {
                        popup.focus = slot;
                    }
                }
            }
            Click::Flip(slot) => {
                if let Some(Modal::New(popup)) = &mut self.modal
                    && popup.busy.is_none()
                    && slot < popup.slots()
                {
                    popup.focus = slot;
                    popup.flip(slot);
                }
            }
            Click::Submit => match &mut self.modal {
                Some(Modal::RoomInfo(info)) if info.on_top.reason().is_some() => {
                    self.person_reason_given();
                }
                Some(Modal::New(popup)) if popup.busy.is_none() => {
                    // The invitation's button is no slot of its own.
                    if popup.stage != Stage::Invite {
                        popup.focus = popup.slots() - 1;
                    }
                    self.submit_new();
                }
                _ => {}
            },
            Click::BrowseRow(index) => {
                if let Some(Modal::New(popup)) = &mut self.modal
                    && popup.stage == Stage::Browse
                    && popup.busy.is_none()
                    && index < popup.dir_results.len()
                {
                    popup.dir_place.selected = index;
                    self.preview_dir_entry();
                }
            }
            Click::BrowseAddress => {
                let address = match &self.modal {
                    Some(Modal::New(popup))
                        if popup.stage == Stage::Browse && popup.busy.is_none() =>
                    {
                        popup.dir_address()
                    }
                    _ => None,
                };
                if let Some(target) = address {
                    self.show_browse_target(target);
                }
            }
            Click::PreviewBtn(index) => {
                let btn = match &mut self.modal {
                    Some(Modal::New(popup))
                        if popup.stage == Stage::Preview && popup.busy.is_none() =>
                    {
                        let btn = popup.preview_buttons().get(index).copied();
                        if btn.is_some() {
                            popup.focus = usize::from(popup.preview_has_reason()) + index;
                        }
                        btn
                    }
                    _ => None,
                };
                if let Some(btn) = btn {
                    self.submit_preview_button(btn);
                }
            }
            Click::Row(index) | Click::Step(index, _) | Click::Select(index) => {
                let Some(Modal::RoomInfo(info)) = &self.modal else {
                    return;
                };
                let Some(row) = info.rows().get(index).copied() else {
                    return;
                };
                if !info.on_top.leaves_the_rows() {
                    return;
                }
                // Also where it only highlights the row: the next key acts on that.
                if !self.row_click_counts(Some(index)) {
                    return;
                }
                let Some(Modal::RoomInfo(info)) = &mut self.modal else {
                    return;
                };
                info.clear_subprompts();
                info.point_at(index);
                let step = if let Click::Step(_, step) = click {
                    step
                } else {
                    0
                };
                if !matches!(click, Click::Select(_)) {
                    self.info_activate(row, step);
                }
            }
            Click::MemberChat => {
                if let Some(Modal::RoomInfo(info)) = &self.modal
                    && let Some(row @ InfoRow::Member(_)) = info.current()
                {
                    self.open_member_direct_chat(row);
                }
            }
            Click::MemberRemove => self.person_pressed(PersonStep::Remove),
            Click::MemberBan => self.person_pressed(PersonStep::Ban),
            Click::MemberUnban => self.person_pressed(PersonStep::Unban),
            Click::MemberRole => self.person_pressed(PersonStep::Role),
            Click::RoleOption(index) => self.person_role_picked(index),
            Click::MemberIgnore => self.toggle_ignore_member(),
            Click::KnockAccept => {
                if self.row_click_counts(None) {
                    self.person_pressed(PersonStep::Accept);
                }
            }
            Click::KnockDecline => self.person_pressed(PersonStep::Decline),
            Click::KnockBan => self.person_pressed(PersonStep::BanKnock),
            Click::Favourite => self.toggle_room_tag(false),
            Click::LowPriority => self.toggle_room_tag(true),
            // The name above the messages is the open room's, wherever the focus is.
            Click::OpenInfo => {
                self.open_info(self.open_index(), None);
            }
            Click::SettingChoice(idx) => self.on_setting_choice(idx),
            Click::SettingSlot(slot) => self.on_setting_slot(slot),
            Click::AddressRow(idx) => {
                // The next key acts on the row.
                if !self.row_click_counts(Some(idx)) {
                    return;
                }
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.busy.is_none()
                    && let Some(SettingSubview::Addresses {
                        selected,
                        error,
                        notice,
                        ..
                    }) = info.on_top.page_mut()
                {
                    *selected = idx;
                    info.address_guard.chosen(idx);
                    *error = None;
                    *notice = None;
                    self.asking.withdraw();
                }
            }
            Click::AddressMakeMain(idx) => {
                if self.row_click_counts(Some(idx)) {
                    self.make_main_alias_at(idx);
                }
            }
            Click::AddressPublishAlt(idx) => {
                if self.row_click_counts(Some(idx)) {
                    self.publish_alt_alias_at(idx);
                }
            }
            Click::AddressUnpublish(idx) => {
                if self.row_click_counts(Some(idx)) {
                    self.unpublish_alias_at(idx);
                }
            }
            Click::AddressDeleteLocal(idx) => {
                if self.row_click_counts(Some(idx)) {
                    self.delete_local_alias_at(idx);
                }
            }
            Click::AddToSpace => self.add_target_room_to_space(),
            // Asked in the room's info, as leaving is.
            Click::RemoveFromSpace => {
                self.open_info(self.target_room(), Some(InfoRow::RemoveFromSpace));
            }
            Click::AddRoomToSpace => self.add_room_to_selected_space(),
            Click::ChildOpen => {
                if let Some(Modal::RoomInfo(info)) = &self.modal
                    && info.busy.is_none()
                    && let Some(row @ InfoRow::Child(_)) = info.current()
                {
                    self.open_child(row);
                }
            }
            Click::ChildSuggest => {
                if self.row_click_counts(None) {
                    self.toggle_child_suggested();
                }
            }
            Click::ChildRemove => self.remove_child(),
            Click::PermSet(row_idx, level) => {
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.busy.is_none()
                    && info.setting_editable(RoomSetting::Permissions)
                    && let Some(action) = PermAction::ALL.get(row_idx).copied()
                    && let Some(SettingSubview::Permissions {
                        draft,
                        selected,
                        error,
                    }) = info.on_top.page_mut()
                {
                    *selected = row_idx;
                    action.set(&mut draft.next, level);
                    *error = None;
                }
            }
        }
    }

    fn toggle_room_tag(&mut self, low_priority: bool) {
        let Some(room) = self.target_room().and_then(|index| self.rooms.get(index)) else {
            self.show_toast("No room is open");
            return;
        };
        if room.is_pending() {
            self.show_toast(room.kind.pending_hint());
            return;
        }
        let room_id = room.id.clone();
        let command = if low_priority {
            ManageCmd::SetLowPriority {
                room_id,
                on: room.kind != RoomKind::LowPriority,
            }
        } else {
            ManageCmd::SetFavourite {
                room_id,
                on: room.kind != RoomKind::Favourite,
            }
        };
        let offline_reason = self.offline_or_demo_reason();
        if !self.manage(command) {
            self.show_toast(offline_reason);
        }
    }

    /// Does what the row is for. `step` is the direction for rows with a value to
    /// change; 0 for Enter or a click.
    fn info_activate(&mut self, row: InfoRow, step: i8) {
        self.check_question();
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.busy.is_some() {
            return;
        }
        info.error = None;
        info.notice = None;
        let room_id = info.room_id.clone();
        // Nothing is changed, shown as changed or asked about where there is no
        // account to do it with.
        let sends = !matches!(
            row,
            InfoRow::Name
                | InfoRow::OwnName
                | InfoRow::Topic
                | InfoRow::Invite
                | InfoRow::Pinned
                | InfoRow::Gallery
                | InfoRow::SettingsToggle
                | InfoRow::Member(_)
                // The demo changes its own space.
                | InfoRow::AddToSpace
                | InfoRow::RemoveFromSpace
                | InfoRow::AddChild
                | InfoRow::Child(_)
        ) && !matches!(row, InfoRow::Setting(s) if s != RoomSetting::Direct);
        if sends && !connected {
            return self.refuse(offline_reason);
        }
        let (command, pending, busy) = match row {
            InfoRow::Favourite | InfoRow::LowPriority => {
                let low_priority = row == InfoRow::LowPriority;
                let on = !info.details.as_ref().map_or(
                    if low_priority {
                        info.kind == RoomKind::LowPriority
                    } else {
                        info.kind == RoomKind::Favourite
                    },
                    |details| {
                        if low_priority {
                            details.low_priority
                        } else {
                            details.favourite
                        }
                    },
                );
                // Shown at once; the server's answer corrects it if need be.
                if let Some(details) = &mut info.details {
                    if low_priority {
                        details.low_priority = on;
                        if on {
                            details.favourite = false;
                        }
                    } else {
                        details.favourite = on;
                        if on {
                            details.low_priority = false;
                        }
                    }
                }
                let (cmd, change) = if low_priority {
                    (
                        ManageCmd::SetLowPriority { room_id, on },
                        Change::LowPriority(on),
                    )
                } else {
                    (
                        ManageCmd::SetFavourite { room_id, on },
                        Change::Favourite(on),
                    )
                };
                (cmd, Pending::Change(change), "Saving…")
            }
            InfoRow::Notify => {
                let Some(details) = &mut info.details else {
                    return;
                };
                let levels = NotifyLevel::ALL;
                let at = levels
                    .iter()
                    .position(|level| Some(*level) == details.notify)
                    .unwrap_or(0) as isize;
                let step = if step < 0 { -1 } else { 1 };
                let level = levels[(at + step).rem_euclid(levels.len() as isize) as usize];
                details.notify = Some(level);
                (
                    ManageCmd::SetNotify { room_id, level },
                    Pending::Change(Change::Notify),
                    "Saving…",
                )
            }
            InfoRow::Name | InfoRow::OwnName | InfoRow::Topic => {
                let current = info
                    .details
                    .as_ref()
                    .map_or(String::new(), |details| match row {
                        InfoRow::Name => details.name.clone(),
                        InfoRow::OwnName => details.own_display_name.clone().unwrap_or_default(),
                        InfoRow::Topic
                        | InfoRow::Favourite
                        | InfoRow::LowPriority
                        | InfoRow::Pinned
                        | InfoRow::Gallery
                        | InfoRow::Notify
                        | InfoRow::Invite
                        | InfoRow::AddToSpace
                        | InfoRow::RemoveFromSpace
                        | InfoRow::Leave
                        | InfoRow::KnockRequest(_)
                        | InfoRow::AddChild
                        | InfoRow::Child(_)
                        | InfoRow::ImagePack(_)
                        | InfoRow::SettingsToggle
                        | InfoRow::Setting(_)
                        | InfoRow::Member(_) => crate::text::sanitize_line(&details.topic),
                    });
                // A name stops where sending would refuse it.
                let limit = if row == InfoRow::Topic {
                    FIELD_MAX
                } else {
                    NAME_MAX
                };
                info.on_top = OnTop::Field(row, LineEdit::with_text(current).with_max_bytes(limit));
                // Its row may be out of sight, after a look around with the wheel.
                info.reveal = true;
                return;
            }
            InfoRow::Pinned => return self.open_pinned_of(&room_id),
            InfoRow::Gallery => return self.open_gallery_of(&room_id),
            InfoRow::Invite => return self.open_new(Stage::Invite),
            InfoRow::Leave => {
                let way = WayOut::from(info.kind);
                if !self.row_pressed(Confirm::Leave) {
                    return;
                }
                (ManageCmd::Leave { room_id }, Pending::Leave, way.busy())
            }
            InfoRow::KnockRequest(_) => return self.person_pressed(PersonStep::Accept),
            InfoRow::AddToSpace => return self.add_to_space_from_info(),
            InfoRow::RemoveFromSpace => {
                let Some(space) = &info.in_space else {
                    return;
                };
                if !space.can_edit {
                    let why = format!("You are not allowed to take rooms out of {}.", space.name);
                    return self.refuse(why);
                }
                let question = Confirm::RemoveFromSpace(space.id.clone());
                if self.row_pressed(question) {
                    self.remove_from_selected_space();
                }
                return;
            }
            InfoRow::AddChild => return self.add_child_from_info(),
            InfoRow::Child(_) => return self.open_child(row),
            InfoRow::ImagePack(idx) => {
                let Some(pack) = info
                    .details
                    .as_mut()
                    .and_then(|d| d.image_packs.get_mut(idx))
                else {
                    return;
                };
                let next = !pack.is_enabled_globally;
                pack.is_enabled_globally = next;
                let state_key = pack.state_key.clone();
                self.send_matrix(MatrixCmd::SetImagePackEnabledGlobally {
                    room_id,
                    state_key,
                    enabled: next,
                });
                return;
            }
            InfoRow::SettingsToggle => {
                info.show_settings(!info.settings_open);
                if info.settings_open {
                    self.ask_access();
                }
                return;
            }
            InfoRow::Setting(RoomSetting::Direct) => {
                let Some(details) = &mut info.details else {
                    return;
                };
                let next = !details.direct;
                details.direct = next;
                (
                    ManageCmd::SetDirect {
                        room_id,
                        direct: next,
                    },
                    Pending::Change(Change::Direct(next)),
                    "Saving…",
                )
            }
            InfoRow::Setting(setting) => return self.activate_room_setting(setting),
            InfoRow::Member(_) => {
                return self.open_user_info_from_room_member(row);
            }
        };
        if let Some(Modal::RoomInfo(info)) = &mut self.modal {
            info.wait_for(pending, busy);
        }
        self.manage(command);
    }

    /// Fast direct-chat shortcut from Room Info's `" chat "` pill.
    fn open_member_direct_chat(&mut self, row: InfoRow) {
        let own = self.user_id.clone();
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let request = self.next_request();
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.busy.is_some() || !info.on_top.leaves_the_rows() {
            return;
        }
        info.error = None;
        if !connected {
            return self.refuse(offline_reason);
        }
        let Some(member) = info.member(row) else {
            return;
        };
        if member.own || own.as_deref() == Some(&member.user_id) {
            return self.refuse("That is you.");
        }
        let user_id = member.user_id.clone();
        let question = Confirm::NewChat(user_id.clone());
        if self.row_question() == Some(&question) {
            if self.row_pressed(question) {
                self.start_chat_with(&user_id);
            }
            return;
        }
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        info.wait_for(Pending::Chat(request), "Opening the chat…");
        self.manage(ManageCmd::DirectChat {
            request,
            user_id,
            create: false,
        });
    }

    /// Del on a member: lets a banned one back in, or removes them.
    fn remove_or_unban_member(&mut self) {
        let banned = matches!(
            &self.modal,
            Some(Modal::RoomInfo(info))
                if info.selected_member().is_some_and(|member| member.banned)
        );
        self.person_pressed(match banned {
            true => PersonStep::Unban,
            false => PersonStep::Remove,
        });
    }

    /// Alt-B on a member, or on a request to join.
    fn ban_or_decline_for_good(&mut self) {
        let asks = matches!(
            &self.modal,
            Some(Modal::RoomInfo(info)) if info.selected_knock_request().is_some()
        );
        self.person_pressed(match asks {
            true => PersonStep::BanKnock,
            false => PersonStep::Ban,
        });
    }

    fn toggle_ignore_member(&mut self) {
        let ignored = matches!(
            &self.modal,
            Some(Modal::RoomInfo(info)) if info
                .selected_member()
                .is_some_and(|member| self.ignored_users.contains(&member.user_id))
        );
        self.person_pressed(match ignored {
            true => PersonStep::Unignore,
            false => PersonStep::Ignore,
        });
    }

    /// Enter while the name or topic is being typed.
    fn submit_edit(&mut self) {
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        let Some((row, text)) = info.on_top.field() else {
            return;
        };
        let text = clean_input(text.trim());
        let room_id = info.room_id.clone();
        let unchanged = info.details.as_ref().is_some_and(|details| match row {
            InfoRow::Name => details.name == text,
            InfoRow::OwnName => {
                crate::text::sanitize_line(details.own_display_name.as_deref().unwrap_or(""))
                    == text
            }
            InfoRow::Topic
            | InfoRow::Favourite
            | InfoRow::LowPriority
            | InfoRow::Pinned
            | InfoRow::Gallery
            | InfoRow::Notify
            | InfoRow::Invite
            | InfoRow::AddToSpace
            | InfoRow::RemoveFromSpace
            | InfoRow::Leave
            | InfoRow::KnockRequest(_)
            | InfoRow::AddChild
            | InfoRow::Child(_)
            | InfoRow::ImagePack(_)
            | InfoRow::SettingsToggle
            | InfoRow::Setting(_)
            | InfoRow::Member(_) => crate::text::sanitize_line(&details.topic) == text,
        });
        if unchanged {
            info.on_top = OnTop::Nothing;
            return;
        }
        let (command, change) = match room_text_change(row, room_id, text) {
            Ok(change) => change,
            Err(error) => {
                info.error = Some(error.to_owned());
                return;
            }
        };
        info.on_top = OnTop::Nothing;
        if !connected {
            info.error = Some(offline_reason.to_owned());
            return;
        }
        info.error = None;
        info.wait_for(Pending::Change(change), "Saving…");
        self.manage(command);
    }
}

/// What setting the room's name (`InfoRow::Name`), its topic (`InfoRow::Topic`) or
/// one's own name in it (`InfoRow::OwnName`) to `text` sends, after the checks every
/// way of doing so shares. `text` has been through `clean_input` already.
pub(super) fn room_text_change(
    row: InfoRow,
    room_id: String,
    text: String,
) -> Result<(ManageCmd, Change), &'static str> {
    match row {
        InfoRow::Name if text.is_empty() => Err("A room needs a name."),
        InfoRow::Name | InfoRow::OwnName if text.len() > NAME_MAX => Err("That name is too long."),
        _ if text.len() > FIELD_MAX => Err("That is too long."),
        InfoRow::Name => Ok((
            ManageCmd::SetName {
                room_id,
                name: text,
            },
            Change::Name,
        )),
        InfoRow::OwnName => Ok((
            ManageCmd::SetOwnName {
                room_id,
                name: (!text.is_empty()).then_some(text),
            },
            Change::OwnName,
        )),
        InfoRow::Topic
        | InfoRow::Favourite
        | InfoRow::LowPriority
        | InfoRow::Pinned
        | InfoRow::Gallery
        | InfoRow::Notify
        | InfoRow::Invite
        | InfoRow::AddToSpace
        | InfoRow::RemoveFromSpace
        | InfoRow::Leave
        | InfoRow::KnockRequest(_)
        | InfoRow::AddChild
        | InfoRow::Child(_)
        | InfoRow::ImagePack(_)
        | InfoRow::SettingsToggle
        | InfoRow::Setting(_)
        | InfoRow::Member(_) => Ok((
            ManageCmd::SetTopic {
                room_id,
                topic: text,
            },
            Change::Topic,
        )),
    }
}

/// The demo's rooms have no server to ask: everyone who wrote is a member.
fn demo_details(room: &crate::model::Room) -> RoomDetails {
    let mut members: Vec<RoomMember> = Vec::new();
    for message in &room.messages {
        if matches!(message.kind, MsgKind::System | MsgKind::ReadMarker)
            || message.sender.is_empty()
            || members.iter().any(|member| member.name == message.sender)
        {
            continue;
        }
        members.push(RoomMember {
            user_id: format!("@{}:example.org", message.sender),
            name: message.sender.clone(),
            role: if members.is_empty() {
                MemberRole::Admin
            } else {
                MemberRole::User
            },
            power_level: if members.is_empty() { 100 } else { 0 },
            invited: false,
            own: message.own,
            removable: false,
            ..RoomMember::default()
        });
    }
    RoomDetails {
        name: room.name.clone(),
        topic: "Demo data. Log in to see your own rooms.".to_owned(),
        alias: (room.kind != RoomKind::Person).then(|| format!("#{}:example.org", room.name)),
        encrypted: Some(room.kind == RoomKind::Person),
        direct: room.kind == RoomKind::Person,
        joined: members.len() as u64,
        invited: 0,
        favourite: room.kind == RoomKind::Favourite,
        low_priority: room.kind == RoomKind::LowPriority,
        notify: Some(NotifyLevel::All),
        can_rename: false,
        can_set_topic: false,
        can_invite: false,
        members,
        ..RoomDetails::default()
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(ManageState {
    pending_open,
    requests,
    pending_space,
    demo_suggested,
    leaving,
});

#[cfg(test)]
mod tests;
