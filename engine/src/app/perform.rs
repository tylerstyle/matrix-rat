//! What each [`Action`] does. Whether a key, a click, a menu or the palette asked for one, it comes
//! to [`App::perform`], so it does the same each time. There it is refused, too, where the platform
//! does not have it, or where it needs an open chat and none is.
//!
//! A short one is done here, the others in the file of their subject. A new action gets its arm
//! here, and its row in `action/table.rs`, whose head says what else it needs.

use super::{App, ComposeMode, NOT_CONNECTED_NOTICE};
use crate::action::{Action, Dir, Pane};
use crate::identity::Warning;
use crate::matrix::MatrixCmd;
use crate::modal::{EmojiPicker, Modal, SettingsMenu};
use crate::model::{Message, MsgKind, RoomKind, SendState};

impl App {
    pub(crate) fn perform(&mut self, action: Action) {
        if !action.available_with_voice(self.platform, self.browser_voice_enabled()) {
            return;
        }
        self.dirty = true;
        if action.replaces_find_bar() {
            self.leave_find_bar();
        }
        if !matches!(
            action,
            Action::Quit | Action::Suspend | Action::Open | Action::JumpToReply
        ) {
            self.cancel_pending_jump();
        }
        // What the picture viewer shows (one of the gallery's, say), or the video that
        // plays over the chat, needs no chat.
        let viewer = matches!(action, Action::Save | Action::OpenExternal) && self.viewer_saves();
        if self.chat_closed && action.needs_open_chat() && !viewer {
            // No chat is open, so there is nothing for it to act on. Moving about
            // just does not happen; a command says why nothing did.
            if !matches!(
                action,
                Action::FocusNext
                    | Action::FocusPrev
                    | Action::Focus(_)
                    | Action::FocusDir(_)
                    | Action::PageUp
                    | Action::PageDown
                    | Action::JumpToNewest
                    | Action::JumpToOldest
                    | Action::SelectOlder
                    | Action::SelectNewer
            ) {
                self.show_toast("No chat is open");
            }
            return;
        }
        self.carry_out(action);
    }

