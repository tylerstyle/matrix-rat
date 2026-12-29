//! Command palette integration on `App`: opening, input, execution, and tests.

use super::App;
use crate::action::Action;
use crate::input::{KeyCode, KeyModifiers};
use crate::lineedit::{EditKeys, LineEdit};
use crate::modal::{Modal, Setting, SettingKind, SettingsMenu};
use crate::model::{MsgKind, RoomKind};
use crate::palette::{
    MessageCaps, Palette, PaletteContext, PaletteMessageTarget, Pick, RoomItem, SpaceItem, Target,
};
use crate::theme::Theme;

impl App {
    /// Opens the command palette populated with actions, rooms, settings, and themes.
    pub(super) fn palette_context(&self) -> PaletteContext {
        if self.theme_names.is_empty() {
            // keep callers safe even without open_palette refresh
        }
        let open = self.open_index();
        let rooms = crate::model::RoomKind::SECTIONS
            .iter()
            .flat_map(|kind| {
                self.rooms
                    .iter()
                    .enumerate()
                    .filter(move |(_, r)| r.kind == *kind)
                    .map(|(i, r)| RoomItem {
                        id: r.id.clone(),
                        name: r.name.clone(),
                        unread: r.unread,
                        active: Some(i) == open,
                    })
            })
            .collect();

        let in_invite = self.room().is_some_and(|r| r.kind == RoomKind::Invite);
        let in_knock = self.room().is_some_and(|r| r.kind == RoomKind::Knock);
        let in_pending = in_invite || in_knock;
        let thread_open = self.thread_open();
        let selected_idx = self.palette_selected_index();
        let selected = selected_idx.and_then(|i| self.messages().get(i));
        let room = self.room();
        let selection = match selected {
            Some(m) => {
                let has_links = !crate::rich::Rich::of(m.html.as_deref(), &m.body)
                    .links
                    .is_empty();
                MessageCaps {
                    has_selection: true,
                    own: m.own,
                    can_edit: m.editable(),
                    can_copy: !m.body.is_empty(),
                    can_copy_code: m.has_code(),
                    can_save: self.can_save(),
                    can_open: m.image.is_some() || m.file.is_some() || has_links,
                    can_open_thread: !thread_open
                        && !in_pending
                        && !matches!(m.kind, MsgKind::System | MsgKind::ReadMarker)
                        && (self.is_demo()
                            || matches!(m.item, Some(crate::model::ItemRef::Event(_)))),
                    can_jump_to_reply: m.reply_event.is_some(),
                    failed_retry: !self.is_demo() && m.can_retry(),
                    send_lost: m.send_lost,
                    undecryptable: !self.is_demo()
                        && m.kind == MsgKind::Undecryptable
                        && m.utd.is_some(),
                    pinned: m.pinned,
                    can_redact: room.is_some_and(|r| Self::can_redact_message(r, m)),
                    can_pin: room.is_some_and(|r| Self::can_pin_message(r, m)),
                    can_forward: Self::can_forward_message(m),
                    can_user_info: m.sender_id.is_some(),
                    can_keep: selected_idx.is_some_and(|i| self.saved_key(i).is_some()),
                    kept: m.saved,
                }
            }
            None => MessageCaps::default(),
        };

        PaletteContext {
            platform: self.platform,
            focus: self.focus,
            compose_mode: self.compose_mode,
            in_invite,
            in_knock,
            thread_open,
            has_room: self.room().is_some(),
            chat_closed: self.chat_closed,
            viewer_saves: self.viewer_saves(),
            has_messages: !self.messages().is_empty(),
            can_edit_last: self.last_editable().is_some(),
            open_unread: self
                .room()
                .filter(|room| !room.is_pending())
                .map(|room| room.shows_unread()),
            connected: !self.is_demo(),
            own_display_name: self.own_profile_hint(),
            setting_values: Setting::ALL
                .iter()
                .filter(|setting| setting.available_on(self.platform))
                .map(|setting| (*setting, self.setting_value(*setting)))
                .collect(),
            browser_voice: self.browser_voice_enabled(),
            record_refused: self.recording_refused().map(|why| why.short()),
            push_when_closed: self.push_shown().short,
            push_switchable: self.push_shown().enabled,
            no_summary: self.summary_command().err().map(|why| why.short()),
            may_not_invite: self
                .target_room()
                .and_then(|index| self.rooms.get(index))
                .is_some_and(|room| room.power.may_not_invite()),
            recording: self.recording().is_some(),
            can_play_voice_note: self.can_play_voice_note(),
            playing_voice_note: self.playing_voice_note_here(),
            audio: self.audio_caps_for(selected_idx),
            notes: self.note_caps_for(selected_idx),
            connection: crate::ui::sync_status_label(self.sync.as_ref()).2,
            recovery_set_up_refused: self.recovery_set_up_refusal().map(|why| why.short()),
            recovery_reset_refused: self.recovery_reset_refusal().map(|why| why.short()),
            catch_refused: self.catch_refusal_from_afar().map(|why| why.short()),
            add_device_refused: self.grant_refused().map(|why| why.hint()),
            wanted_theme: self.wanted_theme.clone(),
            theme_dark: self.theme_dark.clone(),
            theme_light: self.theme_light.clone(),
            themes: self.theme_names.clone(),
            filter_unread: self.sidebar.unread_only,
            filter_people: self.sidebar.people_only,
            all_spaces_unread: self.all_spaces_unread(),
            all_spaces_active: self.space_at.is_none(),
            spaces: self
                .spaces
                .iter()
                .enumerate()
                .map(|(index, space)| SpaceItem {
                    index,
                    id: space.id.clone(),
                    name: self
                        .space_display_name(index)
                        .unwrap_or_else(|| space.name.clone()),
                    unread: self.space_unread(index),
                    active: self.space_at == Some(index),
                })
                .collect(),
            space_facts: self.space_facts(),
            rooms,
            selection,
            target: self.manage_target(),
            update_offer: self.update_banner == crate::app::UpdateBanner::Offer,
            has_crash_note: self.crash_note.is_some(),
            notice_waits: !self.tell_later.is_empty(),
            worker_can_restart: self.worker_can_restart(),
            can_open_call: self.can_open_call(),
            ringing_call: self.ringing_call.is_some(),
            identity: self
                .room()
                .and_then(|room| self.identities.banner(&room.id))
                .map(crate::identity::Offer::from),
            own_replaced: self.own_replaced(),
            has_last_room: self.last_room_index().is_some(),
            has_successor: self
                .room()
                .is_some_and(|room| room.lineage.successor.is_some()),
            has_predecessor: self
                .room()
                .is_some_and(|room| room.lineage.predecessor.is_some()),
            keymap: self.keymap.clone(),
        }
    }

