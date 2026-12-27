//! User configuration (`~/.config/matrix-rat/config.toml`). Everything is optional.

#[cfg(not(target_family = "wasm"))]
use std::path::Path;

use anyhow::{Context, Result};

#[cfg(not(target_family = "wasm"))]
use crate::storage::FsStorage;
use crate::storage::{Key, Storage};
use crate::theme::DEFAULT_THEME;

/// The setting that removes the metadata of pictures: the one whose value counts as on where
/// it is not understood ([`Config::parse`]).
pub const REMOVE_PICTURE_METADATA: &str = "remove_picture_metadata";

/// Minimum browser font size in CSS pixels (`Setting::TextSize`).
pub const TEXT_SIZE_MIN: u8 = 10;
/// Maximum browser font size in CSS pixels (`Setting::TextSize`).
pub const TEXT_SIZE_MAX: u8 = 24;
/// Default browser font size in CSS pixels (`Setting::TextSize`).
pub const TEXT_SIZE_DEFAULT: u8 = 15;

fn parse_quick_reactions(item: &toml_edit::Item) -> Option<Vec<String>> {
    let arr = item.as_array()?;
    if arr.is_empty() || arr.len() > crate::emoji::MAX_QUICK_REACTIONS {
        return None;
    }
    let mut values = Vec::with_capacity(arr.len());
    let mut seen: Vec<&'static emojis::Emoji> = Vec::with_capacity(arr.len());
    for elem in arr.iter() {
        let entry = elem.as_str()?;
        let emoji = crate::emoji::resolve_quick_reaction(entry)?;
        let base = crate::emoji::apply_skin_tone(emoji, crate::emoji::SkinTone::Default);
        if seen.contains(&base) {
            return None;
        }
        seen.push(base);
        values.push(entry.to_owned());
    }
    Some(values)
}

#[derive(Clone)]
pub struct Config {
    /// Name of a built-in theme or of a file in `themes/` (without `.toml`).
    pub theme: String,
    /// Optional override for `theme` when the terminal is in dark mode.
    pub theme_dark: Option<String>,
    /// Optional override for `theme` when the terminal is in light mode.
    pub theme_light: Option<String>,
    /// Width of the room list in columns.
    pub sidebar_width: u16,
    /// The room list is put away (the "hide or show the room list" key).
    pub sidebar_hidden: bool,
    /// Capture the mouse. Turn off to use the terminal's own text selection.
    pub mouse: bool,
    /// `Esc` in the composer, with nothing left to cancel, closes the chat: no room is
    /// open then, and the room list has the focus. Off: `Esc` stops at the composer.
    pub esc_closes_chat: bool,
    /// While the room list is out of sight (put away, or the window is narrow and a
    /// chat is open): a line above the chat that leads back to the list and shows the
    /// rooms with new notifications. Off: the chat has that line too.
    pub rooms_bar: bool,
    /// Let others see when you are typing.
    pub typing_notices: bool,
    /// Let others see how far you have read. When off, the server still learns it
    /// (so unread counts clear on your other devices) but tells nobody.
    pub read_receipts: bool,
    /// No notifications for now (the "Do not disturb" switch).
    pub do_not_disturb: bool,
    /// The terminal's window title shows the unread count (`matrix-rat (3)`), and the
    /// title from before is put back on exit. Off: the title is not touched at all.
    pub window_title: bool,
    /// Show under messages who has read up to there.
    pub read_markers: bool,
    /// Pictures are sent without their metadata (the place, the camera, ...), and one it
    /// cannot be removed from is not sent ([`crate::picture_metadata`]). `serve` goes by it
    /// too.
    pub remove_picture_metadata: bool,
    /// Fetch about three months of every room's history in the background, so that
    /// search across all rooms finds it.
    pub search_history: bool,
    /// Notifications for new messages: "auto", "desktop", "terminal" or "off".
    pub notifications: crate::notify::NotifyMode,
    /// The program's icon in desktop notifications: "color", "outline" or "generic".
    pub notification_icon: crate::notify::AppIcon,
    /// Show the text of the message in notifications.
    pub notification_preview: bool,
    /// A shell command run when a desktop notification is clicked, to bring the
    /// terminal window to the front. Empty: the built-in ways (see `focus`).
    pub notification_click_command: String,
    /// Show the latest message under each room in the room list (two lines a room).
    pub room_previews: bool,
    /// Ask the homeserver for a preview of the first link of a message: "off",
    /// "unencrypted" (rooms without encryption only) or "all". The server fetches the
    /// link, so it learns what is linked.
    pub link_previews: LinkPreviews,
    /// The date beside the time on messages from an earlier day: "day-month" (the
    /// default: `16 Dec`, `16 Dec 2025` from twelve months back), "dd.mm.yy", "iso",
    /// "us" or "off" (the time only). Today's messages show the time only.
    pub date_style: crate::dates::DateStyle,
    /// User-selected skin tone applied live to quick reactions, recent emoji, and the grid.
    pub skin_tone: crate::emoji::SkinTone,
    /// Draw a message of one to five emoji and nothing else bigger than text, where the
    /// terminal can (kitty's text sizing), and in the browser.
    pub big_emoji: bool,
    /// Which pictures that move (GIFs, animated stickers) play in the chat, where the
    /// terminal can: "auto" (those on screen), "click" (those clicked) or "off".
    pub animated_images: AnimatedImages,
    /// Optional custom quick-reaction list (1..=7 valid Unicode emoji or `:shortcode:`
    /// entries). `None` uses [`crate::emoji::DEFAULT_QUICK_REACTIONS`].
    pub quick_reactions: Option<Vec<String>>,
    /// What Enter on a phone's own keyboard, and the key bar's `↵`, do in the browser's
    /// message box: "newline" (the default) or "send". The terminal app reads and ignores
    /// it.
    pub phone_enter: PhoneEnter,
    /// Font size in pixels in the browser (10 to 24, default 15). The terminal app reads
    /// and ignores it.
    pub text_size: u8,
    /// Whether voice message recording is offered in the browser (off by default, so the
    /// microphone is never requested unless wanted). The terminal app reads and ignores it.
    pub record_voice: bool,
    /// Whether this device gets notifications through Web Push while the browser app is
    /// closed (off by default; switched on with a tap, which asks the browser). The
    /// terminal app reads and ignores it.
    pub push_when_closed: bool,
    /// Where saved attachments go. Empty: the desktop's download folder.
    pub download_dir: String,
    /// What plays voice and audio messages: "auto" (the first of mpv, ffplay, pw-play,
    /// paplay and aplay on `PATH`), or a command line to which the file is added.
    pub audio_player: String,
    /// Voice and audio playback speed: "1x", "1.25x", "1.5x" or "2x".
    pub audio_speed: crate::audio::PlaybackSpeed,
    /// What records voice messages: "auto" (the first capture program whose sound
    /// server is there), or a command line that writes raw sound to its output.
    pub audio_recorder: String,
    /// What turns a voice or audio message into text, on this machine: "auto"
    /// (`whisper-cli` on `PATH`, with `transcribe_model`), or a command line to which
    /// the sound's file is added and which writes the text to its standard output.
    pub transcribe_command: String,
    /// The model file `whisper-cli` is given. Empty: transcribing is not offered
    /// with "auto".
    pub transcribe_model: String,
    /// What translates a message: a command line that reads the text on its standard
    /// input and writes the translation to its standard output. Empty: translating
    /// is not offered. Whether it works on this machine or asks a service is up to
    /// the command.
    pub translate_command: String,
    /// The language to translate into, handed to `translate_command` as it is.
    pub translate_language: String,
    /// Keep transcripts and translations across restarts, in a file that holds them
    /// in plain form. Off: they last as long as the app runs.
    pub keep_notes: bool,
    /// A command line of the user's own that summarises the unread messages of a room
    /// ("Catch up"): the text on its standard input, the summary on its standard
    /// output. Empty: there is none, and catching up is not offered.
    pub summary_command: String,
    /// How pictures are shown: "auto", "halfblocks" or "off".
    pub images: ImageMode,
    /// Where the local store passphrase is kept: "auto", "keyring" or "file".
    pub secret_store: crate::matrix::SecretStoreMode,
    /// Order-preserving raw `[keys]` and `preset` data parsed via `toml_edit` in `Config::parse`.
    pub raw_keys: Option<RawKeyConfig>,
    /// Settings of the file whose value was not understood. They keep their defaults
    /// (but [`REMOVE_PICTURE_METADATA`]); the rest of the file counts. Names only: they are
    /// our own setting names.
    pub ignored: Vec<String>,
}

