//! The settings menu: what each row shows, and what a change of it does, now and in the
//! configuration file. The rows themselves are `Setting` in `modal/settings.rs`, the file is read in
//! `config.rs`; the colours have `themes.rs`.

use super::App;
use super::os_request::OsRequest;
use crate::app::question::{About, Pressed};
use crate::lineedit::LineEdit;
use crate::matrix::MatrixCmd;
use crate::modal::{Modal, Setting, SettingKind, TextSetting};
use crate::notes;
use crate::theme::ColorScheme;
use crate::ui::{SIDEBAR_MIN, max_sidebar};

impl App {
    /// The browser font size in CSS pixels (`10..=24`, default `15`).
    pub fn text_size(&self) -> u8 {
        self.text_size
    }

    /// Steps the browser font size by `delta` CSS pixels (clamped to `10..=24`), saving
    /// `"text_size"` when it changes. Returns whether the size changed.
    pub fn step_text_size(&mut self, delta: i8) -> bool {
        if !self.platform.is_browser() {
            return false;
        }
        let next = self
            .text_size
            .saturating_add_signed(delta)
            .clamp(crate::config::TEXT_SIZE_MIN, crate::config::TEXT_SIZE_MAX);
        if next == self.text_size {
            return false;
        }
        self.text_size = next;
        self.save_setting("text_size", i64::from(self.text_size));
        self.dirty = true;
        true
    }