    /// What the palette offers about spaces, by the rules the actions follow.
    fn space_facts(&self) -> crate::palette::SpaceFacts {
        let target = self
            .target_room()
            .and_then(|index| self.rooms.get(index))
            .map(|room| room.id.clone());
        let (in_space, can_add) = match &target {
            Some(room_id) => self.space_context(room_id),
            None => (None, false),
        };
        crate::palette::SpaceFacts {
            selected: self.selected_space().map(|space| {
                (
                    self.space_name().unwrap_or_else(|| space.name.clone()),
                    space.can_edit,
                )
            }),
            can_add_room: can_add,
            in_selected: in_space.is_some(),
        }
    }

    /// Selected message index eligible for command-palette message actions: `None` while
    /// a gallery viewer is open or while the timeline viewer's shown picture does not
    /// match `timeline.selected`.
    fn palette_selected_index(&self) -> Option<usize> {
        if self.gallery_viewed().is_some() {
            return None;
        }
        let idx = self.timeline.selected?;
        if self.timeline_viewed().is_some() && !self.timeline_viewer_matches_index(idx) {
            return None;
        }
        self.messages().get(idx).map(|_| idx)
    }

    /// Captures the identity and state of `index` when the command palette opens.
    fn capture_palette_message_target(&self, index: usize) -> Option<PaletteMessageTarget> {
        let message = self.messages().get(index)?;
        Some(PaletteMessageTarget {
            room_id: self.room_id()?,
            thread: self.thread_key().map(str::to_owned),
            item: message.item.clone(),
            id: message.id.clone(),
            index,
            kind: message.kind,
            state: message.state,
        })
    }

    /// Resolves a message target captured when the palette opened, distinguishing a
    /// vanished message (removed or outside the window) from one still present whose
    /// kind or send state changed (e.g. redacted in place, decrypted, or echo sent).
    fn resolve_palette_message_target(&self, target: &PaletteMessageTarget) -> TargetStatus {
        if self.room_id().as_deref() != Some(target.room_id.as_str())
            || self.thread_key() != target.thread.as_deref()
        {
            return TargetStatus::Gone;
        }
        let msgs = self.messages();
        let by_item = target
            .item
            .as_ref()
            .and_then(|wanted| msgs.iter().position(|m| m.item.as_ref() == Some(wanted)));
        let idx = by_item.or_else(|| {
            if !target.id.is_empty() {
                msgs.iter().position(|m| m.id == target.id)
            } else if target.item.is_none() {
                (target.index < msgs.len()).then_some(target.index)
            } else {
                None
            }
        });
        let Some(idx) = idx else {
            return TargetStatus::Gone;
        };
        let Some(msg) = msgs.get(idx) else {
            return TargetStatus::Gone;
        };
        if msg.kind == target.kind && msg.state == target.state {
            TargetStatus::Ready(idx)
        } else {
            TargetStatus::Changed
        }
    }

    pub(super) fn open_palette(&mut self) {
        if self.modal.is_some() || self.help_open {
            return;
        }
        self.theme_names = Theme::available(self.storage.as_ref());
        let target = self
            .palette_selected_index()
            .and_then(|idx| self.capture_palette_message_target(idx));
        let ctx = self.palette_context();
        let mut palette = Palette::open(ctx);
        palette.message_target = target;
        palette.changed_person = self.banner_person();
        self.open_modal(Modal::Palette(palette));
    }