/// Hand-written: the download folder is a path, the click command and the summary
/// command can hold one (or a key), and
/// theme names can be the names of the user's own files; for those only whether they
/// are set is shown.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Every setting is named here, so that a new one has to be placed: shown, or
        // only whether it is set, or not at all (`_`).
        let Self {
            theme: _,
            theme_dark,
            theme_light,
            sidebar_width,
            sidebar_hidden,
            mouse,
            esc_closes_chat,
            rooms_bar,
            typing_notices,
            read_receipts,
            do_not_disturb,
            window_title,
            read_markers,
            remove_picture_metadata,
            search_history,
            notifications,
            notification_icon,
            notification_preview,
            notification_click_command,
            room_previews,
            link_previews,
            date_style,
            skin_tone,
            big_emoji,
            animated_images,
            quick_reactions,
            phone_enter,
            text_size,
            record_voice,
            push_when_closed,
            download_dir,
            audio_player,
            audio_speed,
            audio_recorder,
            transcribe_command,
            transcribe_model,
            translate_command,
            translate_language: _,
            keep_notes,
            summary_command,
            images,
            secret_store,
            raw_keys,
            ignored,
        } = self;
        f.debug_struct("Config")
            .field("theme_dark", &theme_dark.is_some())
            .field("theme_light", &theme_light.is_some())
            .field("sidebar_width", sidebar_width)
            .field("sidebar_hidden", sidebar_hidden)
            .field("mouse", mouse)
            .field("esc_closes_chat", esc_closes_chat)
            .field("rooms_bar", rooms_bar)
            .field("typing_notices", typing_notices)
            .field("read_receipts", read_receipts)
            .field("do_not_disturb", do_not_disturb)
            .field("window_title", window_title)
            .field("read_markers", read_markers)
            .field("remove_picture_metadata", remove_picture_metadata)
            .field("search_history", search_history)
            .field("notifications", notifications)
            .field("notification_icon", notification_icon)
            .field("notification_preview", notification_preview)
            .field(
                "notification_click_command",
                &!notification_click_command.is_empty(),
            )
            .field("room_previews", room_previews)
            .field("link_previews", link_previews)
            .field("date_style", date_style)
            .field(
                "skin_tone_set",
                &(*skin_tone != crate::emoji::SkinTone::Default),
            )
            .field("big_emoji", big_emoji)
            .field("animated_images", animated_images)
            .field("quick_reactions_custom", &quick_reactions.is_some())
            .field("phone_enter", phone_enter)
            .field("text_size", text_size)
            .field("record_voice", record_voice)
            .field("push_when_closed", push_when_closed)
            .field("download_dir", &!download_dir.is_empty())
            .field("audio_player_auto", &crate::audio::is_auto(audio_player))
            .field("audio_speed", audio_speed)
            .field(
                "audio_recorder_auto",
                &crate::audio::is_auto(audio_recorder),
            )
            .field(
                "transcribe_command_auto",
                &crate::audio::is_auto(transcribe_command),
            )
            .field("transcribe_model", &!transcribe_model.is_empty())
            .field("translate_command", &!translate_command.is_empty())
            .field("keep_notes", keep_notes)
            .field("summary_command", &!summary_command.trim().is_empty())
            .field("images", images)
            .field("secret_store", secret_store)
            .field(
                "preset",
                &raw_keys
                    .as_ref()
                    .is_some_and(|raw| raw.top_preset.is_some()),
            )
            .field(
                "keys",
                &raw_keys.as_ref().is_some_and(|raw| {
                    raw.keys_preset.is_some()
                        || !raw.root_entries.is_empty()
                        || !raw.sections.is_empty()
                        || !raw.syntax_warnings.is_empty()
                }),
            )
            .field("ignored", ignored)
            .finish_non_exhaustive()
    }
}

/// One raw `[keys]` value before `keymap` interprets action and key names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawKeyValue {
    Str(String),
    List(Vec<Result<String, String>>),
    Invalid(String),
}

/// Preserved-order raw representation of `preset` and `[keys]` from `config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawKeyConfig {
    pub top_preset: Option<Result<String, String>>,
    pub keys_preset: Option<Result<String, String>>,
    pub root_entries: Vec<(String, RawKeyValue)>,
    pub sections: Vec<(String, Vec<(String, RawKeyValue)>)>,
    pub syntax_warnings: Vec<String>,
}

/// One key override edit to persist into `[keys]` inside `config.toml`.
pub struct KeyOverrideEdit<'a> {
    pub context: &'a str,
    pub default_context: &'a str,
    pub action: &'a str,
    /// `None` removes any override (falling back to the preset default).
    pub keys: Option<&'a [String]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageMode {
    /// Real graphics where the terminal supports them well, coloured blocks elsewhere.
    #[default]
    Auto,
    /// Always coloured blocks.
    Halfblocks,
    /// Only the file name.
    Off,
}

/// Which pictures that move play (the setting "Animated pictures").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnimatedImages {
    /// Those on screen.
    #[default]
    Auto,
    /// Those that were clicked.
    Click,
    /// None: they stand still.
    Off,
}

impl AnimatedImages {
    pub const ALL: [AnimatedImages; 3] = [Self::Auto, Self::Click, Self::Off];

    /// The value in the configuration file.
    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Click => "click",
            Self::Off => "off",
        }
    }

    /// What the settings menu shows.
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Click => "on click",
            Self::Off => "off",
        }
    }

    /// The next (or previous, going back) of the three, round.
    pub fn step(self, delta: isize) -> Self {
        let at = Self::ALL.iter().position(|mode| *mode == self).unwrap_or(0) as isize;
        Self::ALL[(at + delta).rem_euclid(Self::ALL.len() as isize) as usize]
    }
}

/// In which rooms the homeserver is asked to preview links.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LinkPreviews {
    /// Never.
    #[default]
    Off,
    /// In rooms that are not encrypted (or not known to be none).
    Unencrypted,
    /// Also in encrypted rooms: the homeserver then learns about links that were
    /// only meant for the people in the room.
    All,
}

impl LinkPreviews {
    pub const ALL: [LinkPreviews; 3] = [Self::Off, Self::Unencrypted, Self::All];

    /// The value in the configuration file.
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Unencrypted => "unencrypted",
            Self::All => "all",
        }
    }

    /// What the settings menu shows.
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Unencrypted => "unencrypted rooms",
            Self::All => "all rooms",
        }
    }

    /// The next (or previous, going back) of the three, round.
    pub fn step(self, delta: isize) -> Self {
        let at = Self::ALL.iter().position(|mode| *mode == self).unwrap_or(0) as isize;
        Self::ALL[(at + delta).rem_euclid(Self::ALL.len() as isize) as usize]
    }

    /// Whether a room may be asked about. A room whose encryption is not known yet
    /// counts as encrypted (the caller says so): a link is not given away by guessing.
    pub fn allows(self, encrypted: bool) -> bool {
        match self {
            Self::Off => false,
            Self::Unencrypted => !encrypted,
            Self::All => true,
        }
    }
}

/// What Enter on a phone's own keyboard, and the key bar's `↵`, do in the browser's
/// message box (the setting "Enter on phones"). A hardware keyboard's Enter always sends,
/// Shift-Enter always breaks the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PhoneEnter {
    /// A line break; only the Send button sends.
    #[default]
    Newline,
    /// Sends the message.
    Send,
}

impl PhoneEnter {
    pub const ALL: [PhoneEnter; 2] = [Self::Newline, Self::Send];

    /// The value in the configuration file.
    pub fn name(self) -> &'static str {
        match self {
            Self::Newline => "newline",
            Self::Send => "send",
        }
    }

    /// What the settings menu shows.
    pub fn label(self) -> &'static str {
        match self {
            Self::Newline => "new line",
            Self::Send => "send",
        }
    }

    /// The other of the two (either direction: there are two).
    pub fn step(self, delta: isize) -> Self {
        let at = Self::ALL.iter().position(|mode| *mode == self).unwrap_or(0) as isize;
        Self::ALL[(at + delta).rem_euclid(Self::ALL.len() as isize) as usize]
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: DEFAULT_THEME.to_owned(),
            theme_dark: None,
            theme_light: None,
            sidebar_width: 24,
            sidebar_hidden: false,
            mouse: true,
            esc_closes_chat: true,
            rooms_bar: true,
            typing_notices: true,
            read_receipts: true,
            do_not_disturb: false,
            window_title: true,
            read_markers: true,
            remove_picture_metadata: false,
            search_history: true,
            notifications: crate::notify::NotifyMode::Auto,
            notification_icon: crate::notify::AppIcon::Color,
            notification_preview: true,
            notification_click_command: String::new(),
            room_previews: true,
            link_previews: LinkPreviews::Off,
            date_style: crate::dates::DateStyle::DayMonth,
            skin_tone: crate::emoji::SkinTone::Default,
            big_emoji: true,
            animated_images: AnimatedImages::Auto,
            quick_reactions: None,
            phone_enter: PhoneEnter::Newline,
            text_size: TEXT_SIZE_DEFAULT,
            record_voice: false,
            push_when_closed: false,
            download_dir: String::new(),
            audio_player: "auto".to_owned(),
            audio_speed: crate::audio::PlaybackSpeed::X1,
            audio_recorder: "auto".to_owned(),
            transcribe_command: "auto".to_owned(),
            transcribe_model: String::new(),
            translate_command: String::new(),
            translate_language: crate::notes::DEFAULT_LANGUAGE.to_owned(),
            keep_notes: crate::notes::KEEP_BY_DEFAULT,
            summary_command: String::new(),
            images: ImageMode::Auto,
            secret_store: crate::matrix::SecretStoreMode::File,
            raw_keys: None,
            ignored: Vec::new(),
        }
    }
}