    /// What the action does. Whether it is offered here, and whether it needs a chat that is not
    /// open, was asked before ([`Self::perform`]).
    pub(super) fn carry_out(&mut self, action: Action) {
        match action {
            Action::Quit => self.quit_asked(),
            Action::Suspend => {
                // Nothing could stop it while the app is away, and no microphone
                // stays open behind a stopped app.
                self.stop_audio();
                // The programs that transcribe and translate go on: they use neither
                // the terminal nor the sound device and are in process groups of their
                // own, and a long transcription is not thrown away for a look at the
                // shell. Their time limits run on meanwhile and are applied when the
                // app is back; if the app is killed while away, the system kills them.
                self.stop_recording();
                self.suspend_requested = true;
            }
            Action::FocusNext => self.set_focus(match self.focus {
                Pane::Sidebar => Pane::Timeline,
                Pane::Timeline => Pane::Composer,
                Pane::Composer => Pane::Sidebar,
            }),
            Action::FocusPrev => self.set_focus(match self.focus {
                Pane::Sidebar => Pane::Composer,
                Pane::Timeline => Pane::Sidebar,
                Pane::Composer => Pane::Timeline,
            }),
            Action::Focus(pane) => self.set_focus(pane),
            Action::FocusDir(dir) => match (dir, self.focus) {
                (Dir::Left, _) => self.set_focus(Pane::Sidebar),
                (Dir::Right, Pane::Sidebar) => self.set_focus(Pane::Composer),
                (Dir::Right, _) => {}
                (Dir::Up, _) => self.set_focus(Pane::Timeline),
                (Dir::Down, _) => self.set_focus(Pane::Composer),
            },
            Action::FocusRoomFilter => {
                self.set_focus(Pane::Sidebar);
                self.sidebar.filter_active = true;
                self.sidebar.filter_opened = true;
                self.sidebar.filter.clear();
                self.sidebar.cursor = 0;
            }
            Action::ToggleHelp => {
                self.help_open = !self.help_open;
                self.help_lines = crate::scroll::Text::default();
                if self.help_open {
                    self.composer.set_selection(None);
                }
            }
            Action::ToggleSidebar => {
                self.sidebar.hidden = !self.sidebar.hidden;
                self.save_setting("sidebar_hidden", self.sidebar.hidden);
                // The list would fill the window if it kept the focus.
                self.dragging_splitter = false;
                if self.sidebar.hidden && self.focus == Pane::Sidebar {
                    self.set_focus(Pane::Composer);
                }
                // Pictures are placed by column: everything moves.
                self.repaint = true;
            }
            Action::CycleTheme => {
                self.step_theme(1);
            }
            Action::Back => self.back(),
            Action::CloseChat => self.leave_for_room_list(),
            Action::PageUp => {
                // At the oldest message already, it may stand at the most there is until the
                // next draw.
                let step = self.timeline.page.saturating_sub(1).max(1);
                self.timeline.scroll = self.timeline.scroll.saturating_add(step);
                self.timeline.older_armed = true;
            }
            Action::PageDown => {
                let step = self.timeline.page.saturating_sub(1).max(1);
                self.timeline.scroll = self.timeline.scroll.saturating_sub(step);
                self.timeline.newer_armed = true;
            }
            Action::JumpToNewest => {
                if self.timeline.detached {
                    self.return_to_live();
                } else {
                    self.timeline.scroll = 0;
                    if self.focus == Pane::Timeline {
                        self.timeline.selected = self.find_selectable(usize::MAX, false);
                    }
                }
            }
            Action::JumpToOldest => {
                self.timeline.scroll = usize::MAX;
                self.timeline.older_armed = true;
                if self.focus == Pane::Timeline {
                    self.timeline.selected = self.find_selectable(0, true);
                    self.timeline.reveal_selected = true;
                }
            }

            Action::SidebarUp => self.move_sidebar_cursor(-1),
            Action::SidebarDown => self.move_sidebar_cursor(1),
            Action::SidebarTop | Action::SidebarBottom => {
                // From the palette the list may not have the focus: its cursor is
                // drawn only with it, and a narrow window shows the list only then.
                if self.focus != Pane::Sidebar {
                    self.set_focus(Pane::Sidebar);
                }
                let count = self.visible_rooms().len();
                if count > 0 {
                    self.sidebar.cursor = if action == Action::SidebarTop {
                        0
                    } else {
                        count - 1
                    };
                    self.sidebar.reveal_cursor = true;
                }
            }
            Action::SidebarOpen => {
                if let Some(index) = self.cursor_room() {
                    self.open_room(index);
                }
            }

            Action::SelectOlder => match self.timeline.selected {
                Some(i) if self.focus == Pane::Timeline => {
                    match i
                        .checked_sub(1)
                        .and_then(|j| self.find_selectable(j, false))
                    {
                        Some(older) => self.timeline.selected = Some(older),
                        // At the oldest loaded message: ask for more history.
                        None => self.timeline.older_armed = true,
                    }
                    self.timeline.reveal_selected = true;
                }
                _ => {
                    self.set_focus(Pane::Timeline);
                    // Asked for by key: select from the newest and show it, even if
                    // the view was scrolled away.
                    if self.timeline.selected.is_none() {
                        self.timeline.selected = self.find_selectable(usize::MAX, false);
                    }
                    self.timeline.reveal_selected = true;
                }
            },
            Action::SelectNewer => {
                let newer = self
                    .timeline
                    .selected
                    .and_then(|i| self.find_selectable(i + 1, true));
                match newer {
                    Some(newer) => {
                        self.timeline.selected = Some(newer);
                        self.timeline.reveal_selected = true;
                        if self.timeline.detached {
                            self.timeline.newer_armed = true;
                        }
                    }
                    None if self.timeline.detached && !self.timeline.reached_end => {
                        self.timeline.scroll = 0;
                        self.timeline.newer_armed = true;
                    }
                    None => {
                        self.timeline.scroll = 0;
                        self.set_focus(Pane::Composer);
                    }
                }
            }
            Action::Reply
                if !self.is_demo()
                    && self
                        .timeline
                        .selected
                        .and_then(|i| self.messages().get(i))
                        .is_some_and(Message::failed_any) =>
            {
                if !self.worker_live() {
                    self.show_toast("Not connected; cannot resend right now");
                    return;
                }
                // A big file of ours: tried again with the file the page holds.
                if let Some(at) = self.timeline.selected
                    && self.retry_big_upload_at(at)
                {
                    return;
                }
                let selected = self.timeline.selected.and_then(|i| self.messages().get(i));
                // A send whose file was lost: trying again cannot help, and is not asked
                // for. What works is said again.
                if let Some(reason) = selected
                    .filter(|m| m.send_lost)
                    .map(|m| m.send_error.clone().unwrap_or_default())
                {
                    self.show_toast(format!("Not sent: {reason}"));
                } else if let (Some(item), Some(room_id)) =
                    (selected.and_then(|m| m.item.clone()), self.room_id())
                {
                    self.send_matrix(MatrixCmd::Retry { room_id, item });
                }
            }
            Action::Reply => {
                if let Some(i) = self.timeline.selected {
                    if matches!(self.compose_mode, ComposeMode::Edit(_)) {
                        self.end_edit();
                    }
                    self.compose_mode = ComposeMode::Reply(i);
                    self.write_in_box();
                }
            }
            Action::Edit => {
                if self.recording_refuses_edit() {
                    return;
                }
                let selected = self.timeline.selected;
                match selected.and_then(|i| self.messages().get(i).map(|m| (i, m))) {
                    Some((i, message)) if message.editable() => self.edit_message(i),
                    Some((_, message)) if message.own => {
                        self.show_toast("This message cannot be edited");
                    }
                    Some(_) => self.show_toast("You can only edit your own messages"),
                    None => {}
                }
            }
            Action::EditLast => {
                if self.recording_refuses_edit() {
                    return;
                }
                match self.last_editable() {
                    Some(i) => self.edit_message(i),
                    None if !self.composer.is_empty()
                        || self.compose_mode != ComposeMode::Normal =>
                    {
                        self.show_toast("Finish what you are writing first")
                    }
                    // The last one could not be sent: there it is, to be sent again or
                    // discarded, which is offered on the message itself.
                    None if self
                        .messages()
                        .iter()
                        .rfind(|message| message.editable())
                        .is_some_and(Message::failed_for_good) =>
                    {
                        self.perform(Action::SelectOlder)
                    }
                    None => self.show_toast("There is no message of yours to edit here"),
                }
            }
            Action::React => {
                if let Some(i) = self.timeline.selected
                    && self.modal.is_none()
                    && let Some(message) = self.messages().get(i)
                {
                    if !crate::menu::can_react(message, !self.is_demo()) {
                        self.show_toast("This message cannot be reacted to");
                        return;
                    }
                    // Warm up custom emoji packs now so morphing into the full picker is instant.
                    self.want_emotes();
                    let Some(target) = self.message_ref(i) else {
                        return;
                    };
                    let anchor = self.message_anchor(i);
                    let slots = self.quick_reactions();
                    if self.screen.width > 0
                        && self.screen.height > 0
                        && crate::menu::Menu::place_quick_react(
                            self.screen,
                            slots.len(),
                            anchor,
                            None,
                        )
                        .is_none()
                    {
                        self.open_emoji_picker_for_message(i, None);
                    } else {
                        self.open_modal(Modal::QuickReact(crate::modal::QuickReactPopup::new(
                            target, slots, anchor,
                        )));
                    }
                }
            }
            Action::Delete => {
                if let Some(i) = self.timeline.selected {
                    self.delete_message(i);
                }
            }
            // The reason popup, for one's own message too (Del deletes it at once).
            Action::DeleteWithReason => {
                if let Some(i) = self.timeline.selected {
                    self.open_redact_confirm(i);
                }
            }
            Action::Copy => {
                let text = self
                    .timeline
                    .selected
                    .and_then(|i| self.messages().get(i))
                    .map(|message| message.body.clone())
                    .filter(|body| !body.is_empty());
                if let Some(text) = text {
                    self.pending_copy = Some(text.into());
                    self.show_toast("Copied");
                } else {
                    self.show_toast("Nothing to copy");
                }
            }
            Action::CopyCode => self.copy_code_of_selected(),
            Action::OpenExternal => {
                self.cancel_pending_jump();
                if !self.save_attachment_for(true, Action::OpenExternal) {
                    self.show_toast("Nothing here to open in another program");
                }
            }
            Action::ComposeInEditor => self.request_editor(),
            Action::Open => {
                self.cancel_pending_jump();
                let opened = match self.timeline.selected {
                    Some(i) => {
                        // A file or playable media message is about its file, even with
                        // a video thumbnail or a link in the caption.
                        let has_file = self.messages().get(i).is_some_and(|m| m.file.is_some());
                        let votable = self.messages().get(i).is_some_and(|m| {
                            m.poll.is_some()
                                && m.kind != MsgKind::Redacted
                                && m.state == SendState::Sent
                        });
                        let is_video = self.messages().get(i).is_some_and(Message::is_video);
                        if votable {
                            // Opening a poll is voting in it.
                            self.open_poll_vote(i);
                            true
                        } else if self.platform.is_browser() && is_video {
                            self.open_video(i)
                        } else if has_file {
                            self.save_attachment(true)
                        } else {
                            self.play_image(i) || self.open_image(i) || self.open_link(i, 0)
                        }
                    }
                    None => false,
                };
                if !opened {
                    self.show_toast("Nothing to open in this message");
                }
            }
            Action::JumpToReply => {
                if let Some(i) = self.timeline.selected {
                    self.jump_to_reply(i);
                }
            }

            Action::Send => self.send(),
            Action::Newline => self.insert_composer_text("\n"),
            Action::CancelCompose => self.cancel_compose(),

            Action::AcceptInvite => {
                let invited = self.room().filter(|room| room.kind == RoomKind::Invite);
                if let Some(room_id) = invited.map(|room| room.id.clone()) {
                    if !self.is_demo() && !self.worker_live() {
                        self.show_toast(NOT_CONNECTED_NOTICE);
                        return;
                    }
                    self.send_matrix(MatrixCmd::Join { room_id });
                }
            }
            Action::DeclineInvite => self.ask_to_give_up(RoomKind::Invite),
            Action::WithdrawKnock => self.ask_to_give_up(RoomKind::Knock),
            Action::OpenEmoji => {
                if self.modal.is_none() {
                    self.set_focus(Pane::Composer);
                    self.want_emotes();
                    let picker = EmojiPicker::open(
                        None,
                        self.recent_emoji.entries(),
                        &self.emotes.catalog,
                        self.skin_tone,
                    );
                    self.open_modal(Modal::Emoji(picker));
                }
            }
            Action::LoginSubmit => self.submit_login(false),
            Action::LoginBrowser => self.submit_login(true),
            Action::LoginQr => self.start_qr_login(),
            Action::LoginLogout => self.logout_from_login(),
            Action::LoginRetry => self.retry_restore(),
            Action::RecoverySubmit => self.submit_recovery(),
            Action::CloseModal => self.close_modal(),
            Action::OpenSettings => {
                if self.modal.is_none() {
                    let paired = self.has_theme_pair();
                    self.open_modal(Modal::Settings(SettingsMenu::for_platform(
                        paired,
                        self.platform,
                    )));
                }
            }
            Action::Search => self.open_search(),
            Action::SearchEverywhere => self.open_global_search(),
            Action::SpaceNext => self.step_space(1),
            Action::SpacePrev => self.step_space(-1),
            Action::FilterUnread => self.toggle_sidebar_filter(true),
            Action::FilterPeople => self.toggle_sidebar_filter(false),
            Action::RoomPrev => self.step_room(-1),
            Action::RoomNext => self.step_room(1),
            Action::RoomActive => self.open_active_room(),
            Action::LastRoom => self.open_last_room(),
            Action::JumpToDate => self.begin_date_jump(),
            Action::SendNotice => self.begin_notice(),
            Action::Save => {
                if !self.save_attachment(false) {
                    self.show_toast("Nothing to save in this message");
                }
            }
            Action::PlayAudio => self.play_audio(),
            Action::Transcribe => self.toggle_note(crate::notes::NoteKind::Transcript),
            Action::TranscribeAgain => self.redo_note(crate::notes::NoteKind::Transcript),
            Action::TranslateAgain => self.redo_note(crate::notes::NoteKind::Translation),
            Action::Translate => self.toggle_note(crate::notes::NoteKind::Translation),
            Action::PauseAudio => self.control_audio(crate::audio::Control::TogglePause),
            Action::SeekAudio(dir) => {
                let seconds = match dir {
                    Dir::Left => -crate::audio::SEEK_SECONDS,
                    Dir::Right => crate::audio::SEEK_SECONDS,
                    Dir::Up | Dir::Down => return,
                };
                self.control_audio(crate::audio::Control::Seek(seconds));
            }
            Action::PlaybackSpeed => self.step_audio_speed(1),
            Action::StartVerification => self.start_verification(),
            Action::Verify(button) => self.verify_button(button),
            Action::OpenThread => {
                if let Some(i) = self.timeline.selected {
                    // ("Reply in thread": nobody has answered there yet, and nothing is to be read.)
                    let begins = !self.thread_open()
                        && self.messages().get(i).is_some_and(|m| m.thread.is_none());
                    self.open_thread(i);
                    if begins && self.thread_open() {
                        self.write_in_box();
                    }
                }
            }
            Action::CloseThread => self.close_thread(),
            Action::Attach => {
                if self.modal.is_none() {
                    self.begin_attach();
                }
            }
            Action::RecordVoice => {
                if self.audio.take.is_some() {
                    self.stop_recording();
                } else if self.modal.is_none()
                    && !self.help_open
                    && !self.images.viewer_open()
                    && !self.video_open()
                {
                    self.record_voice();
                }
            }
            Action::PlayVoiceNote => {
                if self.modal.is_none() {
                    self.play_voice_note();
                }
            }
            Action::PastePicture => {
                if self.modal.is_none() {
                    self.request_paste_picture();
                }
            }
            Action::OpenPalette => self.open_palette(),
            Action::OpenRoom(index) => self.open_room(index),
            Action::SelectTheme(index) => {
                if let Some(name) = self.theme_names.get(index).cloned() {
                    self.apply_theme(name.clone());
                    self.show_toast(format!("Theme: {name}"));
                }
            }
            Action::Setting(setting) => self.perform_setting(setting),
            Action::ContextMenu => self.open_menu_by_key(),
            Action::JumpToUnread => self.jump_to_unread(),
            Action::ToggleUnread => self.toggle_unread(),
            Action::MarkAllRead => self.mark_all_read(),
            Action::PinMessage => self.toggle_pin_message(None),
            Action::OpenPinned => self.open_pinned(),
            Action::SaveForLater => self.toggle_saved(),
            Action::RemindMe => self.open_reminder_for_selected(),
            Action::OpenSaved => self.open_saved_list(),
            Action::OpenThreads => self.open_threads(),
            Action::OpenGallery => self.open_gallery(),
            Action::ForwardMessage => self.open_forward_picker(None),
            Action::RetryDecryption => self.retry_decryption(),
            Action::Devices(click) => match (&self.modal, click) {
                (Some(Modal::Sessions(_) | Modal::Keys(_)), _) => self.devices_click(click),
                // The page of a login by a code has the same controls.
                (Some(Modal::Login(_)), _) => self.qr_login_click(click),
                (_, crate::devices::Click::Export) => self.open_key_export(),
                (_, crate::devices::Click::Import) => self.open_key_import(),
                (_, crate::devices::Click::AddDevice) => self.open_add_device(),
                (
                    _,
                    crate::devices::Click::SetUpRecovery
                    | crate::devices::Click::ResetRecoveryKey
                    | crate::devices::Click::RecoveryKey
                    | crate::devices::Click::Catch,
                ) => self.open_recovery_at(click),
                _ => {}
            },
            Action::UserInfo => self.open_user_info_from_selection(),
            Action::MessageDetails => self.open_message_details(),
            Action::Doctor => self.open_doctor(),
            Action::ShowCrashNote => self.open_crash_note(),
            Action::ReadNotice => self.read_notice(),
            Action::RestartWorker => self.request_worker_restart(),
            Action::ApplyUpdate => self.apply_update(),
            Action::OpenCall => self.open_call(),
            Action::GoToNewRoom => self.go_to_new_room(),
            Action::GoToNotSent => self.go_to_not_sent(),
            Action::GoToOldRoom => self.go_to_old_room(),
            Action::DeclineCall => self.decline_call(),
            Action::IdentityChanges => self.open_identities(),
            Action::AcceptIdentity => self.resolve_banner_identity(Warning::Changed),
            Action::WithdrawVerification => self.resolve_banner_identity(Warning::VerifiedChanged),
            Action::Identity(click) => self.identity_click(click),
            Action::ArchiveRoom => self.open_archive(),
            Action::CatchUp => self.open_catch_up(),
            Action::CreatePoll => self.open_poll_create(""),
            Action::OpenStickers => {
                self.open_stickers("");
            }
            Action::NewRoom
            | Action::RoomInfo
            | Action::SpaceInfo
            | Action::LeaveRoom
            | Action::InviteUser
            | Action::Manage(_) => self.perform_manage(action),
        }
        self.prune_pending_pastes();
    }
}
