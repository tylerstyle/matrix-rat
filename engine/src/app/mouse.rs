//! Clicks, drags and the wheel: what lies under the pointer was noted while drawing (`HitMap` in
//! `ui/hit.rs`), and most of it becomes an `Action` as a key does. Also the pointer's shape in the
//! browser. What a second click of a double click may do is in `twice.rs`, and which list the
//! wheel moves in a window in `lists.rs`.

use super::App;
use crate::action::{Action, Pane};
use crate::input::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crate::modal::{Modal, ReportForm, Setting};
use crate::ui::hit::{Button, HitId, InputTarget};
use crate::ui::{SIDEBAR_MIN, max_sidebar};

const WHEEL_LINES: usize = 3;

/// Pointer cursor hint for fine-pointer browser hover over `#term`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorHint {
    #[default]
    Default,
    Pointer,
    Text,
    ColResize,
}

/// Step specification for [`App::scroll_at`]: either a discrete terminal wheel notch
/// (using each target's default step) or an exact signed browser line count.
#[derive(Clone, Copy)]
pub(super) enum ScrollAmount {
    Notch { up: bool },
    Lines(i16),
}

impl ScrollAmount {
    pub(super) fn is_up(self) -> bool {
        match self {
            Self::Notch { up } => up,
            Self::Lines(lines) => lines < 0,
        }
    }

    pub(super) fn delta(self, notch_step: isize) -> isize {
        match self {
            Self::Notch { up } => {
                if up {
                    -notch_step
                } else {
                    notch_step
                }
            }
            Self::Lines(lines) => isize::from(lines),
        }
    }

    fn abs_lines(self, notch_step: usize) -> usize {
        match self {
            Self::Notch { .. } => notch_step,
            Self::Lines(lines) => usize::from(lines.unsigned_abs()),
        }
    }
}

impl App {
    /// Pointer cursor hint for fine-pointer browser hover over `#term`.
    pub fn cursor_kind_at(&self, col: u16, row: u16) -> CursorHint {
        let Some(hit) = self.hits.at(col, row) else {
            return CursorHint::Default;
        };
        match hit {
            HitId::Splitter => CursorHint::ColResize,
            HitId::ComposerText
            | HitId::Pane(Pane::Composer)
            | HitId::RoomFilter
            | HitId::Input(_) => CursorHint::Text,
            HitId::Pane(Pane::Sidebar | Pane::Timeline)
            | HitId::Backdrop
            | HitId::Overlay
            | HitId::SavedGap
            | HitId::Message(_) => CursorHint::Default,
            HitId::Field(_) => {
                if matches!(&self.modal, Some(Modal::Login(form)) if form.busy.is_some()) {
                    CursorHint::Default
                } else {
                    CursorHint::Pointer
                }
            }
            HitId::Room(_)
            | HitId::BarRoom(_)
            | HitId::Reaction(_, _)
            | HitId::Link(_, _)
            | HitId::InputLabel(_)
            | HitId::Emoji(_)
            | HitId::Setting(_, _)
            | HitId::Button(_)
            | HitId::Do(_)
            | HitId::PopupEscape
            | HitId::Image(_)
            | HitId::PlayMedia(_)
            | HitId::NoteButton(_, _)
            | HitId::CopyCode(_, _)
            | HitId::Thread(_)
            | HitId::ReplyQuote(_)
            | HitId::Attachment(_)
            | HitId::AttachmentPlay(_)
            | HitId::Palette(_)
            | HitId::GlobalSearch(_)
            | HitId::Complete(_)
            | HitId::Menu(_)
            | HitId::KeybindRow(_)
            | HitId::KeybindBtn(_)
            | HitId::IgnoredRow(_)
            | HitId::IgnoredUnignore(_)
            | HitId::ReportIgnoreToggle
            | HitId::ReportSubmit
            | HitId::UserSearchRow(_)
            | HitId::UserSearchInfo(_)
            | HitId::Sender(_)
            | HitId::UserInfoRow(_)
            | HitId::UserInfoCopy
            | HitId::UserInfoBanSubmit
            | HitId::UserInfoRoleOption(_)
            | HitId::OwnProfileSlot(_)
            | HitId::PinnedRow(_)
            | HitId::PinnedUnpin(_)
            | HitId::ReasonConfirmBtn(_)
            | HitId::Toast
            | HitId::ToastDetails
            | HitId::PollAnswer(_, _)
            | HitId::PollFormSlot(_)
            | HitId::PollFormRemove(_)
            | HitId::PollFormMaxStep(_)
            | HitId::PollVoteAnswer(_)
            | HitId::PollVoteBtn(_)
            | HitId::StickerRow(_)
            | HitId::StickerPackGlobal
            | HitId::EmojiPackGlobal(_)
            | HitId::EmojiCategory(_)
            | HitId::QuickReact(_)
            | HitId::QuickReactMore
            | HitId::DetailsFlip
            | HitId::DetailsCopy
            | HitId::DoctorCopy
            | HitId::CrashNoteView
            | HitId::CrashNoteCopy
            | HitId::CrashNoteHide
            | HitId::CrashNoteClear
            | HitId::PasteText
            | HitId::ThreadRow(_)
            | HitId::ThreadsMore
            | HitId::ThreadsMine
            | HitId::GalleryRow(_)
            | HitId::GalleryMore
            | HitId::ViewerStep(_)
            | HitId::ViewerPlay
            | HitId::Collect(_)
            | HitId::KeywordRow(_)
            | HitId::KeywordRemove(_)
            | HitId::SavedRow(_)
            | HitId::SavedRemind(_)
            | HitId::SavedRemove(_)
            | HitId::ReminderChoice(_)
            | HitId::ReminderDue
            | HitId::StatusMentions
            | HitId::StatusPlayback
            | HitId::AudioSpeed
            | HitId::StatusRecording
            | HitId::StatusUpload
            | HitId::UpdateReload
            | HitId::WorkerRestart
            | HitId::KeyBar(_)
            | HitId::ComposerSend => CursorHint::Pointer,
        }
    }