impl Config {
    /// A missing file gives the defaults; a file that is not TOML at all is an error the
    /// user should see. One setting with a value we do not understand is not: see `parse`.
    #[cfg(not(target_family = "wasm"))]
    pub fn load(path: &Path) -> Result<Config> {
        Self::load_from(&FsStorage::default().with_config(path))
    }

    /// As [`Self::load`], from where `storage` keeps the configuration.
    pub fn load_from(storage: &dyn Storage) -> Result<Config> {
        if !storage.exists(&Key::Config) {
            return Ok(Config::default());
        }
        let source = crate::storage::read_found(storage, &Key::Config)?;
        Self::parse(&source)
            .with_context(|| format!("invalid config {}", storage.describe(&Key::Config)))
    }

    /// Parses TOML text into `Config`, keeping declaration order inside `[keys]`.
    ///
    /// A setting whose value is not understood (`mouse = "yes"`, `images = "sixel"`) does
    /// not take the rest of the file with it: it keeps its default and its name is
    /// listed in `ignored`, for the app to say so. Only [`REMOVE_PICTURE_METADATA`] counts
    /// as on then: whoever wrote it wanted it, and a photo that goes out with its place for
    /// a slip of the pen cannot be taken back.
    pub fn parse(source: &str) -> Result<Config> {
        let document: toml_edit::DocumentMut = source.parse()?;
        let mut config = Config::default();
        let mut ignored = Vec::new();
        for (name, item) in document.as_table().iter() {
            let valid = match name {
                "theme" => item.as_str().map(|s| config.theme = s.to_owned()).is_some(),
                "theme_dark" => item
                    .as_str()
                    .map(|s| config.theme_dark = Some(s.to_owned()))
                    .is_some(),
                "theme_light" => item
                    .as_str()
                    .map(|s| config.theme_light = Some(s.to_owned()))
                    .is_some(),
                "sidebar_width" => item
                    .as_integer()
                    .and_then(|v| u16::try_from(v).ok())
                    .map(|v| config.sidebar_width = v)
                    .is_some(),
                "sidebar_hidden" => item.as_bool().map(|v| config.sidebar_hidden = v).is_some(),
                "mouse" => item.as_bool().map(|v| config.mouse = v).is_some(),
                "esc_closes_chat" => item.as_bool().map(|v| config.esc_closes_chat = v).is_some(),
                "rooms_bar" => item.as_bool().map(|v| config.rooms_bar = v).is_some(),
                "typing_notices" => item.as_bool().map(|v| config.typing_notices = v).is_some(),
                "read_receipts" => item.as_bool().map(|v| config.read_receipts = v).is_some(),
                "do_not_disturb" => item.as_bool().map(|v| config.do_not_disturb = v).is_some(),
                "window_title" => item.as_bool().map(|v| config.window_title = v).is_some(),
                "read_markers" => item.as_bool().map(|v| config.read_markers = v).is_some(),
                REMOVE_PICTURE_METADATA => item
                    .as_bool()
                    .map(|v| config.remove_picture_metadata = v)
                    .is_some(),
                "search_history" => item.as_bool().map(|v| config.search_history = v).is_some(),
                "notifications" => parse_named(
                    item,
                    &crate::notify::NotifyMode::ALL,
                    crate::notify::NotifyMode::name,
                )
                .map(|v| config.notifications = v)
                .is_some(),
                "notification_icon" => item
                    .as_str()
                    .and_then(|s| match s {
                        "color" => Some(crate::notify::AppIcon::Color),
                        "outline" => Some(crate::notify::AppIcon::Outline),
                        "generic" => Some(crate::notify::AppIcon::Generic),
                        _ => None,
                    })
                    .map(|v| config.notification_icon = v)
                    .is_some(),
                "notification_preview" => item
                    .as_bool()
                    .map(|v| config.notification_preview = v)
                    .is_some(),
                "notification_click_command" => item
                    .as_str()
                    .map(|s| config.notification_click_command = s.to_owned())
                    .is_some(),
                "room_previews" => item.as_bool().map(|v| config.room_previews = v).is_some(),
                "link_previews" => parse_named(item, &LinkPreviews::ALL, LinkPreviews::name)
                    .map(|v| config.link_previews = v)
                    .is_some(),
                "date_style" => parse_named(
                    item,
                    &crate::dates::DateStyle::ALL,
                    crate::dates::DateStyle::name,
                )
                .map(|v| config.date_style = v)
                .is_some(),
                "skin_tone" => parse_named(
                    item,
                    &crate::emoji::SkinTone::ALL,
                    crate::emoji::SkinTone::name,
                )
                .map(|v| config.skin_tone = v)
                .is_some(),
                "big_emoji" => item.as_bool().map(|v| config.big_emoji = v).is_some(),
                "animated_images" => parse_named(item, &AnimatedImages::ALL, AnimatedImages::name)
                    .map(|v| config.animated_images = v)
                    .is_some(),
                "quick_reactions" => parse_quick_reactions(item)
                    .map(|v| config.quick_reactions = Some(v))
                    .is_some(),
                "phone_enter" => parse_named(item, &PhoneEnter::ALL, PhoneEnter::name)
                    .map(|v| config.phone_enter = v)
                    .is_some(),
                "text_size" => item
                    .as_integer()
                    .and_then(|v| u8::try_from(v).ok())
                    .filter(|v| (TEXT_SIZE_MIN..=TEXT_SIZE_MAX).contains(v))
                    .map(|v| config.text_size = v)
                    .is_some(),
                "record_voice" => item.as_bool().map(|v| config.record_voice = v).is_some(),
                "push_when_closed" => item
                    .as_bool()
                    .map(|v| config.push_when_closed = v)
                    .is_some(),
                "download_dir" => item
                    .as_str()
                    .map(|s| config.download_dir = s.to_owned())
                    .is_some(),
                "audio_player" => item
                    .as_str()
                    .map(|s| config.audio_player = s.to_owned())
                    .is_some(),
                "audio_speed" => parse_audio_speed(item)
                    .map(|v| config.audio_speed = v)
                    .is_some(),
                "audio_recorder" => item
                    .as_str()
                    .map(|s| config.audio_recorder = s.to_owned())
                    .is_some(),
                "transcribe_command" => item
                    .as_str()
                    .map(|s| config.transcribe_command = s.to_owned())
                    .is_some(),
                "transcribe_model" => item
                    .as_str()
                    .map(|s| config.transcribe_model = s.to_owned())
                    .is_some(),
                "translate_command" => item
                    .as_str()
                    .map(|s| config.translate_command = s.to_owned())
                    .is_some(),
                "translate_language" => item
                    .as_str()
                    .map(|s| config.translate_language = s.to_owned())
                    .is_some(),
                "keep_notes" => item.as_bool().map(|v| config.keep_notes = v).is_some(),
                "summary_command" => item
                    .as_str()
                    .map(|s| config.summary_command = s.to_owned())
                    .is_some(),
                "images" => item
                    .as_str()
                    .and_then(|s| match s {
                        "auto" => Some(ImageMode::Auto),
                        "halfblocks" => Some(ImageMode::Halfblocks),
                        "off" => Some(ImageMode::Off),
                        _ => None,
                    })
                    .map(|v| config.images = v)
                    .is_some(),
                "secret_store" => item
                    .as_str()
                    .and_then(|s| match s {
                        "auto" => Some(crate::matrix::SecretStoreMode::Auto),
                        "keyring" => Some(crate::matrix::SecretStoreMode::Keyring),
                        "file" => Some(crate::matrix::SecretStoreMode::File),
                        _ => None,
                    })
                    .map(|v| config.secret_store = v)
                    .is_some(),
                // `preset`, `[keys]`, and unknown future keys are handled separately or ignored.
                _ => true,
            };
            if !valid {
                ignored.push(name.to_owned());
            }
        }
        ignored.sort();
        config.raw_keys = Some(extract_raw_keys(&document));
        if ignored.iter().any(|name| name == REMOVE_PICTURE_METADATA) {
            config.remove_picture_metadata = true;
        }
        config.ignored = ignored;
        Ok(config)
    }