    pub(super) fn on_palette_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let Some(Modal::Palette(palette)) = &mut self.modal else {
            return;
        };
        match (code, mods) {
            (KeyCode::Enter, _) => {
                let selected = palette.place.selected;
                self.run_palette_at(selected);
            }
            _ => {
                if palette
                    .query
                    .handle_key(code, mods, EditKeys::FULL)
                    .changed()
                {
                    palette.on_query_changed();
                }
            }
        }
    }

    /// Closes the palette; a picker opened from a room info goes back there.
    pub(super) fn close_palette(&mut self) {
        let Some(Modal::Palette(palette)) = self.modal.take() else {
            return;
        };
        let Some(pick) = palette.pick else {
            return;
        };
        if let Some(back) = pick.back() {
            // On the row the picker was opened from.
            let row = match pick {
                Pick::IntoSpace { .. } => crate::manage::InfoRow::AddChild,
                Pick::ToSpace { .. } | Pick::Forward(_) => crate::manage::InfoRow::AddToSpace,
            };
            self.reopen_info(back, Some(row));
        }
    }

    pub(super) fn run_palette_at(&mut self, filtered_index: usize) {
        let (entry, pick, message_target, audio_is_stop, changed_person) = match &mut self.modal {
            Some(Modal::Palette(palette)) => {
                let entry = palette.entry_at(filtered_index).cloned();
                let pick = entry
                    .as_ref()
                    .filter(|e| e.enabled && matches!(e.target, Target::Room(_)))
                    .and_then(|_| palette.pick.take());
                let message_target = palette.message_target.take();
                let audio_is_stop = palette.audio_is_stop;
                let changed_person = palette.changed_person;
                (entry, pick, message_target, audio_is_stop, changed_person)
            }
            _ => (None, None, None, false, 0),
        };
        let Some(entry) = entry else {
            return;
        };
        if !entry.enabled {
            return;
        }
        // Close before dispatching so actions that open another modal (Settings, Emoji,
        // Verify, Logout confirmation) are not blocked by `self.modal.is_none()`.
        self.modal = None;
        // An entry labelled "Stop audio" at open time only ever stops playback and never
        // reads `timeline.selected` or starts another sound.
        if entry.target == Target::Action(Action::PlayAudio) && audio_is_stop {
            if self.audio_active() {
                self.stop_audio();
            } else {
                self.show_toast("Nothing is playing");
                self.dirty = true;
            }
            return;
        }
        let viewer_saves = self.viewer_saves();
        // Refuse saving or opening a timeline picture that was redacted or edited into
        // non-picture media while the palette was open (keep working if it only left the
        // loaded window after a timeline reset).
        if viewer_saves
            && matches!(
                entry.target,
                Target::Action(Action::Save | Action::OpenExternal)
            )
            && self.timeline_viewer_redacted_or_changed()
        {
            self.mark_timeline_viewer_palette_refused();
            self.show_toast(super::media::PALETTE_MESSAGE_CHANGED);
            return;
        }
        // Message-targeting actions always resolve against the message captured when the
        // palette opened (and refuse if none was captured, or if it vanished or changed
        // kind/state meanwhile), never falling through to an unrelated selection.
        if let Target::Action(action) = entry.target
            && palette_action_targets_message(action, viewer_saves, self.focus)
        {
            let status = match message_target.as_ref() {
                Some(target) => self.resolve_palette_message_target(target),
                None => TargetStatus::Gone,
            };
            match status {
                TargetStatus::Ready(idx) => {
                    self.timeline.selected = Some(idx);
                }
                TargetStatus::Gone => {
                    self.mark_timeline_viewer_palette_refused();
                    self.show_toast(super::media::PALETTE_MESSAGE_GONE);
                    return;
                }
                TargetStatus::Changed => {
                    self.mark_timeline_viewer_palette_refused();
                    self.show_toast(super::media::PALETTE_MESSAGE_CHANGED);
                    return;
                }
            }
        }
        // When opened over the picture viewer, keep the viewer underneath for overlays,
        // theme/setting tweaks, and viewer-compatible actions; close it before navigating
        // rooms/spaces or running room/timeline/composer commands so their effect is visible.
        let keeps_viewer = matches!(
            &entry.target,
            Target::Theme(_)
                | Target::Action(
                    Action::ToggleHelp
                        | Action::Save
                        | Action::OpenExternal
                        | Action::CycleTheme
                        | Action::SelectTheme(_)
                        | Action::OpenSettings
                        | Action::StartVerification
                        | Action::Doctor
                        | Action::ShowCrashNote
                        | Action::ReadNotice
                        | Action::RestartWorker
                        | Action::Setting(_)
                        | Action::PauseAudio
                        | Action::SeekAudio(_)
                        | Action::PlaybackSpeed
                        | Action::ApplyUpdate
                        | Action::DeclineCall
                        | Action::OpenCall
                )
        );
        if self.images.viewer_open() && !keeps_viewer {
            self.close_viewer_for_palette();
        }
        if self.video_open() && !keeps_viewer {
            self.drop_video();
        }
        // What was picked is done instead: the gallery does not come back, from behind
        // the viewer or a video played from it, nor from behind the palette (what it
        // showed went meanwhile).
        if !keeps_viewer {
            self.gallery_behind = None;
            self.timeline_viewer = None;
        }
        match entry.target {
            // Named after a person that the banner does not name any more: they are listed.
            Target::Action(Action::AcceptIdentity | Action::WithdrawVerification)
                if self.banner_person() != changed_person =>
            {
                self.perform(Action::IdentityChanges);
            }
            Target::Action(action) => self.perform(action),
            Target::Room(room_id) => {
                if let Some(pick) = pick {
                    self.picked(pick, room_id);
                } else if let Some(index) = self.rooms.iter().position(|r| r.id == room_id) {
                    self.perform(Action::OpenRoom(index));
                } else {
                    self.show_toast("That room is no longer available");
                }
            }
            Target::Space(None) => self.select_space(None),
            Target::Space(Some((at, id))) => {
                let resolved = self
                    .spaces
                    .get(at)
                    .is_some_and(|s| s.id == id)
                    .then_some(at)
                    .or_else(|| self.spaces.iter().position(|s| s.id == id));
                if let Some(index) = resolved {
                    self.select_space(Some(index));
                } else {
                    self.show_toast("That space is no longer available");
                }
            }
            Target::Theme(name) => {
                self.theme_names = Theme::available(self.storage.as_ref());
                if let Some(index) = self.theme_names.iter().position(|n| n == &name) {
                    self.perform(Action::SelectTheme(index));
                } else {
                    self.show_toast(format!("Theme {name} is no longer available"));
                }
            }
        }
    }

    /// What the palette's entry for `setting` does: a value is changed at once, for the
    /// rest the row or its window opens.
    pub(super) fn perform_setting(&mut self, setting: Setting) {
        let kind = setting.kind();
        match kind {
            // Nothing to switch on until a theme is chosen for one of the two: their rows.
            SettingKind::Switch if setting == Setting::ThemePairing && !self.has_theme_pair() => {
                let menu = SettingsMenu::select_on(Setting::ThemeDark, true, self.platform);
                self.open_modal(Modal::Settings(menu));
            }
            SettingKind::Switch | SettingKind::Choice => {
                // To the next value: Enter on a number's row leaves it as it is.
                self.change_setting(setting, i8::from(kind == SettingKind::Choice));
                let says_it_itself = matches!(
                    setting,
                    // What came of it: a switch that waits for the browser, a refusal,
                    // the speed chosen.
                    Setting::RecordVoice | Setting::PushWhenClosed | Setting::PlaybackSpeed
                    // The whole screen shows it.
                    | Setting::Theme
                    | Setting::ThemePairing
                    | Setting::ThemeDark
                    | Setting::ThemeLight
                    | Setting::SidebarWidth
                    | Setting::TextSize
                );
                if !says_it_itself {
                    self.show_toast(format!(
                        "{}: {}",
                        setting.label(),
                        self.setting_value(setting)
                    ));
                }
            }
            SettingKind::Text(typed) => {
                let text = self.setting_text(typed);
                let mut menu = self.settings_at(setting);
                menu.editing = Some(LineEdit::from(text.as_str()));
                self.open_modal(Modal::Settings(menu));
            }
            // Read in its row; there is no more to it.
            SettingKind::State if setting == Setting::Connection => {
                self.open_modal(Modal::Settings(self.settings_at(setting)));
            }
            SettingKind::State if setting == Setting::Logout => {
                if self.is_demo() {
                    self.show_toast("The demo has no account to log out of");
                    return;
                }
                if !self.worker_live() {
                    self.show_toast("Not connected; restart the connection before logging out");
                    return;
                }
                // Select Log out in Settings without arming confirm_logout yet so the
                // existing two-step confirmation applies and a held/auto-repeated Enter
                // cannot confirm logout immediately.
                self.open_modal(Modal::Settings(self.settings_at(setting)));
            }
            SettingKind::Page | SettingKind::State => self.change_setting(setting, 0),
        }
    }

    /// The settings, open at the row of `setting`.
    fn settings_at(&self, setting: Setting) -> SettingsMenu {
        SettingsMenu::select_on(setting, self.has_theme_pair(), self.platform)
    }
}

