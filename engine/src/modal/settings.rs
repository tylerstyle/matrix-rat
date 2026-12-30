//! The settings window: which rows there are (`settings!` makes `Setting` from one list), the
//! group, the kind, the name and the hint of each, and which of them is highlighted.
//!
//! What a row shows as its value and what a change of it does is in `app/settings.rs`; the file
//! with the settings is read and written in `config.rs`.

use std::borrow::Cow;

use crate::action::Action;
use crate::input::{KeyCode, KeyEvent, KeyModifiers};
use crate::keymap::{Context, Keymap};
use crate::lineedit::LineEdit;
use crate::lists::Move;
use crate::platform::Apps;

/// Makes [`Setting`], [`Setting::ALL`] and [`Setting::apps`] from one list: no setting can be left
/// out of it, and beside each stands which app has it.
macro_rules! settings {
    ($($(#[$doc:meta])* $setting:ident: $apps:ident,)*) => {
        /// The rows of the settings menu, in display order.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Setting {
            $($(#[$doc])* $setting,)*
        }

        impl Setting {
            pub const ALL: [Setting; [$(Setting::$setting),*].len()] = [$(Setting::$setting),*];

            /// Which of the two apps has the row. In the other one it is neither in the menu
            /// nor in the palette, and a value of it in the config is read and ignored.
            pub fn apps(self) -> Apps {
                match self {
                    $(Setting::$setting => Apps::$apps,)*
                }
            }
        }
    };
}

settings! {
    Theme: Both,
    /// Whether separate dark and light theme slots are enabled and shown.
    ThemePairing: Both,
    /// Theme used when the terminal is dark.
    ThemeDark: Both,
    /// Theme used when the terminal is light.
    ThemeLight: Both,
    SidebarWidth: Both,
    /// Font size in pixels in the browser (10 to 24). Offered only in the browser.
    TextSize: OnlyBrowser,
    RoomPreviews: Both,
    /// The line above the chat while the room list is out of sight (`rooms_bar`).
    RoomsBar: Both,
    /// Previews of the first link of a message, asked of the homeserver.
    LinkPreviews: Both,
    /// How the date beside the time of a message from an earlier day is written
    /// (`date_style`; see `crate::dates`).
    DateStyle: Both,
    /// Skin tone applied live to quick reactions, recent emoji, and the picker grid.
    SkinTone: Both,
    /// Messages of one to five emoji and nothing else are drawn big (`ui::jumbo`).
    BigEmoji: Both,
    /// Which pictures that move play (`images::animation`).
    AnimatedImages: Both,
    Mouse: OnlyTerminal,
    /// Whether `Esc` in the composer, with nothing left to cancel, closes the chat.
    EscClosesChat: Both,
    /// What Enter does on a phone's own keyboard in the browser's message box (new
    /// line or send). Offered only in the browser.
    PhoneEnter: OnlyBrowser,
    TypingNotices: Both,
    ReadReceipts: Both,
    /// Whether the messages say who has read them (shown next to `ReadReceipts`).
    ReadMarkers: Both,
    /// Whether the pictures that are sent lose their metadata (`crate::picture_metadata`).
    RemovePictureMetadata: Both,
    /// Whether three months of every room's history are fetched for search.
    SearchHistory: OnlyTerminal,
    Notifications: Both,
    /// Browser-only: notifications through Web Push while the app is closed, for an
    /// account whose server offers them (off by default, kept on each device).
    PushWhenClosed: OnlyBrowser,
    /// No notifications for now.
    DoNotDisturb: Both,
    /// The unread count in the terminal's window title (`window_title`).
    WindowTitle: Both,
    /// Words that make a message notify like a mention (push rules on the server).
    Keywords: Both,
    DownloadDir: OnlyTerminal,
    /// What plays voice and audio messages (text, like the download folder).
    AudioPlayer: OnlyTerminal,
    /// Voice and audio playback speed (`1×`, `1.25×`, `1.5×`, `2×`).
    PlaybackSpeed: Both,
    /// What records voice messages (text, like the audio player).
    AudioRecorder: OnlyTerminal,
    /// Browser-only switch enabling voice message recording (off by default).
    RecordVoice: OnlyBrowser,
    /// What transcribes voice and audio messages (text): `auto`, or a command.
    TranscribeCommand: OnlyTerminal,
    /// The model file `whisper-cli` is given (text).
    TranscribeModel: OnlyTerminal,
    /// What translates a message (text): a command; empty for none.
    TranslateCommand: OnlyTerminal,
    /// The language translated into (text).
    TranslateLanguage: OnlyTerminal,
    /// Whether transcripts and translations are kept in a file across restarts.
    KeepNotes: OnlyTerminal,
    /// The user's command that summarises unread messages (text, like the audio
    /// player); empty for none.
    SummaryCommand: OnlyTerminal,
    Keys: Both,
    /// What the app found where it runs (`Action::Doctor`).
    Doctor: Both,
    /// Current homeserver sync state (browser-only, read-only).
    Connection: OnlyBrowser,
    Profile: Both,
    Encryption: Both,
    /// The account's sessions (devices): rename, verify, sign out.
    Sessions: Both,
    /// Key backup and recovery, and message keys to and from a file.
    KeyBackup: Both,
    /// Manage users whose messages, previews and invitations are hidden.
    IgnoredUsers: Both,
    Logout: Both,
}

/// What kind of row a setting is: how it is drawn, and what Enter, Space, a click and
/// ◂ ▸ do on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKind {
    /// On or off, behind a dot. Every key and a click switch it.
    Switch,
    /// One of several values, between ◂ and ▸.
    Choice,
    /// Words of the user's, typed into the row after Enter.
    Text(TextSetting),
    /// Enter opens a window of its own. The row has nothing to say but that.
    Page,
    /// Says how something stands. Enter opens what there is to do about it.
    State,
}

/// The settings that are typed ([`SettingKind::Text`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextSetting {
    DownloadDir,
    AudioPlayer,
    AudioRecorder,
    TranscribeCommand,
    TranscribeModel,
    TranslateCommand,
    TranslateLanguage,
    SummaryCommand,
}

impl Setting {
    /// The group this row belongs to, for headings in the settings menu.
    pub fn group(self) -> &'static str {
        match self {
            Setting::Theme
            | Setting::ThemePairing
            | Setting::ThemeDark
            | Setting::ThemeLight
            | Setting::SidebarWidth
            | Setting::TextSize
            | Setting::RoomPreviews
            | Setting::RoomsBar
            | Setting::LinkPreviews
            | Setting::DateStyle
            | Setting::SkinTone
            | Setting::BigEmoji
            | Setting::AnimatedImages => "Appearance",
            Setting::Mouse
            | Setting::EscClosesChat
            | Setting::PhoneEnter
            | Setting::TypingNotices
            | Setting::ReadReceipts
            | Setting::ReadMarkers
            | Setting::RemovePictureMetadata
            | Setting::SearchHistory
            | Setting::Notifications
            | Setting::PushWhenClosed
            | Setting::DoNotDisturb
            | Setting::WindowTitle
            | Setting::Keywords
            | Setting::DownloadDir
            | Setting::AudioPlayer
            | Setting::PlaybackSpeed
            | Setting::AudioRecorder
            | Setting::RecordVoice
            | Setting::TranscribeCommand
            | Setting::TranscribeModel
            | Setting::TranslateCommand
            | Setting::TranslateLanguage
            | Setting::KeepNotes
            | Setting::SummaryCommand => "Behaviour",
            Setting::Keys | Setting::Doctor => "Help",
            Setting::Connection
            | Setting::Profile
            | Setting::Encryption
            | Setting::Sessions
            | Setting::KeyBackup
            | Setting::IgnoredUsers
            | Setting::Logout => "Account",
        }
    }

    /// What kind of row it is. What asks only for that asks here.
    pub fn kind(self) -> SettingKind {
        match self {
            Setting::ThemePairing
            | Setting::RoomPreviews
            | Setting::RoomsBar
            | Setting::BigEmoji
            | Setting::Mouse
            | Setting::EscClosesChat
            | Setting::TypingNotices
            | Setting::ReadReceipts
            | Setting::ReadMarkers
            | Setting::RemovePictureMetadata
            | Setting::SearchHistory
            | Setting::Notifications
            | Setting::PushWhenClosed
            | Setting::DoNotDisturb
            | Setting::WindowTitle
            | Setting::RecordVoice
            | Setting::KeepNotes => SettingKind::Switch,
            Setting::Theme
            | Setting::ThemeDark
            | Setting::ThemeLight
            | Setting::SidebarWidth
            | Setting::TextSize
            | Setting::LinkPreviews
            | Setting::DateStyle
            | Setting::SkinTone
            | Setting::AnimatedImages
            | Setting::PhoneEnter
            | Setting::PlaybackSpeed => SettingKind::Choice,
            Setting::DownloadDir => SettingKind::Text(TextSetting::DownloadDir),
            Setting::AudioPlayer => SettingKind::Text(TextSetting::AudioPlayer),
            Setting::AudioRecorder => SettingKind::Text(TextSetting::AudioRecorder),
            Setting::TranscribeCommand => SettingKind::Text(TextSetting::TranscribeCommand),
            Setting::TranscribeModel => SettingKind::Text(TextSetting::TranscribeModel),
            Setting::TranslateCommand => SettingKind::Text(TextSetting::TranslateCommand),
            Setting::TranslateLanguage => SettingKind::Text(TextSetting::TranslateLanguage),
            Setting::SummaryCommand => SettingKind::Text(TextSetting::SummaryCommand),
            Setting::Keywords | Setting::Doctor | Setting::Sessions => SettingKind::Page,
            Setting::Keys
            | Setting::Connection
            | Setting::Profile
            | Setting::Encryption
            | Setting::KeyBackup
            | Setting::IgnoredUsers
            | Setting::Logout => SettingKind::State,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Setting::Theme => "Theme",
            Setting::ThemePairing => "Follow dark/light",
            Setting::ThemeDark => "Dark theme",
            Setting::ThemeLight => "Light theme",
            Setting::SidebarWidth => "Room list width",
            Setting::TextSize => "Text size",
            Setting::RoomPreviews => "Room previews",
            Setting::LinkPreviews => "Link previews",
            Setting::DateStyle => "Date style",
            Setting::SkinTone => "Skin tone",
            Setting::BigEmoji => "Big emoji",
            Setting::AnimatedImages => "Animated pictures",
            Setting::Mouse => "Mouse",
            Setting::EscClosesChat => "Esc closes the chat",
            Setting::PhoneEnter => "Enter on phones",
            Setting::RoomsBar => "Rooms bar",
            Setting::TypingNotices => "Typing notices",
            Setting::ReadReceipts => "Read receipts",
            Setting::ReadMarkers => "Read markers",
            Setting::RemovePictureMetadata => "Remove picture metadata",
            Setting::SearchHistory => "Search history",
            Setting::Notifications => "Notifications",
            Setting::PushWhenClosed => "Notifications when closed",
            Setting::DoNotDisturb => "Do not disturb",
            Setting::Keywords => "Notification keywords",
            Setting::DownloadDir => "Download folder",
            Setting::AudioPlayer => "Audio player",
            Setting::PlaybackSpeed => "Playback speed",
            Setting::AudioRecorder => "Voice recorder",
            Setting::RecordVoice => "Record voice messages",
            Setting::TranscribeCommand => "Transcribe with",
            Setting::TranscribeModel => "Whisper model",
            Setting::TranslateCommand => "Translate with",
            Setting::TranslateLanguage => "Translate into",
            Setting::KeepNotes => "Keep transcripts",
            Setting::SummaryCommand => "Summary command",
            Setting::Keys => "Key bindings",
            Setting::Connection => "Connection",
            Setting::Profile => "Profile",
            Setting::Encryption => "Encryption",
            Setting::Sessions => "Sessions",
            Setting::KeyBackup => "Key backup",
            Setting::IgnoredUsers => "Ignored users",
            Setting::Logout => "Log out",
            Setting::WindowTitle => "Unread count in title",
            Setting::Doctor => "What the app found",
        }
    }

    #[cfg(test)]
    pub fn hint(self) -> &'static str {
        self.hint_for(crate::platform::Platform::Terminal)
    }

    /// What it does, and the keys for that as they are bound.
    pub fn hint_with(
        self,
        platform: crate::platform::Platform,
        keys: &Keymap,
    ) -> Cow<'static, str> {
        /// `{key}` is the one that does this.
        const NAMING_A_KEY: [(Setting, Action, &str); 5] = [
            (
                Setting::Theme,
                Action::CycleTheme,
                "{key} cycles this, or the active dark/light slot when paired; themes/ files reload live.",
            ),
            (
                Setting::SearchHistory,
                Action::SearchEverywhere,
                "Fetch three months of every room's messages in the background, so {key} finds them. Costs data and disk.",
            ),
            (
                Setting::DownloadDir,
                Action::Save,
                "Where {key} saves files and pictures. Enter to change; empty for the default.",
            ),
            (
                Setting::AudioPlayer,
                Action::PlayAudio,
                "What {key} plays voice and audio with: auto, or a command (the file is added). Enter to change.",
            ),
            (
                Setting::Keys,
                Action::ToggleHelp,
                "Edit key bindings or switch presets ({key} still opens the key overview).",
            ),
        ];
        let alt_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT);
        if self == Setting::PhoneEnter
            && keys.lookup(Context::Composer, alt_enter) == Some(Action::Newline)
        {
            return "For the phone keyboard's Enter and the key bar's ↵. Line break: Alt then Enter, or Line break in the palette (☰).".into();
        }
        NAMING_A_KEY
            .iter()
            .find(|(setting, ..)| *setting == self)
            .and_then(|(_, action, text)| Some(text.replace("{key}", keys.label_for(*action)?)))
            .map_or_else(|| self.hint_for(platform).into(), Cow::Owned)
    }

    /// The same where no key is bound to it.
    pub fn hint_for(self, platform: crate::platform::Platform) -> &'static str {
        if !platform.has_key_files() && self == Setting::KeyBackup {
            return "Whether your message keys are backed up; set up recovery, or enter your recovery key.";
        }
        if platform.is_browser() {
            match self {
                Setting::Notifications => {
                    return "Needs this page open, and Android may pause a background tab. For a closed app: the row below.";
                }
                Setting::WindowTitle => {
                    return "The tab's title shows how many messages wait: matrix-rat (3). Off: the tab's title is left alone.";
                }
                Setting::Doctor => {
                    return "Grid size, notifications, storage, keys and config as the app found them, to copy into a bug report.";
                }
                Setting::Connection => {
                    return "Sync state with your homeserver. Offline or errors also show at the bottom.";
                }
                Setting::BigEmoji => {
                    return "A message of one to five emoji and nothing else is shown bigger.";
                }
                Setting::PlaybackSpeed => {
                    return "1×, 1.25×, 1.5× or 2× for voice and audio messages (pitch kept).";
                }
                Setting::Theme
                | Setting::ThemePairing
                | Setting::ThemeDark
                | Setting::ThemeLight
                | Setting::SidebarWidth
                | Setting::TextSize
                | Setting::RoomPreviews
                | Setting::LinkPreviews
                | Setting::DateStyle
                | Setting::SkinTone
                | Setting::AnimatedImages
                | Setting::Mouse
                | Setting::EscClosesChat
                | Setting::PhoneEnter
                | Setting::RoomsBar
                | Setting::TypingNotices
                | Setting::ReadReceipts
                | Setting::ReadMarkers
                | Setting::RemovePictureMetadata
                | Setting::SearchHistory
                | Setting::DoNotDisturb
                | Setting::Keywords
                | Setting::DownloadDir
                | Setting::AudioPlayer
                | Setting::AudioRecorder
                | Setting::RecordVoice
                | Setting::PushWhenClosed
                | Setting::TranscribeCommand
                | Setting::TranscribeModel
                | Setting::TranslateCommand
                | Setting::TranslateLanguage
                | Setting::KeepNotes
                | Setting::SummaryCommand
                | Setting::Keys
                | Setting::Profile
                | Setting::Encryption
                | Setting::Sessions
                | Setting::KeyBackup
                | Setting::IgnoredUsers
                | Setting::Logout => {}
            }
        }
        match self {
            Setting::Theme => {
                "Used unless dark or light mode has a theme of its own; themes/ files reload live."
            }
            Setting::ThemePairing => "Use separate themes for dark and light desktop appearance.",
            Setting::ThemeDark => "Used when dark mode is active; (unset) follows Theme.",
            Setting::ThemeLight => "Used when light mode is active; (unset) follows Theme.",
            Setting::SidebarWidth => "You can also drag the line next to the room list.",
            Setting::TextSize => {
                "Font size in pixels (10 to 24). You can also pinch over the chat to resize."
            }
            Setting::RoomPreviews => {
                "Show the latest message under each room (and larger room pictures)."
            }
            Setting::LinkPreviews => {
                "Previews a first link. Your homeserver fetches the link, so it learns it; in encrypted rooms only with \"all rooms\"."
            }
            Setting::DateStyle => {
                "The date beside the time on messages from earlier days; today's show the time. Off: the time only."
            }
            Setting::SkinTone => {
                "Skin tone applied to quick reactions, recent emoji, and the emoji picker grid."
            }
            Setting::BigEmoji => {
                "A message of one to five emoji and nothing else is shown bigger, in terminals that can (kitty)."
            }
            Setting::AnimatedImages => {
                "GIFs and animated stickers: play while they are on screen, or once clicked, in terminals that can (kitty, Ghostty 1.4)."
            }
            Setting::Mouse => "Off: the terminal's own text selection works instead of clicking.",
            Setting::EscClosesChat => {
                "Esc in the composer, with nothing left to cancel, goes to the room list. Off: Esc stops at the composer."
            }
            Setting::PhoneEnter => {
                "For the phone keyboard's Enter and the key bar's ↵. The palette (☰) has a Line break, too."
            }
            Setting::RoomsBar => {
                "Room list hidden: a line above the chat. Rooms opens the list; a click opens a room with new notifications."
            }
            Setting::TypingNotices => "Show others when you are typing.",
            Setting::ReadReceipts => "Show others how far you have read.",
            Setting::ReadMarkers => "Show under messages who has read up to there.",
            Setting::RemovePictureMetadata => {
                "Pictures go without place, date and camera. HEIC, TIFF, SVG and raw ones are then not sent. Videos keep theirs."
            }
            Setting::SearchHistory => {
                "Fetch three months of every room's messages in the background, so the search of all rooms finds them. Costs data and disk."
            }
            Setting::Notifications => {
                "Tell you about new messages while you are in another room or window."
            }
            Setting::DoNotDisturb => {
                "No notifications for now. Unread marks and counts go on; the status line shows that it is on."
            }
            Setting::Keywords => {
                "Words that make a message notify you like a mention. Your server keeps them, so your other clients use them too."
            }
            Setting::DownloadDir => {
                "Where files and pictures are saved. Enter to change; empty for the default."
            }
            Setting::AudioPlayer => {
                "What plays voice and audio: auto, or a command (the file is added). Enter to change."
            }
            Setting::PlaybackSpeed => {
                "1×, 1.25×, 1.5× or 2× for voice and audio. mpv changes it while playing; ffplay from the next play."
            }
            Setting::AudioRecorder => {
                "What records voice messages: auto, or a command that writes raw sound (16-bit, mono, 48 kHz) to its output."
            }
            Setting::RecordVoice => {
                "Off by default; asks for the microphone only on your first recording. Stops at 10 minutes without sending."
            }
            Setting::PushWhenClosed => {
                "Through your server's push gateway, on this device: room and sender, never the text. Off by default."
            }
            Setting::TranscribeCommand => {
                "Audio to text on this machine: auto (whisper-cli, model below), or a command: given the file, it prints the text."
            }
            Setting::TranscribeModel => {
                "whisper-cli's model file, such as ~/models/ggml-base.bin. Without one, auto does not offer transcribing."
            }
            Setting::TranslateCommand => {
                "Reads a message, prints it in {lang} (set below). With a service, the text of encrypted rooms leaves this machine."
            }
            Setting::TranslateLanguage => {
                "The language messages are translated into, as your command wants it (en, German). Enter to change."
            }
            Setting::KeepNotes => {
                "On: transcripts and translations survive restarts, unencrypted in a file. Off: until you quit; the file goes."
            }
            Setting::SummaryCommand => {
                "Your Catch up command: summarises unread text or the last N (/catchup N). An online service gets encrypted text too."
            }
            Setting::Keys => "Edit key bindings or switch presets.",
            Setting::Connection => {
                "Sync state with your homeserver. Offline or errors also show at the bottom."
            }
            Setting::Profile => "Change your display name and profile picture.",
            Setting::Encryption => {
                "Verify this device with another of your devices, or see its status."
            }
            Setting::Sessions => {
                "Where your account is logged in: rename, verify or sign out a session."
            }
            Setting::KeyBackup => {
                "Whether your message keys are backed up; set up recovery or enter its key; keys to or from a file."
            }
            Setting::IgnoredUsers => {
                "View or unignore users whose messages and invitations are hidden."
            }
            Setting::Logout => {
                "Ends this session. Encrypted history needs your recovery key again."
            }
            Setting::WindowTitle => {
                "The terminal's title shows how many messages wait: matrix-rat (3). Off: the title is left alone."
            }
            Setting::Doctor => {
                "Terminal, pictures, clipboard, notifications, keys and config as the app found them, to copy into a bug report."
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct SettingsMenu {
    /// Index into `Setting::ALL`.
    pub selected: usize,
    /// The worker was asked, for the last question before a logout, whether messages are
    /// caught after one: its request.
    pub logout_asked: Option<u64>,
    /// It said that they are. Until then, and where it does not, the question says nothing
    /// of it.
    pub logout_caught: bool,
    /// The download folder, the audio player or the summary command while it is
    /// being typed.
    pub editing: Option<LineEdit>,
    /// Whether `ThemeDark` and `ThemeLight` slot rows are shown.
    pub show_theme_pair: bool,
    /// Where the app runs; determines which rows are shown.
    pub platform: crate::platform::Platform,
    /// How it was drawn last: the row that asks before a logout stays where it was.
    pub drawn: Option<crate::scroll::Drawn>,
    /// First visual line drawn when the settings list scrolls.
    pub scroll: usize,
    /// How many settings were on the screen as of the last draw: a page.
    pub page: usize,
    /// Whether the next draw should scroll the selected setting into view.
    pub reveal: bool,
    /// Whether the selected setting was on screen in the last draw (defaults to `true`
    /// so non-drawing tests act on the selected setting immediately).
    pub selected_visible: bool,
    /// The settings whose label was on the screen in the last draw (indices into
    /// `Setting::ALL`).
    pub seen: Vec<usize>,
}

impl Default for SettingsMenu {
    fn default() -> Self {
        Self {
            selected: 0,
            logout_asked: None,
            logout_caught: false,
            editing: None,
            show_theme_pair: false,
            platform: crate::platform::Platform::default(),
            drawn: None,
            scroll: 0,
            page: 0,
            reveal: false,
            selected_visible: true,
            seen: Vec::new(),
        }
    }
}

impl SettingsMenu {
    pub fn for_platform(paired: bool, platform: crate::platform::Platform) -> Self {
        Self {
            show_theme_pair: paired,
            platform,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub fn select(setting: Setting, show_theme_pair: bool) -> Self {
        Self::select_on(
            setting,
            show_theme_pair,
            crate::platform::Platform::Terminal,
        )
    }

    pub fn select_on(
        setting: Setting,
        show_theme_pair: bool,
        platform: crate::platform::Platform,
    ) -> Self {
        let selected = Setting::ALL.iter().position(|s| *s == setting).unwrap_or(0);
        Self {
            selected,
            show_theme_pair,
            platform,
            reveal: true,
            ..Self::default()
        }
    }

    pub fn shows(&self, setting: Setting) -> bool {
        setting.available_on(self.platform)
            && (self.show_theme_pair
                || !matches!(setting, Setting::ThemeDark | Setting::ThemeLight))
    }

    pub fn current(&self) -> Setting {
        let current = Setting::ALL[self.selected.min(Setting::ALL.len() - 1)];
        if self.shows(current) {
            current
        } else {
            Setting::Theme
        }
    }

    /// A key moves through the settings shown, round at the ends.
    pub fn go(&mut self, to: Move) {
        let mut shown: Vec<usize> = (0..Setting::ALL.len()).collect();
        shown.retain(|&index| self.shows(Setting::ALL[index]));
        let at = shown.iter().position(|&index| index == self.selected);
        let to = to.round_from(at.unwrap_or(0), self.page, shown.len());
        self.selected = shown.get(to).copied().unwrap_or(0);
        self.reveal = true;
        self.editing = None;
    }

    pub fn scroll_by(&mut self, delta: isize) {
        self.scroll = self.scroll.saturating_add_signed(delta);
        self.reveal = false;
        self.drawn = None;
    }

    /// It asks now before a logout; `request` asks the worker what goes with the question.
    pub fn logout_asks(&mut self, request: u64) {
        self.logout_asked = Some(request);
        self.logout_caught = false;
        if let Some(drawn) = &mut self.drawn {
            drawn.asked = None;
        }
    }
}

#[cfg(test)]
mod tests;