    /// What to tell the user about `ignored`, if anything.
    pub fn ignored_notice(&self) -> Option<String> {
        let on = self
            .ignored
            .iter()
            .any(|name| name == REMOVE_PICTURE_METADATA);
        match self.ignored.as_slice() {
            [] => None,
            [one] => Some(format!(
                "Config: the value of `{one}` is not understood; {}",
                if on {
                    "it counts as on"
                } else {
                    "its default is used"
                }
            )),
            many => {
                let names: Vec<String> = many.iter().map(|name| format!("`{name}`")).collect();
                let but = if on {
                    format!(", but `{REMOVE_PICTURE_METADATA}` counts as on")
                } else {
                    String::new()
                };
                Some(format!(
                    "Config: the values of {} are not understood; their defaults are used{but}",
                    names.join(", ")
                ))
            }
        }
    }

    /// Returns order-preserved raw key configuration parsed via `toml_edit`.
    pub fn raw_key_config(&self) -> RawKeyConfig {
        self.raw_keys.clone().unwrap_or_default()
    }
}

fn parse_named<T: Copy>(
    item: &toml_edit::Item,
    all: &[T],
    name: fn(T) -> &'static str,
) -> Option<T> {
    let raw = item.as_str()?;
    all.iter().copied().find(|&value| name(value) == raw)
}

fn parse_audio_speed(item: &toml_edit::Item) -> Option<crate::audio::PlaybackSpeed> {
    use crate::audio::PlaybackSpeed;
    if let Some(s) = item.as_str() {
        return PlaybackSpeed::parse(s);
    }
    if let Some(v) = item.as_integer() {
        return match v {
            1 => Some(PlaybackSpeed::X1),
            2 => Some(PlaybackSpeed::X2),
            _ => None,
        };
    }
    if let Some(v) = item.as_float() {
        if v == 1.0 {
            return Some(PlaybackSpeed::X1);
        }
        if v == 1.25 {
            return Some(PlaybackSpeed::X1_25);
        }
        if v == 1.5 {
            return Some(PlaybackSpeed::X1_5);
        }
        if v == 2.0 {
            return Some(PlaybackSpeed::X2);
        }
    }
    None
}

pub(crate) fn edit_value_type(v: &toml_edit::Value) -> &'static str {
    match v {
        toml_edit::Value::String(_) => "string",
        toml_edit::Value::Integer(_) => "integer",
        toml_edit::Value::Float(_) => "float",
        toml_edit::Value::Boolean(_) => "boolean",
        toml_edit::Value::Datetime(_) => "datetime",
        toml_edit::Value::Array(_) => "array",
        toml_edit::Value::InlineTable(_) => "inline table",
    }
}

pub(crate) fn edit_item_type(item: &toml_edit::Item) -> &'static str {
    match item {
        toml_edit::Item::None => "none",
        toml_edit::Item::Value(v) => edit_value_type(v),
        toml_edit::Item::Table(_) | toml_edit::Item::ArrayOfTables(_) => "table",
    }
}

fn parse_edit_key_value(item: &toml_edit::Item) -> RawKeyValue {
    #[expect(clippy::wildcard_enum_match_arm, reason = "foreign toml_edit::Item")]
    match item {
        toml_edit::Item::Value(toml_edit::Value::String(s)) => RawKeyValue::Str(s.value().clone()),
        toml_edit::Item::Value(toml_edit::Value::Array(arr)) => {
            let items = arr
                .iter()
                .map(|elem| {
                    if let toml_edit::Value::String(s) = elem {
                        Ok(s.value().clone())
                    } else {
                        Err(format!("expected key string, got {elem}"))
                    }
                })
                .collect();
            RawKeyValue::List(items)
        }
        other => RawKeyValue::Invalid(format!(
            "expected key string or list of strings, got {}",
            edit_item_type(other)
        )),
    }
}

fn extract_raw_keys(doc: &toml_edit::DocumentMut) -> RawKeyConfig {
    let mut raw = RawKeyConfig::default();
    if let Some(item) = doc.get("preset") {
        raw.top_preset = Some(match item.as_str() {
            Some(s) => Ok(s.to_owned()),
            None => Err(format!(
                "preset: expected string, got {}",
                edit_item_type(item)
            )),
        });
    }
    let Some(keys_item) = doc.get("keys") else {
        return raw;
    };
    let Some(keys_table) = keys_item.as_table_like() else {
        raw.syntax_warnings.push(format!(
            "[keys]: expected table, got {}",
            edit_item_type(keys_item)
        ));
        return raw;
    };
    for (key, item) in keys_table.iter() {
        if key == "preset" {
            raw.keys_preset = Some(match item.as_str() {
                Some(s) => Ok(s.to_owned()),
                None => Err(format!(
                    "[keys].preset: expected string, got {}",
                    edit_item_type(item)
                )),
            });
            continue;
        }
        if let Some(sub) = item.as_table_like() {
            let mut entries = Vec::new();
            for (action, val_item) in sub.iter() {
                entries.push((action.to_owned(), parse_edit_key_value(val_item)));
            }
            raw.sections.push((key.to_owned(), entries));
        } else {
            raw.root_entries
                .push((key.to_owned(), parse_edit_key_value(item)));
        }
    }
    raw
}

/// Reads the configuration as a document (none yet: an empty one), changes it with
/// `edit` and writes it back in one step. `toml_edit` keeps what is not changed as
/// the user wrote it, comments included; a file that is not TOML is left alone.
fn edit_document(
    storage: &dyn Storage,
    edit: impl FnOnce(&mut toml_edit::DocumentMut),
) -> Result<()> {
    let source = crate::storage::read_text(storage, &Key::Config)?.unwrap_or_default();
    let mut document: toml_edit::DocumentMut = source
        .parse()
        .with_context(|| format!("invalid config {}", storage.describe(&Key::Config)))?;
    edit(&mut document);
    storage.write(&Key::Config, document.to_string().as_bytes())
}

fn set_value_preserving_decor(
    table: &mut dyn toml_edit::TableLike,
    key: &str,
    mut value: toml_edit::Value,
) {
    if let Some(old) = table.get(key).and_then(|item| item.as_value()) {
        *value.decor_mut() = old.decor().clone();
    }
    if let Some(slot) = table.get_mut(key) {
        *slot = toml_edit::Item::Value(value);
    } else {
        table.insert(key, toml_edit::Item::Value(value));
    }
}

fn encode_key_list(keys: &[String]) -> toml_edit::Value {
    match keys {
        [single] => toml_edit::Value::from(single.as_str()),
        many => {
            let mut array = toml_edit::Array::new();
            for k in many {
                array.push(k.as_str());
            }
            toml_edit::Value::Array(array)
        }
    }
}

impl Config {
    /// What becomes of the metadata of pictures that are sent (`remove_picture_metadata`).
    #[cfg(not(target_family = "wasm"))]
    pub fn picture_metadata(&self) -> crate::picture_metadata::Metadata {
        crate::picture_metadata::Metadata::from_setting(self.remove_picture_metadata)
    }

    /// Effective theme name for `scheme`: prefers the mode-specific slot (`theme_dark` /
    /// `theme_light`) when set and non-empty, otherwise falls back to `theme`.
    #[cfg(test)]
    pub fn theme_for(&self, scheme: crate::theme::ColorScheme) -> &str {
        let slot = match scheme {
            crate::theme::ColorScheme::Dark => self.theme_dark.as_deref(),
            crate::theme::ColorScheme::Light => self.theme_light.as_deref(),
        };
        slot.map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.theme)
    }

    /// Normalized `(theme_dark, theme_light)` slots, treating blank strings as unset.
    pub fn paired_themes(&self) -> (Option<String>, Option<String>) {
        let norm = |s: &Option<String>| {
            s.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        (norm(&self.theme_dark), norm(&self.theme_light))
    }
}

/// Changes one setting in the configuration file, keeping everything else in it
/// (comments included) as it is. The file is replaced in one step.
pub fn save_setting(
    storage: &dyn Storage,
    key: &str,
    value: impl Into<toml_edit::Value>,
) -> Result<()> {
    let value = value.into();
    edit_document(storage, |document| {
        set_value_preserving_decor(document.as_table_mut(), key, value);
    })
}

/// Removes one top-level setting from the configuration file if the file exists, keeping
/// everything else (comments included) intact.
pub fn remove_setting(storage: &dyn Storage, key: &str) -> Result<()> {
    if !storage.exists(&Key::Config) {
        return Ok(());
    }
    edit_document(storage, |document| {
        document.as_table_mut().remove(key);
    })
}