/// Outcome of resolving a [`PaletteMessageTarget`] captured when the palette opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetStatus {
    Ready(usize),
    Changed,
    Gone,
}

/// Whether `action`, invoked from the command palette, targets the timeline's selected
/// message (and must therefore resolve against the message captured when the palette opened).
fn palette_action_targets_message(
    action: Action,
    viewer_saves: bool,
    focus: crate::action::Pane,
) -> bool {
    match action {
        Action::Reply
        | Action::Edit
        | Action::React
        | Action::Delete
        | Action::DeleteWithReason
        | Action::PinMessage
        | Action::ForwardMessage
        | Action::RetryDecryption
        | Action::UserInfo
        | Action::MessageDetails
        | Action::SaveForLater
        | Action::RemindMe
        | Action::Copy
        | Action::CopyCode
        | Action::Open
        | Action::OpenThread
        | Action::JumpToReply
        | Action::Transcribe
        | Action::TranscribeAgain
        | Action::Translate
        | Action::TranslateAgain
        | Action::PlayAudio => true,
        Action::Save | Action::OpenExternal => !viewer_saves,
        Action::ContextMenu => focus == crate::action::Pane::Timeline,
        Action::Quit
        | Action::Suspend
        | Action::FocusNext
        | Action::FocusPrev
        | Action::Focus(_)
        | Action::FocusDir(_)
        | Action::FocusRoomFilter
        | Action::ToggleHelp
        | Action::CycleTheme
        | Action::ToggleSidebar
        | Action::Back
        | Action::CloseChat
        | Action::PageUp
        | Action::PageDown
        | Action::JumpToNewest
        | Action::SidebarUp
        | Action::SidebarDown
        | Action::SidebarOpen
        | Action::SelectOlder
        | Action::SelectNewer
        | Action::Send
        | Action::Newline
        | Action::CancelCompose
        | Action::EditLast
        | Action::ComposeInEditor
        | Action::OpenEmoji
        | Action::AcceptInvite
        | Action::DeclineInvite
        | Action::WithdrawKnock
        | Action::LoginSubmit
        | Action::LoginBrowser
        | Action::LoginQr
        | Action::LoginLogout
        | Action::LoginRetry
        | Action::RecoverySubmit
        | Action::CloseModal
        | Action::OpenSettings
        | Action::StartVerification
        | Action::RoomPrev
        | Action::RoomNext
        | Action::RoomActive
        | Action::Search
        | Action::SearchEverywhere
        | Action::SpaceNext
        | Action::SpacePrev
        | Action::SpaceInfo
        | Action::FilterUnread
        | Action::FilterPeople
        | Action::Verify(_)
        | Action::CloseThread
        | Action::Attach
        | Action::RecordVoice
        | Action::PastePicture
        | Action::OpenPalette
        | Action::OpenRoom(_)
        | Action::SelectTheme(_)
        | Action::Setting(_)
        | Action::NewRoom
        | Action::RoomInfo
        | Action::LeaveRoom
        | Action::InviteUser
        | Action::Manage(_)
        | Action::JumpToOldest
        | Action::SidebarTop
        | Action::SidebarBottom
        | Action::JumpToUnread
        | Action::ToggleUnread
        | Action::MarkAllRead
        | Action::OpenPinned
        | Action::OpenThreads
        | Action::OpenGallery
        | Action::Devices(_)
        | Action::CreatePoll
        | Action::OpenStickers
        | Action::PlayVoiceNote
        | Action::PauseAudio
        | Action::SeekAudio(_)
        | Action::PlaybackSpeed
        | Action::OpenSaved
        | Action::Doctor
        | Action::ShowCrashNote
        | Action::ReadNotice
        | Action::RestartWorker
        | Action::ArchiveRoom
        | Action::CatchUp
        | Action::ApplyUpdate
        | Action::OpenCall
        | Action::DeclineCall
        | Action::LastRoom
        | Action::JumpToDate
        | Action::SendNotice
        | Action::GoToNewRoom
        | Action::GoToOldRoom
        | Action::IdentityChanges
        | Action::AcceptIdentity
        | Action::WithdrawVerification
        | Action::Identity(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Pane;
    use crate::app::ComposeMode;
    use crate::app::question::About;
    use crate::input::{InputEvent, MouseButton, MouseEvent, MouseEventKind};
    use crate::platform::Platform;
    use crate::ui;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key(crate::input::KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn key_mod(code: KeyCode, mods: KeyModifiers) -> InputEvent {
        InputEvent::Key(crate::input::KeyEvent::new(code, mods))
    }

    /// Every setting has its entry, which says what its row in the settings says. The
    /// others are named here, with the reason.
    #[test]
    fn every_setting_is_in_the_palette_with_the_words_of_its_row() {
        for (platform, ignored, in_row, in_entry) in [
            (Platform::Terminal, None, "None", "none"),
            (
                Platform::Browser,
                Some("@bob:example.org"),
                "1 user",
                "1 user",
            ),
        ] {
            let mut app = App::demo();
            app.set_platform(platform);
            app.user_id = Some("@alice:example.org".into());
            app.own_profile = Some(crate::matrix::OwnProfile {
                display_name: Some("Alice M".into()),
                avatar: Some("mxc://example.org/av1".into()),
                ..Default::default()
            });
            app.ignored_users = ignored.into_iter().map(str::to_owned).collect();
            let palette = Palette::open(app.palette_context());
            let entry = |action: Action| {
                palette
                    .entries
                    .iter()
                    .find(|entry| entry.target == Target::Action(action))
            };
            for setting in Setting::ALL {
                let found = entry(Action::Setting(setting));
                if !setting.available_on(platform) {
                    assert!(found.is_none(), "{setting:?} on {platform:?}");
                    continue;
                }
                let (action, hint) = match setting {
                    // Every theme is an entry of its own.
                    Setting::Theme
                    | Setting::ThemePairing
                    | Setting::ThemeDark
                    | Setting::ThemeLight
                    // Only its arrows change it.
                    | Setting::SidebarWidth
                    // docs/SETTINGS.md names only the settings for it.
                    | Setting::SearchHistory => {
                        assert!(found.is_none(), "{setting:?} on {platform:?}");
                        continue;
                    }
                    Setting::Doctor => {
                        assert!(found.is_none());
                        assert!(entry(Action::Doctor).is_some());
                        continue;
                    }
                    Setting::Encryption => {
                        (Action::StartVerification, Some(app.setting_value(setting)))
                    }
                    // Windows: "Enter to view" is for the row.
                    Setting::Sessions | Setting::Keywords => (Action::Setting(setting), None),
                    // A path, read in the row.
                    Setting::TranscribeModel => (Action::Setting(setting), None),
                    // Shorter than the row.
                    Setting::PushWhenClosed => (
                        Action::Setting(setting),
                        Some(app.push_shown().short.to_owned()),
                    ),
                    Setting::Connection => (Action::Setting(setting), Some("demo data".to_owned())),
                    // The name alone.
                    Setting::Profile => {
                        assert_eq!(app.setting_value(setting), "Alice M · photo");
                        (Action::Setting(setting), Some("Alice M".to_owned()))
                    }
                    Setting::IgnoredUsers => {
                        assert_eq!(app.setting_value(setting), in_row);
                        (Action::Setting(setting), Some(in_entry.to_owned()))
                    }
                    _ => (Action::Setting(setting), Some(app.setting_value(setting))),
                };
                let entry = entry(action)
                    .unwrap_or_else(|| panic!("{setting:?} is not in the palette on {platform:?}"));
                assert_eq!(entry.hint, hint, "{setting:?} on {platform:?}");
            }
        }
    }

    /// Alt-↑: from the composer to the newest message, whatever the composer holds.
    fn alt_up() -> InputEvent {
        key_mod(KeyCode::Up, KeyModifiers::ALT)
    }

    fn ctrl_p() -> InputEvent {
        key_mod(KeyCode::Char('p'), KeyModifiers::CONTROL)
    }

    fn click(column: u16, row: u16) -> InputEvent {
        InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn drawn() -> (App, Terminal<TestBackend>) {
        let mut app = App::demo();
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        (app, terminal)
    }

    fn redraw(app: &mut App, terminal: &mut Terminal<TestBackend>) {
        terminal.draw(|f| ui::draw(f, app)).unwrap();
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
    }

    fn find(terminal: &Terminal<TestBackend>, needle: &str) -> (u16, u16) {
        let screen = format!("{}", terminal.backend());
        for (row, line) in screen.lines().enumerate() {
            if let Some(byte) = line.find(needle) {
                let col = crate::text::width(&line[..byte]) - 1;
                return (col as u16, row as u16);
            }
        }
        panic!("{needle:?} not on screen:\n{screen}");
    }

    /// "Line break" in the palette goes in at the caret, wherever it is, and the composer
    /// keeps the focus (a phone's keyboard stays up, the field focused).
    #[test]
    fn line_break_from_the_palette_goes_in_at_the_caret() {
        for (cursor, want_text, want_cursor) in [(5, "aa\nbb\n", 6), (2, "aa\n\nbb", 3)] {
            let (mut app, mut terminal) = drawn();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_focus(Pane::Composer);
            app.composer.set_text("aa\nbb");
            app.composer.set_cursor(cursor);
            app.on_event(ctrl_p());
            type_text(&mut app, "line break");
            redraw(&mut app, &mut terminal);
            app.on_event(key(KeyCode::Enter));
            assert!(app.modal.is_none());
            assert_eq!(app.composer.text(), want_text);
            assert_eq!(app.composer.cursor(), want_cursor);
            assert_eq!(app.focus, Pane::Composer);
        }
    }

    #[test]
    fn open_filter_run_and_esc() {
        let (mut app, mut terminal) = drawn();
        // Ctrl-P opens the palette.
        app.on_event(ctrl_p());
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        redraw(&mut app, &mut terminal);

        // Esc closes cleanly without running anything.
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert_eq!(app.wanted_theme, "rat-dark");

        // Re-open, filter for a theme, and apply it with Enter.
        app.on_event(ctrl_p());
        type_text(&mut app, "gruvbox-dark");
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert_eq!(app.wanted_theme, "gruvbox-dark");

        // Toggle typing notices via palette and observe feedback toast.
        let before = app.typing_notices;
        app.on_event(ctrl_p());
        type_text(&mut app, "typing");
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert_eq!(app.typing_notices, !before);
    }

    #[test]
    fn open_and_run_by_mouse_click() {
        let (mut app, mut terminal) = drawn();
        let (col, row) = find(&terminal, "palette");
        app.on_event(click(col, row));
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        type_text(&mut app, "bob");
        redraw(&mut app, &mut terminal);

        let (col, row) = find(&terminal, "Go to bob");
        app.on_event(click(col, row));
        assert!(app.modal.is_none());
        assert_eq!(app.rooms[app.active].name, "bob");
    }

    #[test]
    fn backdrop_click_closes_palette_without_clicking_underneath() {
        let (mut app, mut terminal) = drawn();
        app.on_event(ctrl_p());
        redraw(&mut app, &mut terminal);
        app.on_event(click(2, 2));
        assert!(app.modal.is_none());
        assert_eq!(app.active, 0);
        assert_eq!(app.focus, Pane::Composer);
    }

    #[test]
    fn disabled_entries_cannot_be_executed() {
        let (mut app, mut terminal) = drawn();
        // Composer is focused, so no message is selected and Reply is disabled.
        app.on_event(ctrl_p());
        type_text(&mut app, "reply");
        redraw(&mut app, &mut terminal);

        app.on_event(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        assert_eq!(app.compose_mode, ComposeMode::Normal);

        let (col, row) = find(&terminal, "Reply to selected message");
        app.on_event(click(col, row));
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
    }

    #[test]
    fn room_jump_preserves_unsent_drafts() {
        let (mut app, _terminal) = drawn();
        type_text(&mut app, "unfinished rust draft");
        assert_eq!(app.active, 0);

        app.on_event(ctrl_p());
        type_text(&mut app, "design");
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert_eq!(app.rooms[app.active].name, "design");
        assert!(app.composer.is_empty());
        assert_eq!(app.rooms[0].draft, "unfinished rust draft");

        type_text(&mut app, "design note");
        app.on_event(ctrl_p());
        type_text(&mut app, "rust");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.rooms[app.active].name, "rust");
        assert_eq!(app.composer.text(), "unfinished rust draft");
        let design = app.rooms.iter().position(|r| r.name == "design").unwrap();
        assert_eq!(app.rooms[design].draft, "design note");
    }

    #[test]
    fn settings_actions_open_expected_flows() {
        let (mut app, mut terminal) = drawn();
        app.on_event(ctrl_p());
        type_text(&mut app, "download folder");
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(
            &app.modal,
            Some(Modal::Settings(menu)) if menu.editing.is_some()
        ));

        app.on_event(key(KeyCode::Esc));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());

        // React opens the standalone Quick-React Pill; `+` morphs into the full picker.
        app.on_event(alt_up());
        app.on_event(ctrl_p());
        type_text(&mut app, "react");
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(&app.modal, Some(Modal::QuickReact(_))));
        app.on_event(key(KeyCode::Char('+')));
        assert!(matches!(
            &app.modal,
            Some(Modal::Emoji(p)) if p.react_to.is_some()
        ));

        app.on_event(key(KeyCode::Esc));
        // Log out selects the Settings row WITHOUT asking; first Enter
        // asks without logging out, second Enter dispatches MatrixCmd::Logout.
        let (handle, mut rx) = crate::matrix::MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.user_id = Some("@alice:example.org".into());
        app.on_event(ctrl_p());
        type_text(&mut app, "log out");
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(
            &app.modal,
            Some(Modal::Settings(menu)) if menu.current() == Setting::Logout
        ));
        assert_eq!(app.window_asks(), None);
        // (Whether something waits to be sent, which would be lost.)
        let asks_queued = |sent| matches!(sent, Ok(crate::matrix::MatrixCmd::AskQueued { .. }));
        assert!(asks_queued(rx.try_recv()));
        assert!(rx.try_recv().is_err());

        // First Enter, a moment after the window opened, only arms confirmation; no Logout
        // command sent.
        app.after_a_pause();
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.window_asks(), Some(About::Logout));
        // (Only that once more, and the question whether messages are caught meanwhile.)
        assert!(matches!(
            rx.try_recv(),
            Ok(crate::matrix::MatrixCmd::Devices(
                crate::matrix::DevicesCmd::CatchesAfterLogout { .. }
            ))
        ));
        assert!(asks_queued(rx.try_recv()));
        assert!(rx.try_recv().is_err());

        // Second Enter confirms and sends MatrixCmd::Logout, a moment after the window opened.
        app.after_a_pause();
        app.is_seen();
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert!(matches!(
            rx.try_recv(),
            Ok(crate::matrix::MatrixCmd::Logout)
        ));
        redraw(&mut app, &mut terminal);
    }

    #[test]
    fn notifications_attach_save_thread_and_index_actions() {
        let (mut app, mut terminal) = drawn();
        // Toggle notifications from the palette.
        let before_mode = app.notify_mode;
        app.on_event(ctrl_p());
        type_text(&mut app, "notifications");
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert_ne!(app.notify_mode, before_mode);

        // Attach via palette puts `/upload ` into composer and is disabled while editing.
        app.on_event(ctrl_p());
        type_text(&mut app, "attach a file");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.composer.text(), "/upload ");
        app.composer.take();

        let own = app.rooms[app.active]
            .messages
            .iter()
            .rposition(|m| m.own && m.image.is_none())
            .expect("demo room has an editable own message");
        app.timeline.selected = Some(own);
        app.focus = Pane::Timeline;
        app.on_event(key(KeyCode::Char('e')));
        assert!(matches!(app.compose_mode, ComposeMode::Edit(_)));
        let edited_before = app.composer.text().to_owned();
        app.on_event(ctrl_p());
        type_text(&mut app, "attach a file");
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        assert_eq!(app.composer.text(), edited_before);
        app.on_event(key(KeyCode::Esc));
        app.perform(Action::CancelCompose);

        // Save is disabled when nothing saveable is selected, and enabled on file messages.
        app.timeline.selected = Some(own);
        app.focus = Pane::Timeline;
        assert!(!app.can_save());
        app.on_event(ctrl_p());
        type_text(&mut app, "save file");
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        app.on_event(key(KeyCode::Esc));

        let selected = app.timeline.selected.unwrap();
        let key_url = "mxc://example.org/spec".to_owned();
        app.rooms[app.active].messages[selected].file = Some(crate::model::Attachment {
            key: key_url.clone(),
            name: "spec.pdf".into(),
            size: Some(128),
            kind: crate::model::MediaKind::File,
            source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
                matrix_sdk::ruma::OwnedMxcUri::from(key_url),
            )),
            audio: None,
            mime: None,
            gif_loop: false,
        });
        assert!(app.can_save());
        app.on_event(ctrl_p());
        type_text(&mut app, "save file");
        let enabled = match &app.modal {
            Some(Modal::Palette(p)) => p.entry_at(p.place.selected).is_some_and(|e| e.enabled),
            _ => unreachable!(),
        };
        assert!(enabled);
        app.on_event(key(KeyCode::Esc));

        // Out-of-range Action::OpenRoom / Action::SelectTheme are harmless no-ops.
        let active_before = app.active;
        let theme_before = app.wanted_theme.clone();
        app.perform(Action::OpenRoom(999));
        app.perform(Action::SelectTheme(999));
        assert_eq!(app.active, active_before);
        assert_eq!(app.wanted_theme, theme_before);
        redraw(&mut app, &mut terminal);
    }

    #[test]
    fn room_jump_from_open_thread_closes_thread_without_leaking_draft() {
        let (mut app, mut terminal) = drawn();
        type_text(&mut app, "rust room draft");

        // Select a message and open its thread via the command palette.
        app.on_event(key(KeyCode::Up));
        app.on_event(ctrl_p());
        type_text(&mut app, "open the message's thread");
        app.on_event(key(KeyCode::Enter));
        assert!(app.thread_open());
        assert!(app.composer.is_empty());

        // Type inside the thread, then switch rooms using the palette.
        type_text(&mut app, "thread secret draft");
        app.on_event(ctrl_p());
        type_text(&mut app, "design");
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert!(!app.thread_open());
        assert_eq!(app.rooms[app.active].name, "design");
        assert!(app.composer.is_empty());

        // Returning to the original room keeps its room draft intact and isolates the thread draft.
        app.on_event(ctrl_p());
        type_text(&mut app, "rust");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.rooms[app.active].name, "rust");
        assert_eq!(app.composer.text(), "rust room draft");

        // CloseThread via palette closes an open thread back to the room.
        app.on_event(key(KeyCode::Up));
        app.on_event(ctrl_p());
        type_text(&mut app, "open the message's thread");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.composer.text(), "thread secret draft");
        app.on_event(ctrl_p());
        type_text(&mut app, "close thread");
        app.on_event(key(KeyCode::Enter));
        assert!(!app.thread_open());
        assert_eq!(app.composer.text(), "rust room draft");
        redraw(&mut app, &mut terminal);
    }

    #[test]
    fn palette_allowed_over_viewer_and_blocked_in_auth_or_verify_popups() {
        let (mut app, mut terminal) = drawn();
        // Open design room (which has an image at message index 1) and open the picture viewer.
        let design = app.rooms.iter().position(|r| r.name == "design").unwrap();
        app.open_room(design);
        assert!(app.open_image(1));
        assert!(app.images.viewer_open());
        assert!(app.viewer_interactive());
        redraw(&mut app, &mut terminal);

        // Ctrl-P opens the palette over the viewer; Esc closes only the palette.
        assert!(app.binds(crate::input::KeyEvent::new(
            KeyCode::Char('p'),
            KeyModifiers::CONTROL,
        )));
        assert!(app.binds(crate::input::KeyEvent::new(
            KeyCode::F(1),
            KeyModifiers::NONE,
        )));
        app.on_event(ctrl_p());
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        assert!(app.images.viewer_open());
        assert!(!app.viewer_interactive());
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert!(app.images.viewer_open());
        assert!(app.viewer_interactive());

        // Phone key bar `☰` opens the palette over the viewer identically to desktop Ctrl-P.
        app.set_key_bar(true);
        redraw(&mut app, &mut terminal);
        let pal_bar = app
            .hits
            .rect_of(crate::ui::hit::HitId::KeyBar(
                crate::keybar::BarKey::Palette,
            ))
            .expect("phone keybar palette button");
        app.on_event(InputEvent::Mouse(crate::input::MouseEvent {
            kind: crate::input::MouseEventKind::Down(crate::input::MouseButton::Left),
            column: pal_bar.x,
            row: pal_bar.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        assert!(app.images.viewer_open());
        assert!(!app.viewer_interactive());
        // Backdrop tap dismisses only the palette, keeping the viewer open underneath.
        redraw(&mut app, &mut terminal);
        let backdrop = app
            .hits
            .rect_of(crate::ui::hit::HitId::Backdrop)
            .expect("palette backdrop");
        app.on_event(InputEvent::Mouse(crate::input::MouseEvent {
            kind: crate::input::MouseEventKind::Down(crate::input::MouseButton::Left),
            column: backdrop.x,
            row: backdrop.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.modal.is_none());
        assert!(app.images.viewer_open());
        app.set_key_bar(false);

        // F1 opens Help over the viewer; Esc closes only Help, keeping the viewer open.
        app.on_event(key(KeyCode::F(1)));
        assert!(app.help_open);
        assert!(app.images.viewer_open());
        assert!(!app.viewer_interactive());
        app.on_event(key(KeyCode::Esc));
        assert!(!app.help_open);
        assert!(app.images.viewer_open());
        assert!(app.viewer_interactive());

        // Applying a theme from the palette keeps the viewer open underneath.
        app.on_event(ctrl_p());
        type_text(&mut app, "gruvbox-dark");
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert!(app.images.viewer_open());
        assert_eq!(app.theme.name, "gruvbox-dark");

        // Switching rooms via the palette closes the viewer so the new room is visible.
        app.on_event(ctrl_p());
        type_text(&mut app, "rust");
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert!(!app.images.viewer_open());
        assert_eq!(app.room().unwrap().name, "rust");

        // Login form blocks Ctrl-P and Action::OpenPalette without typing 'p'.
        app.open_modal(Modal::Login(crate::modal::LoginForm::new(None)));
        app.on_event(ctrl_p());
        assert!(matches!(&app.modal, Some(Modal::Login(f)) if f.homeserver == "matrix.org"));
        app.perform(Action::OpenPalette);
        assert!(matches!(&app.modal, Some(Modal::Login(_))));

        // Recovery form blocks Ctrl-P and Action::OpenPalette without typing 'p'.
        app.open_modal(Modal::Recovery(crate::modal::RecoveryForm::default()));
        app.on_event(ctrl_p());
        assert!(matches!(&app.modal, Some(Modal::Recovery(f)) if f.key.is_empty()));
        app.perform(Action::OpenPalette);
        assert!(matches!(&app.modal, Some(Modal::Recovery(_))));

        // Verification popup blocks Ctrl-P and Action::OpenPalette.
        app.open_modal(Modal::Verify(crate::verify::VerifyPopup::flow()));
        app.on_event(ctrl_p());
        assert!(matches!(&app.modal, Some(Modal::Verify(_))));
        app.perform(Action::OpenPalette);
        assert!(matches!(&app.modal, Some(Modal::Verify(_))));
    }

    #[test]
    fn wide_chars_paste_ctrl_u_and_wheel_scroll() {
        let (mut app, mut terminal) = drawn();
        app.rooms.push(crate::model::Room::new(
            "!wide:x",
            "日本語コミュニティ 🎉 very-long-room-name-for-truncation-testing",
            RoomKind::Room,
        ));
        app.on_event(ctrl_p());
        redraw(&mut app, &mut terminal);

        // Paste wide query longer than popup width and verify redraw + Ctrl-U reset work.
        let long_query = "日本語".repeat(30);
        app.on_event(InputEvent::Paste(long_query));
        redraw(&mut app, &mut terminal);
        app.on_event(key_mod(KeyCode::Char('u'), KeyModifiers::CONTROL));
        redraw(&mut app, &mut terminal);

        // Filter to the wide room and jump to it.
        app.on_event(InputEvent::Paste("日本語".into()));
        redraw(&mut app, &mut terminal);
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert_eq!(app.rooms[app.active].id, "!wide:x");

        // Mouse wheel scrolls inside the open palette without scrolling the timeline.
        let tl_scroll = app.timeline.scroll;
        app.on_event(ctrl_p());
        redraw(&mut app, &mut terminal);
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 40,
            row: 15,
            modifiers: KeyModifiers::NONE,
        }));
        redraw(&mut app, &mut terminal);
        let scroll = match &app.modal {
            Some(Modal::Palette(p)) => p.place.scroll,
            _ => unreachable!(),
        };
        assert!(scroll > 0);
        assert_eq!(app.timeline.scroll, tl_scroll);
    }

    #[test]
    fn palette_query_edits_mid_text_and_clicks_to_place() {
        let (mut app, mut terminal) = drawn();
        let ctrl = |c: char| key_mod(KeyCode::Char(c), KeyModifiers::CONTROL);
        let ctrl_key = |code: KeyCode| key_mod(code, KeyModifiers::CONTROL);
        let alt = |c: char| key_mod(KeyCode::Char(c), KeyModifiers::ALT);

        app.on_event(ctrl_p());
        type_text(&mut app, "cafe\u{0301} beta");
        app.on_event(ctrl_key(KeyCode::Left)); // before "beta"
        app.on_event(ctrl('k')); // "cafe\u{0301} "
        app.on_event(key(KeyCode::Backspace)); // "cafe\u{0301}"
        app.on_event(key(KeyCode::Home));
        app.on_event(alt('f'));
        app.on_event(key(KeyCode::Backspace)); // deletes whole e\u{0301}
        app.on_event(key(KeyCode::Char('e')));
        match &app.modal {
            Some(Modal::Palette(p)) => assert_eq!(p.query, "cafe"),
            other => panic!("unexpected modal: {other:?}"),
        }

        // Paste multiline text and click inside the rendered query row.
        app.on_event(ctrl('u'));
        app.on_event(InputEvent::Paste("theme\nsecond".into()));
        redraw(&mut app, &mut terminal);
        let (col, row) = find(&terminal, "theme");
        app.on_event(click(col + 2, row)); // th|eme
        app.on_event(key(KeyCode::Delete)); // thme
        match &app.modal {
            Some(Modal::Palette(p)) => {
                assert_eq!(p.query, "thme");
                assert!(!p.filtered.is_empty());
            }
            other => panic!("unexpected modal: {other:?}"),
        }
    }

    /// "First room" and "Last room" run from the composer take the focus to the room
    /// list, so its cursor is drawn and a narrow window shows the list instead of the
    /// chat.
    #[test]
    fn first_and_last_room_from_the_palette_show_the_list_with_the_cursor() {
        use crate::ui::hit::HitId;
        for width in [100, 50] {
            for (query, action) in [
                ("first room", Action::SidebarTop),
                ("last room", Action::SidebarBottom),
            ] {
                let mut app = App::demo();
                let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
                redraw(&mut app, &mut terminal);
                assert_eq!(app.focus, Pane::Composer, "{width} {query}");
                assert_eq!(
                    app.hits.rect_of(HitId::Pane(Pane::Sidebar)).is_some(),
                    width == 100,
                    "{width} {query}: the list before"
                );

                app.on_event(ctrl_p());
                type_text(&mut app, query);
                match &app.modal {
                    Some(Modal::Palette(p)) => assert_eq!(
                        p.entry_at(0).map(|e| (e.target.clone(), e.enabled)),
                        Some((Target::Action(action), true)),
                        "{width} {query}"
                    ),
                    other => panic!("{width} {query}: unexpected modal: {other:?}"),
                }
                app.on_event(key(KeyCode::Enter));
                assert!(app.modal.is_none(), "{width} {query}");
                assert_eq!(app.focus, Pane::Sidebar, "{width} {query}");
                let count = app.visible_rooms().len();
                assert!(count > 1, "{width} {query}");
                let cursor = if action == Action::SidebarTop {
                    0
                } else {
                    count - 1
                };
                assert_eq!(app.sidebar.cursor, cursor, "{width} {query}");

                // The list is on screen, at either width, with the room under the
                // cursor in view; the chat stays open behind it.
                redraw(&mut app, &mut terminal);
                assert!(
                    app.hits.rect_of(HitId::Pane(Pane::Sidebar)).is_some(),
                    "{width} {query}: the list after"
                );
                let room = app.cursor_room().expect("a room under the cursor");
                assert!(
                    app.hits.rect_of(HitId::Room(room)).is_some(),
                    "{width} {query}: the cursor's room is out of view"
                );
                assert!(!app.chat_closed(), "{width} {query}");
            }
        }
    }

    /// What the list in this file said, compared with the table.
    #[test]
    fn the_table_says_which_actions_are_about_the_message() {
        use crate::action::table::{About, tests::every_action};
        for action in every_action() {
            let is = action.facts().about == About::Message;
            for viewer_saves in [false, true] {
                for focus in [Pane::Sidebar, Pane::Timeline, Pane::Composer] {
                    let was = palette_action_targets_message(action, viewer_saves, focus);
                    let differs = match action {
                        Action::Save | Action::OpenExternal => viewer_saves,
                        Action::ContextMenu => focus == Pane::Timeline,
                        _ => false,
                    };
                    assert_eq!(is != was, differs, "{action:?} {viewer_saves} {focus:?}");
                }
            }
        }
    }
}