    /// Pane bucket under `(column, row)` for resetting browser wheel fractional remainders
    /// when the pointer moves between panes or into/out of a modal or help screen.
    pub fn scroll_pane_key(&self, column: u16, row: u16) -> u8 {
        if self.modal.is_some() {
            return 3;
        }
        if self.help_open {
            return 4;
        }
        match self.hits.pane_at(column, row) {
            Some(Pane::Sidebar) => 1,
            Some(Pane::Timeline) => 2,
            _ => 0,
        }
    }

    pub(super) fn on_mouse(&mut self, mouse: MouseEvent) {
        let hit_rect = self.hits.at_rect(mouse.column, mouse.row);
        let hit = hit_rect.map(|(_, id)| id);
        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
            && hit != Some(HitId::Do(Action::RecordVoice))
        {
            self.clear_held_mic();
        }
        if let Some(HitId::KeyBar(key)) = hit
            && matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
        {
            if let Some(event) = self.press_bar_key(key) {
                self.on_event(event);
            }
            return;
        }
        if matches!(mouse.kind, MouseEventKind::Down(_)) {
            self.enter_let_go();
        }
        if self.menu_mouse(&mouse, hit) {
            return;
        }
        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) && self.clicked_unseen(hit)
        {
            return;
        }
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.dirty = true;
                // An open popup covers everything else with its backdrop, so only its
                // own controls can be hit.
                match hit {
                    Some(HitId::PopupEscape) => {
                        if self.modal.is_some() {
                            self.close_modal();
                        } else if self.help_open {
                            self.help_open = false;
                        }
                    }
                    Some(HitId::Backdrop) => {
                        // Dismiss only the topmost overlay (modal -> help -> viewer), so
                        // closing a palette or help opened over the picture viewer leaves
                        // the viewer intact underneath.
                        if self.modal.is_some() {
                            // A stray tap beside Login, Recovery or Verify must not cancel
                            // a login, dismiss the recovery key, decline a running
                            // verification or stop a device that is being added; UserInfo and
                            // OwnProfile ignore a stray tap while waiting for the server,
                            // and RoomInfo right after a button beside it opened it.
                            // Every other popup steps back or closes through the same
                            // `close_modal()` path as Esc.
                            let stray_ignored = matches!(
                                &self.modal,
                                Some(Modal::Login(_) | Modal::Recovery(_) | Modal::Verify(_))
                            ) || matches!(
                                &self.modal,
                                Some(Modal::UserInfo(p)) if p.busy.is_some()
                            ) || matches!(
                                &self.modal,
                                Some(Modal::OwnProfile(p)) if p.busy.is_some()
                            ) || matches!(
                                &self.modal,
                                Some(Modal::RoomInfo(_)) if self.asking.opened_the_window()
                            ) || self.grant_running();
                            if !stray_ignored {
                                self.close_modal();
                            }
                        } else if self.help_open {
                            self.help_open = false;
                        } else if self.video_open() {
                            self.close_video();
                        } else {
                            self.close_viewer();
                        }
                    }
                    Some(HitId::Field(slot)) => match &mut self.modal {
                        Some(Modal::Login(_)) => {
                            self.move_login_focus(|form| form.focus_slot(slot));
                        }
                        Some(Modal::Verify(popup)) => {
                            popup.field_focused = true;
                            popup.focus = None;
                        }
                        Some(Modal::Report(form)) if slot < form.slots() => {
                            form.focus = slot;
                        }
                        Some(Modal::ReasonConfirm(popup))
                            if slot == crate::modal::ReasonConfirmPopup::REASON =>
                        {
                            popup.focus_reason();
                        }
                        _ => {}
                    },
                    Some(HitId::Input(target)) => {
                        let rel_col = hit_rect
                            .map_or(0, |(rect, _)| mouse.column.saturating_sub(rect.x) as usize);
                        self.click_input(target, Some(rel_col));
                    }
                    // The label of a field: the field is focused, its caret stays.
                    Some(HitId::InputLabel(target)) => self.click_input(target, None),
                    Some(HitId::Emoji(index)) => {
                        let keep_open = mouse.modifiers.contains(KeyModifiers::SHIFT);
                        self.pick_emoji(index, keep_open);
                    }
                    Some(HitId::EmojiPackGlobal(sec_idx)) => {
                        self.toggle_emoji_pack_at_section(sec_idx);
                    }
                    // Handled above in `menu_mouse` while a menu or QuickReact is open.
                    Some(HitId::QuickReact(_) | HitId::QuickReactMore) => {}
                    Some(HitId::EmojiCategory(idx)) => {
                        if let Some(Modal::Emoji(picker)) = &mut self.modal
                            && let Some(cat) = crate::emoji::EmojiCategory::ALL.get(idx).copied()
                        {
                            picker.set_category(cat);
                        }
                    }
                    Some(HitId::Setting(index, delta)) => {
                        if let Some(Modal::Settings(menu)) = &mut self.modal
                            && let Some(setting) = Setting::ALL.get(index).copied()
                            && menu.shows(setting)
                        {
                            if menu.selected != index {
                                menu.selected = index;
                                menu.editing = None;
                            }
                            if menu.editing.is_none() {
                                self.change_setting(setting, delta);
                            }
                        }
                    }
                    Some(HitId::Splitter) => self.dragging_splitter = true,
                    Some(HitId::Room(index)) => self.open_room(index),
                    // The room list is out of sight: it follows to the room, out of
                    // a space the room is not in.
                    Some(HitId::BarRoom(index)) => self.show_room(index),
                    Some(HitId::RoomFilter) => {
                        self.cancel_pending_jump();
                        self.set_focus(Pane::Sidebar);
                        self.sidebar.filter_active = true;
                        self.sidebar.filter_opened = true;
                        if let Some((rect, _)) = hit_rect {
                            let rel_col =
                                mouse.column.saturating_sub(rect.x.saturating_add(3)) as usize;
                            self.sidebar.filter.place(rel_col, false);
                        }
                    }
                    Some(HitId::Message(index)) => {
                        self.cancel_pending_jump();
                        self.set_focus(Pane::Timeline);
                        if self.selectable(index) {
                            self.timeline.selected = Some(index);
                        }
                    }
                    Some(HitId::Reaction(msg, reaction)) => {
                        self.cancel_pending_jump();
                        let key = self
                            .messages()
                            .get(msg)
                            .and_then(|m| m.reactions.get(reaction))
                            .map(|r| r.key.clone());
                        if let Some(key) = key {
                            self.toggle_reaction(msg, &key);
                        }
                    }
                    Some(HitId::Link(message, n)) => {
                        self.cancel_pending_jump();
                        self.set_focus(Pane::Timeline);
                        if self.selectable(message) {
                            self.timeline.selected = Some(message);
                        }
                        self.open_link(message, n);
                    }
                    Some(HitId::ComposerText) => {
                        self.cancel_pending_jump();
                        self.set_focus(Pane::Composer);
                        let view = self.composer_view;
                        let row = (mouse.row - view.area.y) as usize + view.first_row;
                        let col = (mouse.column - view.area.x) as usize;
                        self.composer.place(view.width, row, col);
                        self.sync_completion();
                    }
                    Some(HitId::Button(Button::OwnProfile)) => self.open_own_profile(),
                    Some(HitId::Button(button)) => {
                        #[warn(clippy::wildcard_enum_match_arm)]
                        let action = match button {
                            Button::Help => Action::ToggleHelp,
                            Button::Settings => Action::OpenSettings,
                            Button::Theme => Action::CycleTheme,
                            Button::CancelCompose => Action::CancelCompose,
                            Button::JumpToNewest => Action::JumpToNewest,
                            Button::Palette => Action::OpenPalette,
                            Button::OwnProfile => unreachable!(),
                        };
                        self.perform(action);
                    }
                    // The microphone is held, not clicked: its own way in.
                    Some(HitId::Do(Action::RecordVoice)) => self.press_mic(),
                    Some(HitId::Do(action)) => self.perform(action),
                    Some(HitId::Pane(pane)) => {
                        self.cancel_pending_jump();
                        self.set_focus(pane);
                    }
                    Some(HitId::Overlay) | None => {}
                    Some(HitId::Image(index) | HitId::PlayMedia(index)) => self.click_image(index),
                    Some(HitId::NoteButton(index, kind)) => self.click_note(index, kind),
                    Some(HitId::ReplyQuote(index)) => {
                        self.cancel_pending_jump();
                        self.set_focus(Pane::Timeline);
                        if self.selectable(index) {
                            self.timeline.selected = Some(index);
                        }
                        self.jump_to_reply(index);
                    }
                    Some(HitId::Thread(index)) => self.open_thread(index),
                    Some(HitId::CopyCode(message, block)) => {
                        self.cancel_pending_jump();
                        self.set_focus(Pane::Timeline);
                        if self.selectable(message) {
                            self.timeline.selected = Some(message);
                        }
                        self.copy_code_block(message, block);
                    }
                    Some(HitId::Attachment(index)) => {
                        self.cancel_pending_jump();
                        self.remove_attachment(index);
                    }
                    Some(HitId::AttachmentPlay(index)) => {
                        self.cancel_pending_jump();
                        self.play_voice_note_at(index);
                    }
                    Some(HitId::Palette(index)) => self.run_palette_at(index),
                    Some(HitId::GlobalSearch(index)) => self.activate_global_search(index),
                    Some(HitId::Complete(index)) => {
                        self.cancel_pending_jump();
                        self.accept_completion(Some(index));
                    }
                    // Handled by `menu_mouse` above.
                    Some(HitId::Menu(_)) => {}
                    Some(HitId::KeybindRow(index)) => self.click_keybind_row(index),
                    Some(HitId::KeybindBtn(button)) => self.click_keybind_button(button),
                    Some(HitId::IgnoredRow(index)) => self.click_ignored_user(index),
                    Some(HitId::IgnoredUnignore(index)) => self.unignore_at(index),
                    Some(HitId::ReportIgnoreToggle) => {
                        if let Some(Modal::Report(form)) = &mut self.modal {
                            if let Some(slot) = form.toggle_slot() {
                                form.focus = slot;
                            }
                            form.flip_ignore();
                        }
                    }
                    Some(HitId::ReportSubmit) => self.submit_report(),
                    Some(HitId::UserSearchRow(index)) => self.pick_user_search(index),
                    Some(HitId::UserSearchInfo(index)) => self.open_user_info_from_search(index),
                    Some(HitId::Sender(index)) => self.open_user_info_from_sender(index),
                    Some(HitId::UserInfoRow(index)) => self.click_user_info_row(index),
                    Some(HitId::UserInfoCopy) => self.copy_user_info_id(),
                    Some(HitId::UserInfoBanSubmit) => self.person_reason_given(),
                    Some(HitId::UserInfoRoleOption(index)) => self.person_role_picked(index),
                    Some(HitId::OwnProfileSlot(slot)) => self.click_own_profile_slot(slot),
                    Some(HitId::PinnedRow(index)) => self.activate_pinned_at(index),
                    Some(HitId::PinnedUnpin(index)) => self.unpin_pinned_at(index),
                    Some(HitId::ReasonConfirmBtn(true)) => self.submit_reason_confirm(),
                    Some(HitId::ReasonConfirmBtn(false)) => self.modal = None,
                    Some(HitId::Toast) => self.click_forward_toast(),
                    Some(HitId::ToastDetails) => {
                        if let Some((text, _)) = &self.toast
                            && !self.recovery_key_shown()
                        {
                            self.composer.set_selection(None);
                            let text = text.clone();
                            self.bump_modal_gen();
                            self.modal = Some(Modal::Toast(crate::modal::ToastPopup::new(text)));
                            self.dirty = true;
                        }
                    }
                    Some(HitId::PollAnswer(msg, ans)) => self.click_timeline_poll_answer(msg, ans),
                    Some(HitId::PollFormSlot(slot)) => self.click_poll_form_slot(slot),
                    Some(HitId::PollFormRemove(idx)) => self.remove_poll_answer(idx),
                    Some(HitId::PollFormMaxStep(delta)) => self.step_poll_max(delta),
                    Some(HitId::PollVoteAnswer(idx)) => self.click_poll_vote_answer(idx),
                    Some(HitId::PollVoteBtn(true)) => self.submit_poll_vote(),
                    Some(HitId::PollVoteBtn(false)) => self.modal = None,
                    Some(HitId::StickerRow(index)) => self.send_sticker_at(index),
                    Some(HitId::StickerPackGlobal) => self.toggle_selected_sticker_pack_global(),
                    Some(HitId::DetailsFlip) => self.flip_details(),
                    Some(HitId::DetailsCopy) => self.copy_details(),
                    Some(HitId::DoctorCopy) => self.copy_doctor(),
                    Some(HitId::CrashNoteView) => self.open_crash_note(),
                    Some(HitId::CrashNoteCopy) => self.copy_crash_note(),
                    Some(HitId::CrashNoteHide) => self.hide_crash_pill(),
                    Some(HitId::CrashNoteClear) => self.clear_crash_note(),
                    Some(HitId::PasteText) => {
                        if self.current_paste_target().is_none() {
                            match &mut self.modal {
                                Some(Modal::Login(form))
                                    if form.busy.is_none()
                                        && !matches!(
                                            &form.reauth,
                                            Some(r) if r.kind == crate::matrix::ReauthKind::Browser
                                        ) =>
                                {
                                    self.move_login_focus(|form| form.focus_slot(2));
                                    self.dirty = true;
                                }
                                Some(Modal::Verify(popup)) if popup.has_field(&self.verify) => {
                                    popup.field_focused = true;
                                    self.dirty = true;
                                }
                                _ => {}
                            }
                        }
                        self.request_clipboard_paste();
                    }
                    Some(HitId::Collect(what)) => self.collect_click(what),
                    Some(HitId::ThreadRow(index)) => self.activate_thread_row(index),
                    Some(HitId::ThreadsMore) => self.click_threads_more(),
                    Some(HitId::ThreadsMine) => self.toggle_threads_mine(),
                    Some(HitId::GalleryRow(index)) => self.click_gallery_row(index),
                    Some(HitId::GalleryMore) => self.walk_gallery_on(),
                    Some(HitId::ViewerStep(older)) => self.step_viewer(older),
                    Some(HitId::ViewerPlay) => self.play_gallery_video(),
                    Some(HitId::KeywordRow(index)) => self.click_keyword_row(index),
                    Some(HitId::KeywordRemove(index)) => self.remove_keyword(Some(index)),
                    Some(HitId::SavedRow(index)) => self.activate_saved(Some(index)),
                    Some(HitId::SavedRemind(index)) => self.open_saved_form(Some(index)),
                    Some(HitId::SavedRemove(index)) => self.remove_saved(Some(index)),
                    Some(HitId::ReminderChoice(row)) => self.click_reminder_choice(row),
                    Some(HitId::ReminderDue) => self.click_due_reminder(),
                    Some(HitId::StatusMentions) => self.open_mention_room(),
                    Some(HitId::StatusPlayback) => self.click_status_playback(),
                    Some(HitId::AudioSpeed) => self.perform(Action::PlaybackSpeed),
                    Some(HitId::StatusRecording) => self.stop_recording(),
                    Some(HitId::StatusUpload) => self.click_status_upload(),
                    Some(HitId::UpdateReload) => self.apply_update(),
                    Some(HitId::WorkerRestart) => self.perform(Action::RestartWorker),
                    // Between two marks: neither of them, and not the row.
                    Some(HitId::SavedGap | HitId::KeyBar(_)) => {}
                    Some(HitId::ComposerSend) => {
                        if self.composer_send_available() {
                            self.key_bar_latch.clear_latched();
                            self.on_shell(crate::input::ShellCommand::SendComposer);
                        }
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.dragging_splitter => {
                let width = (mouse.column + 1).saturating_sub(self.screen.x);
                self.sidebar.width = width.clamp(SIDEBAR_MIN, max_sidebar(self.screen.width));
                self.dirty = true;
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.release_mic();
                if std::mem::take(&mut self.dragging_splitter) {
                    self.save_setting("sidebar_width", self.sidebar.width as i64);
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                self.scroll_at(
                    mouse.column,
                    mouse.row,
                    ScrollAmount::Notch {
                        up: mouse.kind == MouseEventKind::ScrollUp,
                    },
                );
            }
            _ => {}
        }
    }

    /// Unified vertical scroll dispatch shared by terminal wheel notches
    /// ([`MouseEventKind::ScrollUp`] / [`MouseEventKind::ScrollDown`]) and exact browser
    /// line-counted scrolls ([`InputEvent::Scroll`]).
    pub(super) fn scroll_at(&mut self, column: u16, row: u16, amount: ScrollAmount) {
        if matches!(amount, ScrollAmount::Lines(0)) {
            return;
        }
        let up = amount.is_up();
        if self.wheel_in_window(amount) {
            self.dirty = true;
            return;
        }
        // In the find bar the wheel goes from match to match, wherever the pointer
        // is: the bar owns the keyboard in the same way.
        if matches!(self.modal, Some(Modal::Search(_))) {
            self.search_step(up);
            self.dirty = true;
            return;
        }
        if self.help_open && self.modal.is_none() {
            self.help_lines.wheel(amount.delta(2));
            self.dirty = true;
            return;
        }
        if !self.help_open
            && self.modal.is_none()
            && !self.images.viewer_open()
            && !self.video_open()
        {
            // The wheel scrolls what is under the pointer, wherever the focus is.
            match self.hits.pane_at(column, row) {
                Some(Pane::Timeline) => {
                    let step = amount.abs_lines(WHEEL_LINES);
                    self.cancel_pending_jump();
                    self.timeline.older_armed |= up;
                    self.timeline.newer_armed |= !up;
                    self.timeline.scroll = if up {
                        self.timeline.scroll.saturating_add(step)
                    } else {
                        self.timeline.scroll.saturating_sub(step)
                    };
                    self.dirty = true;
                }
                Some(Pane::Sidebar) => {
                    // A room at a time on a wheel notch, also when rooms take two lines.
                    let notch = if self.room_previews { 2 } else { 1 };
                    let step = amount.abs_lines(notch);
                    self.cancel_pending_jump();
                    self.sidebar.scroll = if up {
                        self.sidebar.scroll.saturating_sub(step)
                    } else {
                        self.sidebar.scroll.saturating_add(step)
                    };
                    self.dirty = true;
                }
                _ => {}
            }
        }
    }

    /// A click on a text field: its value (`rel_col` is the column in it, where the caret
    /// goes) or its label (`None`: the field is focused, the caret stays).
    fn click_input(&mut self, target: InputTarget, rel_col: Option<usize>) {
        match target {
            InputTarget::Devices(slot) => self.click_devices_field(slot, rel_col),
            InputTarget::Keyword => self.click_keywords_input(rel_col),
            InputTarget::Reminder => self.click_saved_input(rel_col),
            InputTarget::Login(slot) => {
                self.move_login_focus(|form| form.focus_slot(slot));
                if let Some(Modal::Login(form)) = &mut self.modal
                    && form.busy.is_none()
                    && let Some(field) = form.field_at_mut(slot)
                {
                    field.place_at(rel_col, slot == 2);
                }
            }
            InputTarget::Recovery => {
                if let Some(Modal::Recovery(form)) = &mut self.modal
                    && !form.busy
                {
                    form.key.place_at(rel_col, false);
                }
            }
            InputTarget::DownloadDir => {
                if let Some(Modal::Settings(menu)) = &mut self.modal
                    && let Some(text) = &mut menu.editing
                {
                    text.place_at(rel_col, false);
                }
            }
            InputTarget::EmojiQuery => {
                if let Some(Modal::Emoji(picker)) = &mut self.modal {
                    picker.query.place_at(rel_col, false);
                    picker.goal = None;
                }
            }
            InputTarget::PaletteQuery => {
                if let Some(Modal::Palette(palette)) = &mut self.modal {
                    palette.query.place_at(rel_col, false);
                }
            }
            InputTarget::SearchQuery => {
                if let Some(Modal::Search(bar)) = &mut self.modal {
                    bar.query.place_at(rel_col, false);
                }
            }
            InputTarget::GlobalSearchQuery => {
                if let Some(Modal::GlobalSearch(search)) = &mut self.modal {
                    search.query.place_at(rel_col, false);
                }
            }
            InputTarget::NewField(slot) => {
                if let Some(Modal::New(popup)) = &mut self.modal
                    && (popup.busy.is_none() || slot == crate::manage::NewPopup::MESSAGE)
                {
                    if slot < popup.slots() {
                        popup.focus = slot;
                    }
                    if let Some(field) = popup.field_at_mut(slot) {
                        field.place_at(rel_col, false);
                    }
                }
            }
            InputTarget::InfoEdit(row) => {
                if let Some(Modal::RoomInfo(popup)) = &mut self.modal
                    && popup.busy.is_none()
                    && let Some((typed_in, text)) = popup.on_top.field_mut()
                    && typed_in == row
                {
                    text.place_at(rel_col, false);
                }
            }
            InputTarget::InfoFilter => {
                if let Some(Modal::RoomInfo(popup)) = &mut self.modal
                    && popup.busy.is_none()
                    && popup.on_top.leaves_the_rows()
                {
                    popup.filter.place_at(rel_col, false);
                    popup.clear_subprompts();
                    self.asking.withdraw();
                    // Keep the Members filter header in view if the viewport shrinks
                    // (e.g. a phone soft keyboard opening after tapping the filter).
                    if !matches!(popup.current(), Some(crate::manage::InfoRow::Member(_)))
                        && let Some(first) = popup
                            .rows()
                            .into_iter()
                            .find(|r| matches!(r, crate::manage::InfoRow::Member(_)))
                    {
                        popup.select(first);
                    }
                }
            }
            InputTarget::BanReason => match &mut self.modal {
                Some(Modal::RoomInfo(popup)) => {
                    if let Some(prompt) = popup.on_top.reason_mut() {
                        prompt.reason.place_at(rel_col, false);
                    }
                }
                Some(Modal::UserInfo(popup)) => {
                    if let Some(prompt) = popup.on_top.reason_mut() {
                        prompt.reason.place_at(rel_col, false);
                    }
                }
                _ => {}
            },
            InputTarget::VerifyPassword => {
                if let Some(Modal::Verify(popup)) = &mut self.modal
                    && popup.has_field(&self.verify)
                    && let Some(password) = &mut popup.password
                {
                    popup.field_focused = true;
                    popup.focus = None;
                    password.place_at(rel_col, true);
                }
            }
            InputTarget::IgnoredFilter => {
                if let Some(Modal::IgnoredUsers(popup)) = &mut self.modal {
                    popup.filter.place_at(rel_col, false);
                }
            }
            InputTarget::StickerFilter => {
                if let Some(Modal::Stickers(picker)) = &mut self.modal {
                    picker.filter.place_at(rel_col, false);
                }
            }
            InputTarget::ThreadsFilter => self.click_threads_filter(rel_col),
            InputTarget::ReportReason => {
                if let Some(Modal::Report(form)) = &mut self.modal {
                    form.focus = ReportForm::REASON;
                    form.reason.place_at(rel_col, false);
                }
            }
            InputTarget::PollQuestion => {
                if let Some(Modal::PollForm(form)) = &mut self.modal {
                    form.focus = 0;
                    form.question.place_at(rel_col, false);
                }
            }
            InputTarget::PollAnswer(i) => {
                if let Some(Modal::PollForm(form)) = &mut self.modal
                    && i < form.answers.len()
                {
                    form.focus = 1 + i;
                    form.answers[i].place_at(rel_col, false);
                }
            }
            InputTarget::ReasonConfirm => {
                if let Some(Modal::ReasonConfirm(popup)) = &mut self.modal {
                    popup.focus_reason();
                    popup.reason.place_at(rel_col, false);
                }
            }
            InputTarget::OwnProfileName => {
                if let Some(Modal::OwnProfile(popup)) = &mut self.modal
                    && popup.busy.is_none()
                {
                    popup.set_focus(crate::people::OwnProfilePopup::NAME_INPUT);
                    popup.display_name.place_at(rel_col, false);
                }
            }
            InputTarget::OwnProfileAvatar => {
                if let Some(Modal::OwnProfile(popup)) = &mut self.modal
                    && popup.busy.is_none()
                {
                    popup.set_focus(crate::people::OwnProfilePopup::AVATAR_PATH);
                    popup.avatar_path.place_at(rel_col, false);
                    // In the browser the field is the file picker's.
                    if self.platform.is_browser() {
                        self.pick_files(true, false);
                    }
                }
            }
            InputTarget::RoomSettingEncrypt => {
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.busy.is_none()
                    && let Some(crate::manage::SettingSubview::EncryptConfirm {
                        confirm,
                        focus,
                        ..
                    }) = info.on_top.page_mut()
                {
                    *focus = 0;
                    confirm.place_at(rel_col, false);
                }
            }
            InputTarget::RoomSettingAvatar => {
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.busy.is_none()
                    && let Some(crate::manage::SettingSubview::Picture { path, focus, .. }) =
                        info.on_top.page_mut()
                {
                    *focus = 0;
                    path.place_at(rel_col, false);
                    // In the browser the field is the file picker's.
                    if self.platform.is_browser() {
                        self.pick_files(true, false);
                    }
                }
            }
            InputTarget::RoomSettingAlias => {
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.busy.is_none()
                    && let Some(crate::manage::SettingSubview::Addresses { input, focus, .. }) =
                        info.on_top.page_mut()
                {
                    *focus = 0;
                    input.place_at(rel_col, false);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