    /// Writes one setting to the configuration file (there is none in demo mode).
    pub(super) fn save_setting(&mut self, key: &str, value: impl Into<toml_edit::Value>) {
        if !self.config_stored {
            return;
        }
        if let Err(err) = crate::config::save_setting(self.storage.as_ref(), key, value) {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), key, "could not save setting");
            self.show_toast(format!("Could not save the setting: {err:#}"));
        }
    }

    /// Removes one setting from the configuration file (there is none in demo mode).
    pub(super) fn remove_setting(&mut self, key: &str) {
        if !self.config_stored {
            return;
        }
        if let Err(err) = crate::config::remove_setting(self.storage.as_ref(), key) {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), key, "could not remove setting");
            self.show_toast(format!("Could not save the setting: {err:#}"));
        }
    }

    /// Quick-reaction slots resolved with the current [`Self::skin_tone`] applied live.
    pub(crate) fn quick_reactions(&self) -> Vec<&'static emojis::Emoji> {
        crate::emoji::resolve_quick_reactions(
            self.quick_reactions_config.as_deref(),
            self.skin_tone,
        )
    }

    /// What the settings menu shows next to a row.
    pub(crate) fn setting_value(&self, setting: Setting) -> String {
        let switch = |on: bool| if on { "on" } else { "off" }.to_owned();
        match setting {
            Setting::Theme => self.wanted_theme.clone(),
            Setting::ThemePairing => switch(
                self.has_theme_pair()
                    || matches!(self.modal, Some(Modal::Settings(ref menu)) if menu.show_theme_pair),
            ),
            Setting::ThemeDark => self.theme_dark.as_deref().unwrap_or("(unset)").to_owned(),
            Setting::ThemeLight => self.theme_light.as_deref().unwrap_or("(unset)").to_owned(),
            Setting::SidebarWidth => self.sidebar.width.to_string(),
            Setting::TextSize => format!("{} px", self.text_size),
            Setting::RoomPreviews => switch(self.room_previews),
            Setting::LinkPreviews => self.link_previews.label().to_owned(),
            Setting::DateStyle => self.date_style.label().to_owned(),
            Setting::SkinTone => self.skin_tone.label().to_owned(),
            Setting::BigEmoji => switch(self.big_emoji),
            Setting::AnimatedImages => self.animated_images.label().to_owned(),
            Setting::PhoneEnter => self.phone_enter.label().to_owned(),
            Setting::Mouse => switch(self.mouse),
            Setting::EscClosesChat => switch(self.esc_closes_chat),
            Setting::RoomsBar => switch(self.rooms_bar),
            Setting::TypingNotices => switch(self.typing_notices),
            Setting::ReadReceipts => switch(self.read_receipts),
            Setting::ReadMarkers => switch(self.read_markers),
            Setting::RemovePictureMetadata => switch(self.remove_picture_metadata),
            Setting::SearchHistory => if self.search_history {
                "3 months"
            } else {
                "off"
            }
            .to_owned(),
            Setting::Notifications => crate::notify::setting_label(
                self.platform,
                self.notify_mode != crate::notify::NotifyMode::Off,
                self.notification_permission,
            )
            .to_owned(),
            Setting::DoNotDisturb => switch(self.do_not_disturb),
            Setting::WindowTitle => switch(self.window_title),
            Setting::DownloadDir => crate::files::display(&self.download_dir()),
            Setting::AudioPlayer => self.audio.setting_text(),
            Setting::PlaybackSpeed => match self.audio_speed_refused() {
                Some(why) => format!("{} ({why})", self.audio.speed.label()),
                None => self.audio.speed.label().to_owned(),
            },
            Setting::AudioRecorder => self.audio.recorder_setting_text(),
            Setting::TranscribeCommand => self.notes.transcribe_text(),
            Setting::TranscribeModel => match self.notes.transcribe_model.trim() {
                "" => "(not set)".to_owned(),
                model => crate::text::sanitize_line(model),
            },
            Setting::TranslateCommand => self.notes.translate_text(),
            Setting::TranslateLanguage => crate::notes::language(&self.notes.translate_language),
            Setting::KeepNotes => switch(self.notes.keep),
            Setting::SummaryCommand => self.summary_setting_text(),
            Setting::Keys => self.keymap.preset_summary(),
            Setting::Connection => self.connection_text(),
            Setting::Profile => self.own_profile_summary(),
            Setting::Encryption => crate::verify::setting_text(self.verify.security).to_owned(),
            Setting::Sessions | Setting::Keywords | Setting::Doctor => "Enter to view".to_owned(),
            Setting::KeyBackup => {
                crate::devices::backup_setting_text(self.verify.security).to_owned()
            }
            Setting::IgnoredUsers => match self.ignored_users.len() {
                0 => "None".to_owned(),
                1 => "1 user".to_owned(),
                n => format!("{n} users"),
            },
            Setting::RecordVoice => {
                if !self.browser_voice_supported() {
                    "not available".to_owned()
                } else if self.record_voice {
                    "on".to_owned()
                } else {
                    "off".to_owned()
                }
            }
            Setting::PushWhenClosed => self.push_shown().value.to_owned(),
            Setting::Logout => self.user_id.clone().unwrap_or_default(),
        }
    }

    /// A typed setting as it is edited.
    pub(super) fn setting_text(&self, setting: TextSetting) -> String {
        match setting {
            TextSetting::DownloadDir => self.download_dir.clone(),
            TextSetting::AudioPlayer => self.audio.setting.clone(),
            TextSetting::AudioRecorder => self.audio.recorder_setting.clone(),
            TextSetting::TranscribeCommand => self.notes.transcribe_command.clone(),
            TextSetting::TranscribeModel => self.notes.transcribe_model.clone(),
            TextSetting::TranslateCommand => self.notes.translate_command.clone(),
            TextSetting::TranslateLanguage => notes::language(&self.notes.translate_language),
            TextSetting::SummaryCommand => self.collect.summary_setting().to_owned(),
        }
    }

    /// Enter in the field of a typed setting.
    pub(super) fn set_setting_text(&mut self, setting: TextSetting, text: &str) {
        match setting {
            TextSetting::DownloadDir => self.set_download_dir(text),
            TextSetting::AudioPlayer => self.set_audio_player(text),
            TextSetting::AudioRecorder => self.set_audio_recorder(text),
            TextSetting::TranscribeCommand => self.set_transcribe_command(text),
            TextSetting::TranscribeModel => self.set_transcribe_model(text),
            TextSetting::TranslateCommand => self.set_translate_command(text),
            TextSetting::TranslateLanguage => self.set_translate_language(text),
            TextSetting::SummaryCommand => self.set_summary_command(text),
        }
    }

    /// Changes a setting from the menu: `delta` is -1 or 1 for ◂ ▸, 0 for Enter or a
    /// click on the row.
    pub(super) fn change_setting(&mut self, setting: Setting, delta: i8) {
        if !setting.available_on(self.platform) {
            return;
        }
        // ◂ ▸ are for a value: a field and a window open with Enter.
        if delta != 0 && !matches!(setting.kind(), SettingKind::Switch | SettingKind::Choice) {
            return;
        }
        match setting {
            Setting::Theme => self.step_theme(if delta < 0 { -1 } else { 1 }),
            Setting::ThemePairing => self.toggle_theme_pairing(),
            Setting::ThemeDark => {
                self.step_slot_theme(ColorScheme::Dark, if delta < 0 { -1 } else { 1 });
            }
            Setting::ThemeLight => {
                self.step_slot_theme(ColorScheme::Light, if delta < 0 { -1 } else { 1 });
            }
            Setting::SidebarWidth => {
                if delta != 0 {
                    let width = self.sidebar.width.saturating_add_signed(2 * delta as i16);
                    self.sidebar.width = width.clamp(SIDEBAR_MIN, max_sidebar(self.screen.width));
                    self.save_setting("sidebar_width", self.sidebar.width as i64);
                }
            }
            Setting::TextSize => {
                if delta != 0 {
                    self.step_text_size(if delta < 0 { -1 } else { 1 });
                }
            }
            Setting::Mouse => {
                self.mouse = !self.mouse;
                if !self.mouse {
                    // No more pointer events will come to clear this.
                    self.dragging_splitter = false;
                }
                self.save_setting("mouse", self.mouse);
            }
            Setting::EscClosesChat => {
                self.esc_closes_chat = !self.esc_closes_chat;
                self.save_setting("esc_closes_chat", self.esc_closes_chat);
                // Switched off, there is no such thing as no chat open: the room
                // that was left is back (with no rooms at all, the first one that
                // comes opens as at the start).
                if !self.esc_closes_chat && self.chat_closed {
                    if self.active < self.rooms.len() {
                        // `show_room`: the list follows, out of a space the room is
                        // not in.
                        self.show_room(self.active);
                    } else {
                        self.chat_closed = false;
                    }
                }
            }
            Setting::RoomsBar => {
                self.rooms_bar = !self.rooms_bar;
                self.save_setting("rooms_bar", self.rooms_bar);
                // Pictures are placed by row: the chat moves up or down a line.
                self.repaint = true;
            }
            Setting::TypingNotices => {
                self.typing_notices = !self.typing_notices;
                self.save_setting("typing_notices", self.typing_notices);
                self.update_typing();
            }
            Setting::ReadReceipts => {
                self.read_receipts = !self.read_receipts;
                self.save_setting("read_receipts", self.read_receipts);
            }
            Setting::DoNotDisturb => {
                self.do_not_disturb = !self.do_not_disturb;
                self.save_setting("do_not_disturb", self.do_not_disturb);
                // What was waiting to be shown is not shown later either.
                self.pending_notices.clear();
                self.count_notices.clear();
                self.show_toast(if self.do_not_disturb {
                    "Do not disturb: no notifications"
                } else {
                    "Notifications are back on"
                });
            }
            Setting::WindowTitle => {
                self.window_title = !self.window_title;
                self.save_setting("window_title", self.window_title);
                // Off, the event loop puts the old title back; on again, ours is
                // written at once.
                self.title_written = None;
            }
            Setting::ReadMarkers => {
                self.read_markers = !self.read_markers;
                self.save_setting("read_markers", self.read_markers);
                // The rows are laid out afresh.
                self.timeline_rev += 1;
            }
            Setting::RemovePictureMetadata => {
                // Every command that sends a picture says it (`App::picture_metadata`).
                self.remove_picture_metadata = !self.remove_picture_metadata;
                self.save_setting("remove_picture_metadata", self.remove_picture_metadata);
            }
            Setting::SearchHistory => {
                self.search_history = !self.search_history;
                self.save_setting("search_history", self.search_history);
                // Off stops a fetch at once; on starts one unless one finished.
                self.send_matrix(MatrixCmd::SearchHistory {
                    enabled: self.search_history,
                });
            }
            Setting::PhoneEnter => {
                self.phone_enter = self.phone_enter.step(if delta < 0 { -1 } else { 1 });
                self.save_setting("phone_enter", self.phone_enter.name());
            }
            Setting::PlaybackSpeed => {
                self.step_audio_speed(if delta < 0 { -1 } else { 1 });
            }
            Setting::LinkPreviews => {
                self.link_previews = self.link_previews.step(if delta < 0 { -1 } else { 1 });
                self.save_setting("link_previews", self.link_previews.name());
                // The rows are laid out afresh (the previews appear or go).
                self.timeline_rev += 1;
            }
            Setting::DateStyle => {
                self.date_style = self.date_style.step(if delta < 0 { -1 } else { 1 });
                self.save_setting("date_style", self.date_style.name());
                // Nothing else to do: the style is part of what the rows are laid out
                // with (`App::dates`), so they are laid out afresh with it.
            }
            Setting::SkinTone => {
                self.skin_tone = self.skin_tone.step(if delta < 0 { -1 } else { 1 });
                self.save_setting("skin_tone", self.skin_tone.name());
            }
            Setting::BigEmoji => {
                self.big_emoji = !self.big_emoji;
                // The rows are laid out with it (see `Lay::big`), so they follow by
                // themselves.
                self.save_setting("big_emoji", self.big_emoji);
            }
            Setting::AnimatedImages => {
                self.animated_images = self.animated_images.step(if delta < 0 { -1 } else { 1 });
                self.images.set_animated_images(self.animated_images);
                self.save_setting("animated_images", self.animated_images.name());
            }
            Setting::RoomPreviews => {
                self.room_previews = !self.room_previews;
                self.send_matrix(MatrixCmd::Previews(self.room_previews));
                self.sidebar.reveal_cursor = true;
                self.save_setting("room_previews", self.room_previews);
            }
            Setting::Notifications => {
                use crate::notify::{NotificationPermission, NotifyMode};
                if self.platform.is_browser() {
                    if self.notification_permission == NotificationPermission::Unavailable {
                        self.show_toast("Notifications are not available in this browser");
                        return;
                    }
                    let granted = self.notification_permission == NotificationPermission::Granted;
                    let on_mode = match self.notify_mode_on {
                        NotifyMode::Desktop => NotifyMode::Desktop,
                        NotifyMode::Auto | NotifyMode::Terminal | NotifyMode::Off => {
                            NotifyMode::Auto
                        }
                    };
                    if delta > 0 {
                        // "Allow notifications": keep notifications on and ask the
                        // browser for permission inside the user's gesture.
                        if self.notify_mode == NotifyMode::Off {
                            self.notify_mode = on_mode;
                            self.save_setting("notifications", self.notify_mode.name());
                        }
                        if !granted {
                            self.os_requests
                                .push(OsRequest::RequestNotificationPermission);
                        }
                    } else {
                        self.notify_mode = if self.notify_mode == NotifyMode::Off {
                            on_mode
                        } else {
                            NotifyMode::Off
                        };
                        self.save_setting("notifications", self.notify_mode.name());
                        if self.notify_mode != NotifyMode::Off && !granted {
                            self.os_requests
                                .push(OsRequest::RequestNotificationPermission);
                        }
                    }
                } else {
                    self.notify_mode = if self.notify_mode == NotifyMode::Off {
                        self.notify_mode_on
                    } else {
                        NotifyMode::Off
                    };
                    self.save_setting("notifications", self.notify_mode.name());
                }
            }
            Setting::PushWhenClosed => self.change_push(delta),
            Setting::RecordVoice => {
                if !self.browser_voice_supported() {
                    self.record_voice = false;
                    self.show_toast(
                        "This browser cannot record voice messages (needs MediaRecorder with WebM/Opus)",
                    );
                    return;
                }
                self.record_voice = !self.record_voice;
                self.save_setting("record_voice", self.record_voice);
                if self.record_voice {
                    self.show_toast(
                        "Voice message recording enabled; the microphone is asked when you first record",
                    );
                } else {
                    self.cancel_recording();
                    self.stop_draft_audio();
                    self.show_toast("Record voice messages: off");
                }
            }
            Setting::DownloadDir
            | Setting::AudioPlayer
            | Setting::AudioRecorder
            | Setting::TranscribeCommand
            | Setting::TranscribeModel
            | Setting::TranslateCommand
            | Setting::TranslateLanguage
            | Setting::SummaryCommand => {
                if let SettingKind::Text(typed) = setting.kind() {
                    let text = self.setting_text(typed);
                    if let Some(Modal::Settings(menu)) = &mut self.modal {
                        menu.editing = Some(LineEdit::from(text.as_str()));
                    }
                }
            }
            Setting::KeepNotes => self.toggle_keep_notes(),
            Setting::Keys => self.open_keybinds_editor(),
            Setting::Connection => {}
            Setting::Doctor => {
                // In the settings' place; any other popup stays.
                if matches!(self.modal, Some(Modal::Settings(_))) {
                    self.modal = None;
                }
                self.open_doctor();
            }
            Setting::Profile => {
                self.modal = None;
                self.open_own_profile();
            }
            Setting::Encryption => {
                self.modal = None;
                self.start_verification();
            }
            Setting::IgnoredUsers => self.open_ignored_users(),
            Setting::Sessions => self.open_sessions(),
            Setting::Keywords => self.open_keywords(),
            Setting::KeyBackup => self.open_keys(),
            Setting::Logout => {
                if self.is_demo() {
                    self.show_toast("The demo has no account to log out of");
                    return;
                }
                if !self.worker_live() {
                    self.show_toast("Not connected; restart the connection before logging out");
                    return;
                }
                match self.pressed(About::Logout) {
                    Pressed::Yes => {
                        self.modal = None;
                        self.send_matrix(MatrixCmd::Logout);
                        // (Once the worker has logged out nobody knows whose it was.)
                        self.forget_what_ended();
                        // Nothing may be sent for the old session from here on.
                        self.reset_session();
                        // At once: a quit before the worker is done must not leave them.
                        self.forget_what_the_account_kept();
                        self.show_toast("Logging out…");
                    }
                    Pressed::Asks => {
                        // The question does not wait for the answer.
                        let request = self.devices.next_request + 1;
                        self.devices.next_request = request;
                        if let Some(Modal::Settings(menu)) = &mut self.modal {
                            menu.logout_asks(request);
                        }
                        self.send_matrix(MatrixCmd::Devices(
                            crate::matrix::DevicesCmd::CatchesAfterLogout { request },
                        ));
                        self.ask_queued();
                    }
                    Pressed::Waits => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod kept;
#[cfg(test)]
mod tests;
