//! What the doctor's report is made from ([`Facts`]), and what some settings come to on this
//! machine: which program plays a voice message ([`Audio`]), records one ([`Recording`]), sums up a
//! room ([`Summary`]).
//!
//! These are plain values. Whoever fills them in has looked at the machine; the report only words
//! them. The command that the user has set is never among them, as it can name a folder of theirs.

use super::Caches;
#[cfg(test)]
use super::enter_here;
use crate::config::ImageMode;
use crate::images::Graphics;
#[cfg(test)]
use crate::images::Protocol;
#[cfg(test)]
use crate::keymap::Keymap;
use crate::matrix::{SecretStoreMode, Security};
use crate::notify::NotifyMode;
use crate::platform::Platform;

/// Everything the report is made from. Plain values, so that it can be tested without
/// a terminal or a desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    pub platform: Platform,
    pub version: &'static str,
    /// Optional `<commit> (<profile>)` or browser `<meta name="build">` metadata (`A7-10`).
    pub build: Option<String>,
    /// Optional Rust target triple (`A7-10`).
    pub target: Option<String>,
    /// Optional sanitized preview commit hash from the browser's `<meta name="preview">`.
    pub preview: Option<String>,
    pub term: String,
    pub term_program: String,
    /// Columns and rows; `None` where they are not known (not run in a terminal).
    pub size: Option<(u16, u16)>,
    pub truecolor: bool,
    pub no_color: bool,
    pub multiplexer: bool,
    pub ssh: bool,
    /// The terminal tells `Shift-Enter` from `Enter` (the kitty keyboard protocol);
    /// `None`: the terminal was not asked.
    pub keyboard_enhanced: Option<bool>,
    /// What it means for the bound keys when it does not ([`enter_here`](super::enter_here)).
    pub enter_here: String,
    /// The terminal has said that its window went to the front or behind; `None` on
    /// the command line, where nothing listens for that.
    pub focus_reports: Option<bool>,
    pub mouse: bool,
    pub image_mode: ImageMode,
    /// How pictures are drawn; `None`: the terminal was not asked.
    pub graphics: Option<Graphics>,
    /// The terminal draws text larger (kitty's text sizing protocol); `None`: it was not
    /// asked, or this is the browser, where the page draws big emoji.
    pub text_sizing: Option<bool>,
    /// A terminal whose kitty placeholders are known not to work.
    pub placeholders_broken: bool,
    pub notifications: NotifyMode,
    pub do_not_disturb: bool,
    pub session_bus: bool,
    pub wayland: bool,
    pub x11: bool,
    pub wl_paste: bool,
    pub xclip: bool,
    /// `xdg-open`, which opens links, files and pictures in other programs.
    pub opener: bool,
    /// What would play a voice message in the app.
    pub audio: Audio,
    /// What would record a voice message.
    pub recording: Recording,
    /// What would transcribe a voice message, and what would translate a message
    /// (never the commands themselves).
    pub transcribe: crate::notes::TranscribeFound,
    pub translate: crate::notes::TranslateFound,
    pub summary: Summary,
    /// What would convert an HEVC video to H.264 before it is sent ([`crate::transcode`]);
    /// `None`: ffmpeg is on `PATH` but was not asked yet (the app asks it when the first
    /// HEVC video is attached, `matrix-rat doctor` at once).
    pub video: Option<crate::transcode::Found>,
    /// Video container formats the browser's `<video>` element can play in the page
    /// (`None` on terminal or when no video element is mounted).
    pub browser_video: Option<crate::video::Formats>,
    /// Browser voice-recording availability and opt-in setting state.
    pub browser_voice: BrowserVoice,
    /// The browser's notifications when closed; `None` on the terminal.
    pub browser_push: Option<BrowserPush>,
    /// `VISUAL` or `EDITOR` names an editor (never what it names).
    pub editor_set: bool,
    pub secret_store: SecretStoreMode,
    /// The theme in use comes from a file of the user's own (never named here).
    pub own_theme: bool,
    /// How this device stands with its account; `None` where no session is asked
    /// (`matrix-rat doctor` needs no login), and before it is known.
    pub security: Option<Security>,
    /// The key preset, and whether it is edited (`Keymap::preset_summary`).
    pub key_preset: String,
    pub key_problems: usize,
    /// Descriptions of the actions that lost the key their preset gives them (our own
    /// wording, see [`unbound`](super::unbound)).
    pub unbound: Vec<&'static str>,
    /// Our own setting names (see `Config::ignored`).
    pub ignored_settings: Vec<String>,
    /// The config file is not valid TOML at all.
    pub config_broken: bool,
    /// What the caches take (the in-app doctor of a session, and the browser's site
    /// storage); `None` where nothing is measured (`matrix-rat doctor` opens no store).
    pub caches: Option<Caches>,
    /// Sanitized local crash note from a previous run (`last-crash.txt` / `mr.crash_note`),
    /// if present and valid. Strictly read-only in `doctor`.
    pub last_crash: Option<crate::crash::CrashNote>,
}