/// Persists key-binding changes (`preset` and/or `[keys]` action overrides) into `config.toml`
/// via `toml_edit`, leaving unrelated keys and comments untouched.
pub fn save_key_changes(
    storage: &dyn Storage,
    preset: Option<&str>,
    clear_all_keys: bool,
    changes: &[KeyOverrideEdit<'_>],
) -> Result<()> {
    edit_document(storage, |document| {
        if clear_all_keys {
            document.remove("keys");
            document.remove("preset");
        }
        if let Some(preset_name) = preset {
            if let Some(keys_tbl) = document.get_mut("keys").and_then(|i| i.as_table_like_mut())
                && keys_tbl.contains_key("preset")
            {
                set_value_preserving_decor(keys_tbl, "preset", toml_edit::Value::from(preset_name));
            } else if preset_name == "default" && !document.contains_key("preset") {
                // Keep untouched default configs clean when switching back to default.
            } else {
                set_value_preserving_decor(
                    document.as_table_mut(),
                    "preset",
                    toml_edit::Value::from(preset_name),
                );
            }
        }
        for change in changes {
            match change.keys {
                None => {
                    if let Some(keys_tbl) =
                        document.get_mut("keys").and_then(|i| i.as_table_like_mut())
                    {
                        if let Some(ctx_tbl) = keys_tbl
                            .get_mut(change.context)
                            .and_then(|i| i.as_table_like_mut())
                        {
                            ctx_tbl.remove(change.action);
                            if ctx_tbl.is_empty() {
                                keys_tbl.remove(change.context);
                            }
                        }
                        if change.context == change.default_context {
                            keys_tbl.remove(change.action);
                        }
                    }
                    let remove_keys = document
                        .get("keys")
                        .and_then(|i| i.as_table_like())
                        .is_some_and(|t| t.is_empty());
                    if remove_keys {
                        document.remove("keys");
                    }
                }
                Some(keys) => {
                    let encoded = encode_key_list(keys);
                    let in_root = change.context == change.default_context
                        && document
                            .get("keys")
                            .and_then(|i| i.as_table_like())
                            .is_some_and(|t| {
                                t.contains_key(change.action)
                                    && !t
                                        .get(change.context)
                                        .and_then(|c| c.as_table_like())
                                        .is_some_and(|c| c.contains_key(change.action))
                            });
                    if in_root {
                        if let Some(keys_tbl) =
                            document.get_mut("keys").and_then(|i| i.as_table_like_mut())
                        {
                            set_value_preserving_decor(keys_tbl, change.action, encoded);
                        }
                    } else {
                        if !document.get("keys").is_some_and(|i| i.is_table_like()) {
                            let mut tbl = toml_edit::Table::new();
                            tbl.set_implicit(true);
                            document.insert("keys", toml_edit::Item::Table(tbl));
                        }
                        if let Some(keys_tbl) =
                            document.get_mut("keys").and_then(|i| i.as_table_like_mut())
                        {
                            if !keys_tbl
                                .get(change.context)
                                .is_some_and(|i| i.is_table_like())
                            {
                                keys_tbl.insert(
                                    change.context,
                                    toml_edit::Item::Table(toml_edit::Table::new()),
                                );
                            }
                            if let Some(ctx_tbl) = keys_tbl
                                .get_mut(change.context)
                                .and_then(|i| i.as_table_like_mut())
                            {
                                set_value_preserving_decor(ctx_tbl, change.action, encoded);
                            }
                        }
                    }
                }
            }
        }
    })
}

/// A file in which every setting has another value than its default.
#[cfg(test)]
pub(crate) const EVERY_SETTING_CHANGED: &str = r#"
theme = "nord"
theme_dark = "dracula"
theme_light = "rat-light"
sidebar_width = 32
sidebar_hidden = true
mouse = false
esc_closes_chat = false
rooms_bar = false
typing_notices = false
read_receipts = false
do_not_disturb = true
window_title = false
read_markers = false
remove_picture_metadata = true
search_history = false
notifications = "desktop"
notification_icon = "outline"
notification_preview = false
notification_click_command = "raise-win"
room_previews = false
link_previews = "all"
date_style = "iso"
skin_tone = "medium-dark"
big_emoji = false
animated_images = "click"
quick_reactions = ["👍", ":fire:"]
phone_enter = "send"
text_size = 18
record_voice = true
push_when_closed = true
download_dir = "/tmp/dl"
audio_player = "mpv"
audio_speed = "1.25x"
audio_recorder = "pw-record"
transcribe_command = "whisper"
transcribe_model = "base.bin"
translate_command = "trans"
translate_language = "de"
keep_notes = true
summary_command = "sum"
images = "halfblocks"
secret_store = "keyring"
preset = "vim"
[keys.global]
help = "f8"
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture_metadata::Metadata;

    /// The configuration in the file at `path`, as the app keeps it.
    fn at(path: &Path) -> FsStorage {
        FsStorage::default().with_config(path)
    }

    #[test]
    fn one_bad_value_does_not_take_the_rest_of_the_file_with_it() {
        let config = Config::parse(
            "mouse = \"yes\"\n\
             read_markers = false\n\
             images = \"sixel\"\n\
             sidebar_width = 31\n\
             [keys]\n\
             quit = \"ctrl-x\"\n",
        )
        .unwrap();
        // The two that are wrong keep their defaults and are named, by the alphabet.
        assert_eq!(config.ignored, ["images", "mouse"]);
        assert_eq!(config.mouse, Config::default().mouse);
        assert_eq!(config.images, ImageMode::Auto);
        // Everything else counts, the key bindings too.
        assert!(!config.read_markers);
        assert_eq!(config.sidebar_width, 31);
        assert!(
            config
                .raw_keys
                .is_some_and(|raw| !raw.root_entries.is_empty())
        );
        let notice = Config::parse("mouse = 3")
            .unwrap()
            .ignored_notice()
            .unwrap();
        assert!(
            notice.contains("`mouse`") && !notice.contains('3'),
            "{notice}"
        );
    }

    #[test]
    fn a_good_file_ignores_nothing_and_a_file_that_is_not_toml_is_still_an_error() {
        let config = Config::parse("mouse = false\nnot_a_setting = 1\n").unwrap();
        assert!(config.ignored.is_empty() && config.ignored_notice().is_none());
        assert!(!config.mouse);
        assert!(Config::parse("mouse = = false").is_err());
    }

    #[test]
    fn debug_output_names_no_folder_no_command_and_no_theme() {
        let config = Config::parse(
            "theme = \"alice-theme\"\n\
             theme_dark = \"alice-dark\"\n\
             theme_light = \"alice-light\"\n\
             download_dir = \"/home/alice/secret-downloads\"\n\
             notification_click_command = \"raise-window --title alice\"\n\
             audio_player = \"/home/alice/bin/play-quietly\"\n\
             audio_recorder = \"/home/alice/bin/record-softly --device alice\"\n\
             transcribe_command = \"/home/alice/bin/hear-it\"\n\
             transcribe_model = \"/home/alice/models/ggml-base.bin\"\n\
             translate_command = \"trans-tool --key=sesame\"\n\
             translate_language = \"Klingon\"\n",
        )
        .unwrap();
        let shown = format!("{config:?}");
        for private in [
            "alice",
            "/home",
            "raise-window",
            "play-quietly",
            "record-softly",
            "hear-it",
            "ggml",
            "sesame",
            "trans-tool",
            "Klingon",
        ] {
            assert!(!shown.contains(private), "{private} in {shown}");
        }
        // Whether they are set still shows.
        assert!(shown.contains("download_dir: true"), "{shown}");
        assert!(shown.contains("audio_recorder_auto: false"), "{shown}");
        assert_eq!(
            config.audio_recorder,
            "/home/alice/bin/record-softly --device alice"
        );
    }

    #[test]
    fn partial_config_keeps_defaults() {
        let config = Config::parse("theme = \"terminal\"").unwrap();
        assert_eq!(config.theme, "terminal");
        assert_eq!(config.audio_player, "auto");
        assert_eq!(config.audio_recorder, "auto");
        // Transcribing looks for whisper-cli but has no model; translating has no
        // command; notes are in no file.
        assert_eq!(config.transcribe_command, "auto");
        assert_eq!(config.transcribe_model, "");
        assert_eq!(config.translate_command, "");
        assert_eq!(config.translate_language, "en");
        assert!(!config.keep_notes);
        assert_eq!(config.sidebar_width, 24);
        assert!(config.mouse);
        assert!(config.read_receipts);
        assert!(config.read_markers);
        let config = Config::parse("read_markers = false").unwrap();
        assert!(!config.read_markers);
        // On unless switched off (the user's choice for 1.1).
        assert!(config.search_history);
        let config = Config::parse("search_history = false").unwrap();
        assert!(!config.search_history);
        let bad_search = Config::parse("search_history = \"3 months\"").unwrap();
        assert!(bad_search.search_history);
        assert_eq!(bad_search.ignored, ["search_history"]);
        assert!(config.esc_closes_chat);
        let config = Config::parse("esc_closes_chat = false").unwrap();
        assert!(!config.esc_closes_chat);
        assert!(config.read_receipts);
        assert!(config.window_title);
        let config = Config::parse("window_title = false").unwrap();
        assert!(!config.window_title);
        assert!(config.esc_closes_chat);
        assert!(config.rooms_bar);
        let config = Config::parse("rooms_bar = false").unwrap();
        assert!(!config.rooms_bar);
        assert!(config.window_title);
        assert_eq!(config.images, ImageMode::Auto);
    }

    #[test]
    fn saving_a_setting_keeps_the_rest_of_the_file() {
        let dir = std::env::temp_dir().join(format!("matrix-rat-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("nested").join("config.toml");
        // No file yet: one is created.
        save_setting(&at(&path), "mouse", false).unwrap();
        assert!(!Config::load(&path).unwrap().mouse);
        std::fs::write(
            &path,
            "# my colours\ntheme = \"terminal\" # follows kitty\nmouse = false\n",
        )
        .unwrap();
        save_setting(&at(&path), "sidebar_width", 30).unwrap();
        save_setting(&at(&path), "theme", "gruvbox-dark").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# my colours"), "{text}");
        assert!(text.contains("# follows kitty"), "{text}");
        let config = Config::load(&path).unwrap();
        assert_eq!(config.theme, "gruvbox-dark");
        assert_eq!(config.sidebar_width, 30);
        assert!(!config.mouse);
        // A broken file is left alone.
        std::fs::write(&path, "theme = [").unwrap();
        assert!(save_setting(&at(&path), "mouse", true).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "theme = [");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn key_config_preserves_order_and_comments_on_save() {
        let dir = std::env::temp_dir().join(format!("matrix-rat-keyconfig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("config.toml");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            &path,
            "# top comment\ntheme = \"nord\"\n\n[keys.global]\n# settings override\nsettings = \"f5\" # keep comment\nhelp = \"f6\"\n\n[keys.timeline]\n# last one wins check\nzebra_first = \"a\"\nalpha_second = \"a\"\n",
        )
        .unwrap();

        let loaded = Config::load(&path).unwrap();
        let raw = loaded.raw_key_config();
        assert_eq!(raw.sections.len(), 2);
        assert_eq!(raw.sections[1].0, "timeline");
        // TOML declaration order (zebra_first before alpha_second), not alphabetical!
        assert_eq!(raw.sections[1].1[0].0, "zebra_first");
        assert_eq!(raw.sections[1].1[1].0, "alpha_second");

        // Update settings override and add a multi-key reply override; reset help.
        save_key_changes(
            &at(&path),
            Some("vim"),
            false,
            &[
                KeyOverrideEdit {
                    context: "global",
                    default_context: "global",
                    action: "settings",
                    keys: Some(&["f9".to_owned()]),
                },
                KeyOverrideEdit {
                    context: "global",
                    default_context: "global",
                    action: "help",
                    keys: None,
                },
                KeyOverrideEdit {
                    context: "timeline",
                    default_context: "timeline",
                    action: "reply",
                    keys: Some(&["enter".to_owned(), "R".to_owned()]),
                },
            ],
        )
        .unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# top comment"), "{text}");
        assert!(text.contains("# keep comment"), "{text}");
        assert!(text.contains("settings = \"f9\" # keep comment"), "{text}");
        assert!(text.contains("preset = \"vim\""), "{text}");
        assert!(!text.contains("help = \"f6\""), "{text}");
        assert!(text.contains("reply = [\"enter\", \"R\"]"), "{text}");

        // Reset all removes preset and [keys] while preserving unrelated config and comments.
        save_key_changes(&at(&path), None, true, &[]).unwrap();
        let reset = std::fs::read_to_string(&path).unwrap();
        assert!(reset.contains("# top comment"), "{reset}");
        assert!(reset.contains("theme = \"nord\""), "{reset}");
        assert!(!reset.contains("[keys"), "{reset}");
        assert!(!reset.contains("preset"), "{reset}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn image_modes() {
        for (text, mode) in [
            ("auto", ImageMode::Auto),
            ("halfblocks", ImageMode::Halfblocks),
            ("off", ImageMode::Off),
        ] {
            let config = Config::parse(&format!("images = \"{text}\"")).unwrap();
            assert_eq!(config.images, mode);
            assert!(config.ignored.is_empty());
        }
        let bad = Config::parse("images = \"sixel\"").unwrap();
        assert_eq!(bad.images, ImageMode::Auto);
        assert_eq!(bad.ignored, ["images"]);
    }

    #[test]
    fn phone_enter_is_a_new_line_unless_asked_for() {
        assert_eq!(Config::default().phone_enter, PhoneEnter::Newline);
        for mode in PhoneEnter::ALL {
            let config = Config::parse(&format!("phone_enter = \"{}\"", mode.name())).unwrap();
            assert_eq!(config.phone_enter, mode);
            assert!(config.ignored.is_empty());
            assert_eq!(mode.step(1).step(1), mode);
            assert_ne!(mode.step(-1), mode);
        }
        let bad = Config::parse("phone_enter = \"yes\"").unwrap();
        assert_eq!(bad.phone_enter, PhoneEnter::Newline);
        assert_eq!(bad.ignored, ["phone_enter"]);
        // A value that is not understood keeps the default and is named.
        let config = Config::parse("phone_enter = \"maybe\"\nmouse = false").unwrap();
        assert_eq!(config.phone_enter, PhoneEnter::Newline);
        assert_eq!(config.ignored, vec!["phone_enter".to_owned()]);
        assert!(!config.mouse);
        // Debug names the enum, nothing else of the file.
        assert!(format!("{:?}", Config::default()).contains("phone_enter: Newline"));
    }

    #[test]
    fn push_when_closed_is_off_unless_switched_on_and_a_wrong_value_is_named() {
        assert!(!Config::default().push_when_closed);
        assert!(
            Config::parse("push_when_closed = true")
                .unwrap()
                .push_when_closed
        );
        let config = Config::parse("push_when_closed = \"yes\"\nmouse = false").unwrap();
        assert!(!config.push_when_closed);
        assert_eq!(config.ignored, vec!["push_when_closed".to_owned()]);
        assert!(!config.mouse);
        assert!(format!("{:?}", Config::default()).contains("push_when_closed: false"));
    }

    #[test]
    fn text_size_defaults_validates_and_ignores_out_of_range() {
        assert_eq!(Config::default().text_size, TEXT_SIZE_DEFAULT);
        assert_eq!(TEXT_SIZE_DEFAULT, 15);
        for px in TEXT_SIZE_MIN..=TEXT_SIZE_MAX {
            let config = Config::parse(&format!("text_size = {px}")).unwrap();
            assert_eq!(config.text_size, px);
            assert!(config.ignored.is_empty(), "{:?}", config.ignored);
        }
        for bad in [
            "text_size = 9",
            "text_size = 25",
            "text_size = -1",
            "text_size = \"15\"",
            "text_size = true",
        ] {
            let config = Config::parse(&format!("{bad}\nmouse = false")).unwrap();
            assert_eq!(config.text_size, TEXT_SIZE_DEFAULT, "{bad}");
            assert_eq!(config.ignored, vec!["text_size".to_owned()], "{bad}");
            assert!(!config.mouse, "{bad}");
        }
        assert!(format!("{:?}", Config::default()).contains("text_size: 15"));
    }

    #[test]
    fn link_previews_are_off_unless_asked_for() {
        assert_eq!(Config::default().link_previews, LinkPreviews::Off);
        assert_eq!(
            Config::parse("theme = \"x\"").unwrap().link_previews,
            LinkPreviews::Off
        );
        for mode in LinkPreviews::ALL {
            let config = Config::parse(&format!("link_previews = \"{}\"", mode.name())).unwrap();
            assert_eq!(config.link_previews, mode);
            assert!(config.ignored.is_empty());
        }
        for bad in ["link_previews = \"yes\"", "link_previews = true"] {
            let cfg = Config::parse(bad).unwrap();
            assert_eq!(cfg.link_previews, LinkPreviews::Off, "{bad}");
            assert_eq!(cfg.ignored, ["link_previews"], "{bad}");
        }
    }

    #[test]
    fn the_date_style_is_day_and_month_unless_asked_for_and_a_wrong_one_is_named() {
        use crate::dates::DateStyle;
        assert_eq!(Config::default().date_style, DateStyle::DayMonth);
        assert_eq!(
            Config::parse("mouse = false").unwrap().date_style,
            DateStyle::DayMonth
        );
        for style in DateStyle::ALL {
            let config = Config::parse(&format!("date_style = \"{}\"", style.name())).unwrap();
            assert_eq!(config.date_style, style);
            assert!(config.ignored.is_empty(), "{:?}", config.ignored);
        }
        // Not guessed at: a value that is not one of the names keeps the default.
        for bad in [
            "date_style = \"de_DE\"",
            "date_style = \"16 Dec\"",
            "date_style = true",
        ] {
            let config = Config::parse(&format!("{bad}\nmouse = false")).unwrap();
            assert_eq!(config.date_style, DateStyle::DayMonth, "{bad}");
            assert_eq!(config.ignored, vec!["date_style".to_owned()], "{bad}");
            assert!(!config.mouse, "{bad}");
        }
        assert!(format!("{:?}", Config::default()).contains("date_style: DayMonth"));
    }

    #[test]
    fn picture_metadata_stays_unless_its_removal_is_turned_on() {
        assert!(!Config::default().remove_picture_metadata);
        assert!(
            !Config::parse("mouse = false")
                .unwrap()
                .remove_picture_metadata
        );
        let on = Config::parse("remove_picture_metadata = true").unwrap();
        assert!(on.remove_picture_metadata);
        assert!(on.ignored.is_empty());
        assert!(format!("{on:?}").contains("remove_picture_metadata: true"));
        let off = Config::parse("remove_picture_metadata = false\nmouse = \"yes\"").unwrap();
        assert!(!off.remove_picture_metadata);
        assert_eq!(
            off.ignored_notice().as_deref(),
            Some("Config: the value of `mouse` is not understood; its default is used")
        );
    }

    /// Whoever wrote the key wanted it: no slip in its value sends a photo out with its
    /// place. The notice says so, also beside other keys that keep their defaults.
    #[test]
    fn a_value_of_the_picture_metadata_setting_that_is_not_understood_counts_as_on() {
        for value in [
            "\"yes\"",
            "\"false\"",
            "1",
            "0",
            "\"\"",
            "[true]",
            "{ on = true }",
        ] {
            let source = format!("remove_picture_metadata = {value}\nmouse = false");
            let config = Config::parse(&source).unwrap();
            assert!(config.remove_picture_metadata, "{value}");
            assert_eq!(config.picture_metadata(), Metadata::Remove);
            assert_eq!(config.ignored, [REMOVE_PICTURE_METADATA]);
            assert!(!config.mouse);
            assert_eq!(
                config.ignored_notice().as_deref(),
                Some(
                    "Config: the value of `remove_picture_metadata` is not understood; it \
                     counts as on"
                )
            );
        }
        let source = "images = \"sixel\"\nremove_picture_metadata = \"yes\"\nmouse = 3";
        let config = Config::parse(source).unwrap();
        assert!(config.remove_picture_metadata);
        assert_eq!(config.images, ImageMode::Auto);
        assert_eq!(config.mouse, Config::default().mouse);
        assert_eq!(
            config.ignored_notice().as_deref(),
            Some(
                "Config: the values of `images`, `mouse`, `remove_picture_metadata` are not \
                 understood; their defaults are used, but `remove_picture_metadata` counts as on"
            )
        );
    }

    #[test]
    fn big_emoji_are_on_unless_turned_off_and_a_wrong_value_is_named() {
        assert!(Config::default().big_emoji);
        assert!(Config::parse("mouse = false").unwrap().big_emoji);
        assert!(!Config::parse("big_emoji = false").unwrap().big_emoji);
        let config = Config::parse("big_emoji = \"large\"").unwrap();
        assert!(config.big_emoji);
        assert_eq!(config.ignored, vec!["big_emoji".to_owned()]);
        assert!(format!("{:?}", Config::default()).contains("big_emoji: true"));
    }

    #[test]
    fn animated_pictures_play_by_themselves_unless_said_otherwise() {
        assert_eq!(Config::default().animated_images, AnimatedImages::Auto);
        for mode in AnimatedImages::ALL {
            let file = format!("animated_images = \"{}\"", mode.name());
            assert_eq!(Config::parse(&file).unwrap().animated_images, mode);
            assert_eq!(mode.step(1).step(-1), mode);
        }
        let config = Config::parse("animated_images = \"always\"").unwrap();
        assert_eq!(config.animated_images, AnimatedImages::Auto);
        assert_eq!(config.ignored, vec!["animated_images".to_owned()]);
        assert!(format!("{:?}", Config::default()).contains("animated_images: Auto"));
    }

    #[test]
    fn a_date_style_saved_is_read_back_and_the_rest_of_the_file_kept() {
        use crate::dates::DateStyle;
        let dir = std::env::temp_dir().join(format!("matrix-rat-dates-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("config.toml");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "# my dates\nmouse = false # for selecting\n").unwrap();
        for style in DateStyle::ALL {
            save_setting(&at(&path), "date_style", style.name()).unwrap();
            let config = Config::load(&path).unwrap();
            assert_eq!(config.date_style, style);
            assert!(!config.mouse);
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# my dates"), "{text}");
        assert!(text.contains("# for selecting"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn skin_tone_defaults_parses_saves_and_warns_on_invalid() {
        use crate::emoji::SkinTone;
        assert_eq!(Config::default().skin_tone, SkinTone::Default);
        assert_eq!(
            Config::parse("mouse = false").unwrap().skin_tone,
            SkinTone::Default
        );
        for tone in SkinTone::ALL {
            let config = Config::parse(&format!("skin_tone = \"{}\"", tone.name())).unwrap();
            assert_eq!(config.skin_tone, tone);
            assert!(config.ignored.is_empty(), "{:?}", config.ignored);
        }
        for bad in [
            "skin_tone = \"purple\"",
            "skin_tone = \"Medium\"",
            "skin_tone = 3",
        ] {
            let config = Config::parse(&format!("{bad}\nmouse = false")).unwrap();
            assert_eq!(config.skin_tone, SkinTone::Default, "{bad}");
            assert_eq!(config.ignored, vec!["skin_tone".to_owned()], "{bad}");
            assert!(!config.mouse, "{bad}");
        }
        let dir = std::env::temp_dir().join(format!("matrix-rat-skintone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("config.toml");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "# tones\nmouse = false\n").unwrap();
        for tone in SkinTone::ALL {
            save_setting(&at(&path), "skin_tone", tone.name()).unwrap();
            let config = Config::load(&path).unwrap();
            assert_eq!(config.skin_tone, tone);
            assert!(!config.mouse);
        }
        // Debug records only whether a non-default skin tone is set.
        let toned = Config::parse("skin_tone = \"medium-dark\"").unwrap();
        let dbg = format!("{toned:?}");
        assert!(dbg.contains("skin_tone_set: true"), "{dbg}");
        assert!(!dbg.contains("MediumDark"), "{dbg}");
        assert!(!dbg.contains("skin_tone:"), "{dbg}");
        let default_dbg = format!("{:?}", Config::default());
        assert!(
            default_dbg.contains("skin_tone_set: false"),
            "{default_dbg}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quick_reactions_validate_bounds_fallback_and_privacy() {
        assert!(Config::default().quick_reactions.is_none());
        let ok = Config::parse(r#"quick_reactions = ["👍", ":rocket:", "fire"]"#).unwrap();
        assert_eq!(
            ok.quick_reactions.as_deref(),
            Some(&["👍".to_owned(), ":rocket:".to_owned(), "fire".to_owned()][..])
        );
        assert!(ok.ignored.is_empty());
        // Debug never leaks configured emoji or shortcodes.
        let dbg = format!("{ok:?}");
        for secret in ["👍", "rocket", "fire"] {
            assert!(!dbg.contains(secret), "{secret} leaked in {dbg}");
        }
        assert!(dbg.contains("quick_reactions_custom: true"), "{dbg}");

        // Invalid, empty, duplicate (including toned vs base), >7, or >64-byte entries fall back.
        let long = "a".repeat(65);
        for bad in [
            "quick_reactions = []".to_owned(),
            r#"quick_reactions = ["not_a_real_shortcode"]"#.to_owned(),
            r#"quick_reactions = ["👍", ":thumbsup:"]"#.to_owned(),
            r#"quick_reactions = ["👍", "👍🏽"]"#.to_owned(),
            r#"quick_reactions = ["😀","😃","😄","😁","😆","😅","😂","🤣"]"#.to_owned(),
            format!(r#"quick_reactions = ["{long}"]"#),
            "quick_reactions = \"👍\"".to_owned(),
        ] {
            let config = Config::parse(&format!("{bad}\nmouse = false")).unwrap();
            assert!(config.quick_reactions.is_none(), "{bad}");
            assert_eq!(config.ignored, vec!["quick_reactions".to_owned()], "{bad}");
            assert!(!config.mouse, "{bad}");
            let notice = config.ignored_notice().unwrap();
            assert!(!notice.contains("not_a_real_shortcode"), "{notice}");
            assert!(!notice.contains("😀"), "{notice}");
        }
    }

    #[test]
    fn link_preview_modes_decide_by_encryption_and_step_round() {
        use LinkPreviews::{All, Off, Unencrypted};
        assert_eq!(
            [Off, Unencrypted, All].map(|mode| (mode.allows(false), mode.allows(true))),
            [(false, false), (true, false), (true, true)]
        );
        assert_eq!(Off.step(1), Unencrypted);
        assert_eq!(All.step(1), Off);
        assert_eq!(Off.step(-1), All);
    }

    #[test]
    fn secret_store_modes() {
        use crate::matrix::SecretStoreMode;
        assert_eq!(Config::default().secret_store, SecretStoreMode::File);
        for (text, mode) in [
            ("auto", SecretStoreMode::Auto),
            ("keyring", SecretStoreMode::Keyring),
            ("file", SecretStoreMode::File),
        ] {
            let config = Config::parse(&format!("secret_store = \"{text}\"")).unwrap();
            assert_eq!(config.secret_store, mode);
            assert!(config.ignored.is_empty());
        }
        let bad = Config::parse("secret_store = \"tpm\"").unwrap();
        assert_eq!(bad.secret_store, SecretStoreMode::File);
        assert_eq!(bad.ignored, ["secret_store"]);
    }

    #[test]
    fn paired_themes_resolve_per_scheme_and_remove_cleanly() {
        use crate::theme::ColorScheme;

        let config = Config::parse(
            "theme = \"terminal\"\ntheme_dark = \"gruvbox-dark\"\ntheme_light = \"catppuccin-latte\"\n",
        )
        .unwrap();
        assert_eq!(config.theme_for(ColorScheme::Dark), "gruvbox-dark");
        assert_eq!(config.theme_for(ColorScheme::Light), "catppuccin-latte");

        // Unset or whitespace-only slots fall back to `theme`.
        let partial = Config::parse(
            "theme = \"noctalia\"\ntheme_light = \"solarized-light\"\ntheme_dark = \" \"\n",
        )
        .unwrap();
        assert_eq!(partial.theme_for(ColorScheme::Dark), "noctalia");
        assert_eq!(partial.theme_for(ColorScheme::Light), "solarized-light");
        assert_eq!(
            partial.paired_themes(),
            (None, Some("solarized-light".to_owned()))
        );

        let dir = std::env::temp_dir().join(format!("matrix-rat-theme-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        remove_setting(&at(&path), "theme_dark").unwrap();
        assert!(!path.exists());
        std::fs::write(&path, "# keep\ntheme = \"rat-dark\"\n").unwrap();
        save_setting(&at(&path), "theme_dark", "nord").unwrap();
        save_setting(&at(&path), "theme_light", "gruvbox-light").unwrap();
        let loaded = Config::load(&path).unwrap();
        assert_eq!(loaded.theme_for(ColorScheme::Dark), "nord");
        assert_eq!(loaded.theme_for(ColorScheme::Light), "gruvbox-light");
        remove_setting(&at(&path), "theme_dark").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# keep"), "{text}");
        let loaded = Config::load(&path).unwrap();
        assert_eq!(loaded.theme_dark, None);
        assert_eq!(loaded.theme_for(ColorScheme::Dark), "rat-dark");
        assert_eq!(loaded.theme_for(ColorScheme::Light), "gruvbox-light");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_speed_parses_and_rejects_unknown_values() {
        use crate::audio::PlaybackSpeed;

        assert_eq!(Config::default().audio_speed, PlaybackSpeed::X1);
        for (toml_text, expected) in [
            ("audio_speed = \"1x\"", PlaybackSpeed::X1),
            ("audio_speed = \"1.25x\"", PlaybackSpeed::X1_25),
            ("audio_speed = \"1.5x\"", PlaybackSpeed::X1_5),
            ("audio_speed = \"2x\"", PlaybackSpeed::X2),
            ("audio_speed = 1.5", PlaybackSpeed::X1_5),
            ("audio_speed = 2", PlaybackSpeed::X2),
        ] {
            let cfg = Config::parse(toml_text).unwrap();
            assert!(cfg.ignored.is_empty(), "{toml_text}: {:?}", cfg.ignored);
            assert_eq!(cfg.audio_speed, expected, "{toml_text}");
        }
        let bad = Config::parse("audio_speed = \"3x\"\nmouse = false\n").unwrap();
        assert_eq!(bad.audio_speed, PlaybackSpeed::X1);
        assert!(!bad.mouse);
        assert_eq!(bad.ignored, ["audio_speed"]);
    }

    #[test]
    fn all_fields_round_trip_through_toml_edit_parser() {
        use crate::audio::PlaybackSpeed;
        use crate::dates::DateStyle;
        use crate::emoji::SkinTone;
        use crate::matrix::SecretStoreMode;
        use crate::notify::{AppIcon, NotifyMode};

        let cfg = Config::parse(EVERY_SETTING_CHANGED).unwrap();
        let dbg = format!("{cfg:?}");
        assert!(
            dbg.contains("preset: true") && dbg.contains("keys: true"),
            "{dbg}"
        );
        // Exhaustive destructure without `..`: adding a new field to `Config` fails to
        // compile here until it is also parsed in `Config::parse` and checked below.
        let Config {
            theme,
            theme_dark,
            theme_light,
            sidebar_width,
            sidebar_hidden,
            mouse,
            esc_closes_chat,
            rooms_bar,
            typing_notices,
            read_receipts,
            do_not_disturb,
            window_title,
            read_markers,
            remove_picture_metadata,
            search_history,
            notifications,
            notification_icon,
            notification_preview,
            notification_click_command,
            room_previews,
            link_previews,
            date_style,
            skin_tone,
            big_emoji,
            animated_images,
            quick_reactions,
            phone_enter,
            text_size,
            record_voice,
            push_when_closed,
            download_dir,
            audio_player,
            audio_speed,
            audio_recorder,
            transcribe_command,
            transcribe_model,
            translate_command,
            translate_language,
            keep_notes,
            summary_command,
            images,
            secret_store,
            raw_keys,
            ignored,
        } = cfg;
        assert!(ignored.is_empty(), "{ignored:?}");
        assert_eq!(theme, "nord");
        assert_eq!(theme_dark.as_deref(), Some("dracula"));
        assert_eq!(theme_light.as_deref(), Some("rat-light"));
        assert_eq!(sidebar_width, 32);
        assert!(sidebar_hidden);
        assert!(!mouse);
        assert!(!esc_closes_chat);
        assert!(!rooms_bar);
        assert!(!typing_notices);
        assert!(!read_receipts);
        assert!(do_not_disturb);
        assert!(!window_title);
        assert!(!read_markers);
        assert!(remove_picture_metadata);
        assert!(!search_history);
        assert_eq!(notifications, NotifyMode::Desktop);
        assert_eq!(notification_icon, AppIcon::Outline);
        assert!(!notification_preview);
        assert_eq!(notification_click_command, "raise-win");
        assert!(!room_previews);
        assert_eq!(link_previews, LinkPreviews::All);
        assert_eq!(date_style, DateStyle::Iso);
        assert_eq!(skin_tone, SkinTone::MediumDark);
        assert!(!big_emoji);
        assert_eq!(animated_images, AnimatedImages::Click);
        assert_eq!(
            quick_reactions,
            Some(vec!["👍".to_owned(), ":fire:".to_owned()])
        );
        assert_eq!(phone_enter, PhoneEnter::Send);
        assert_eq!(text_size, 18);
        assert!(record_voice);
        assert!(push_when_closed);
        assert_eq!(download_dir, "/tmp/dl");
        assert_eq!(audio_player, "mpv");
        assert_eq!(audio_speed, PlaybackSpeed::X1_25);
        assert_eq!(audio_recorder, "pw-record");
        assert_eq!(transcribe_command, "whisper");
        assert_eq!(transcribe_model, "base.bin");
        assert_eq!(translate_command, "trans");
        assert_eq!(translate_language, "de");
        assert!(keep_notes);
        assert_eq!(summary_command, "sum");
        assert_eq!(images, ImageMode::Halfblocks);
        assert_eq!(secret_store, SecretStoreMode::Keyring);
        let raw = raw_keys.expect("raw_keys parsed");
        assert_eq!(raw.top_preset, Some(Ok("vim".to_owned())));
        assert_eq!(raw.sections.len(), 1);

        // Boundary validation for integers, option strings, and quick_reactions.
        let bad = Config::parse(
            "sidebar_width = -1\n\
             theme_dark = 123\n\
             quick_reactions = [\"👍\", \"👍🏻\"]\n\
             remove_picture_metadata = \"yes\"\n",
        )
        .unwrap();
        assert_eq!(
            bad.ignored,
            [
                "quick_reactions",
                "remove_picture_metadata",
                "sidebar_width",
                "theme_dark"
            ]
        );
        assert_eq!(bad.sidebar_width, 24);
        assert_eq!(bad.theme_dark, None);
        assert_eq!(bad.quick_reactions, None);
        assert!(bad.remove_picture_metadata);
    }
}