/// What the `summary_command` setting comes to here. Never the command itself, for
/// the same reason as with the audio player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Summary {
    /// No command is set: catching up is not offered.
    NotSet,
    /// A command of the user's own that is there to be run.
    Own,
    /// The setting names a command that is not there or cannot be read as one.
    Missing,
}

/// Browser voice-recording availability and opt-in state for [`browser`].
///
/// [`browser`]: super::browser::browser
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BrowserVoice {
    #[default]
    Unsupported,
    Off,
    On,
}

/// The browser's "Notifications when closed" for [`browser`]: the setting's value and,
/// where it is not on, why or what to do (our own words, never the server's).
///
/// [`browser`]: super::browser::browser
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserPush {
    pub value: &'static str,
    pub hint: Option<&'static str>,
}

impl Facts {
    /// What a browser shell (with no local terminal, desktop helpers or programs,
    /// `probes::NothingHere`) tells the doctor: `Platform::Browser`, not over SSH, and
    /// plain defaults for the app to fill in from what it knows.
    pub fn nothing_here() -> Self {
        let info = crate::crash::BuildInfo::current();
        Self {
            platform: Platform::Browser,
            version: env!("CARGO_PKG_VERSION"),
            build: Some(info.build_label()),
            target: Some(info.target.to_owned()),
            preview: None,
            term: String::new(),
            term_program: String::new(),
            size: None,
            truecolor: true,
            no_color: false,
            multiplexer: false,
            ssh: false,
            keyboard_enhanced: None,
            enter_here: String::new(),
            focus_reports: None,
            mouse: true,
            image_mode: ImageMode::Auto,
            graphics: None,
            text_sizing: None,
            placeholders_broken: false,
            notifications: NotifyMode::Auto,
            do_not_disturb: false,
            session_bus: false,
            wayland: false,
            x11: false,
            wl_paste: false,
            xclip: false,
            opener: false,
            audio: Audio::NoneFound,
            recording: Recording::NoMicrophone,
            transcribe: crate::notes::TranscribeFound::Not(crate::notes::NoTranscriber::NoProgram),
            translate: crate::notes::TranslateFound::Not(crate::notes::NoTranslator::NotSet),
            summary: Summary::NotSet,
            video: None,
            browser_video: None,
            browser_voice: BrowserVoice::Unsupported,
            browser_push: None,
            editor_set: false,
            secret_store: SecretStoreMode::File,
            own_theme: false,
            security: None,
            key_preset: String::new(),
            key_problems: 0,
            unbound: Vec::new(),
            ignored_settings: Vec::new(),
            config_broken: false,
            caches: None,
            last_crash: None,
        }
    }
}

impl Summary {
    pub fn from_choice(
        choice: &Result<crate::catchup::Command, crate::catchup::NoCommand>,
    ) -> Self {
        match choice {
            Ok(_) => Summary::Own,
            Err(crate::catchup::NoCommand::NotSet) => Summary::NotSet,
            Err(_) => Summary::Missing,
        }
    }
}

/// What the `audio_player` setting comes to here. Never the command itself: it is the
/// user's own and can name a folder of theirs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audio {
    /// One of the players the app knows, found by itself or named in the setting.
    Known(crate::audio::Kind),
    /// A command of the user's own that is there to be run.
    Own,
    /// Looked for the players it knows and found none.
    NoneFound,
    /// The setting names a command that is not there or cannot be read as one.
    OwnMissing,
}

impl Audio {
    pub fn from_choice(choice: &Result<crate::audio::Player, crate::audio::NoPlayer>) -> Self {
        match choice {
            Ok(player) if player.kind() == crate::audio::Kind::Other => Audio::Own,
            Ok(player) => Audio::Known(player.kind()),
            Err(crate::audio::NoPlayer::NoneFound) => Audio::NoneFound,
            Err(_) => Audio::OwnMissing,
        }
    }
}

/// What the `audio_recorder` setting comes to here: the kinds of the two programs, or
/// what is missing. Never the command itself, as with [`Audio`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recording {
    /// A capture program the app knows, found by itself, and the encoder.
    Known(
        crate::audio::recorder::Capture,
        crate::audio::recorder::Encoder,
    ),
    /// A capture command of the user's own that is there to be run, and the encoder.
    Own(crate::audio::recorder::Encoder),
    /// A session over SSH (and the user named no recorder of their own): the far
    /// machine's microphone is not recorded from.
    OverSsh,
    /// No microphone was seen (and the user named no recorder of their own).
    NoMicrophone,
    /// None of the capture programs the app knows is there with its sound server.
    NoRecorder,
    /// There is a recorder, but nothing that encodes Opus.
    NoEncoder,
    /// The setting names a command that is not there or cannot be read as one.
    OwnMissing,
}

impl Recording {
    pub fn from_choice(
        choice: &Result<crate::audio::recorder::Recorder, crate::audio::recorder::NoRecorder>,
    ) -> Self {
        use crate::audio::recorder::{Capture, NoRecorder};
        match choice {
            Ok(recorder) if recorder.capture_kind() == Capture::Own => {
                Recording::Own(recorder.encoder_kind())
            }
            Ok(recorder) => Recording::Known(recorder.capture_kind(), recorder.encoder_kind()),
            Err(NoRecorder::OverSsh) => Recording::OverSsh,
            Err(NoRecorder::NoMicrophone) => Recording::NoMicrophone,
            Err(NoRecorder::NoCapture) => Recording::NoRecorder,
            Err(NoRecorder::NoEncoder) => Recording::NoEncoder,
            Err(NoRecorder::BadCommand | NoRecorder::Missing) => Recording::OwnMissing,
        }
    }
}

/// Fixed facts for tests and snapshots: nothing of the machine they run on.
#[cfg(test)]
pub(crate) fn sample() -> Facts {
    Facts {
        platform: Platform::Terminal,
        version: "1.2.3",
        build: None,
        target: None,
        preview: None,
        term: "xterm-kitty".to_owned(),
        term_program: String::new(),
        size: Some((120, 40)),
        truecolor: true,
        no_color: false,
        multiplexer: false,
        ssh: false,
        keyboard_enhanced: Some(true),
        enter_here: enter_here(&Keymap::default()),
        focus_reports: Some(true),
        mouse: true,
        image_mode: ImageMode::Auto,
        graphics: Some(Graphics {
            protocol: Some(Protocol::Kitty {
                compress: true,
                animate: true,
            }),
            font: (9, 18),
        }),
        text_sizing: Some(true),
        placeholders_broken: false,
        notifications: NotifyMode::Auto,
        do_not_disturb: false,
        session_bus: true,
        wayland: true,
        x11: false,
        wl_paste: true,
        xclip: false,
        opener: true,
        audio: Audio::Known(crate::audio::Kind::Mpv),
        recording: Recording::Known(
            crate::audio::recorder::Capture::PwRecord,
            crate::audio::recorder::Encoder::Opusenc,
        ),
        transcribe: crate::notes::TranscribeFound::Whisper { ffmpeg: true },
        translate: crate::notes::TranslateFound::Not(crate::notes::NoTranslator::NotSet),
        summary: Summary::Own,
        video: Some(crate::transcode::Found::Ready { tone_map: true }),
        browser_video: None,
        browser_voice: BrowserVoice::Unsupported,
        browser_push: None,
        editor_set: true,
        secret_store: SecretStoreMode::File,
        own_theme: false,
        security: None,
        key_preset: "default".to_owned(),
        key_problems: 0,
        unbound: Vec::new(),
        ignored_settings: Vec::new(),
        config_broken: false,
        caches: None,
        last_crash: None,
    }
}
