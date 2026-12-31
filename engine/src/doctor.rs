//! "What did the app find here?": the terminal, pictures, the desktop's helpers, keys
//! and the config, as a short report for the screen and for pasting into a bug report.
//!
//! Nothing private goes in: no paths, no names of the user's own files, no account,
//! no server, no room. Values that come from the environment (`TERM`,
//! `TERM_PROGRAM`) are shortened and cleaned; everything else is our own wording.
//!
//! The report is made from [`Facts`]: in the app from what the running app knows
//! (`App::doctor_facts`), on the command line (`matrix-rat doctor`) by
//! [`command_line`], which reads the config and asks the terminal the way the app does
//! at start, but takes no lock, logs nobody in and leaves the message store alone.
//!
//! The report, the popup and the facts are here; looking at this machine (the
//! environment, `PATH`, the config file, the terminal) is in [`here`].

#[cfg(not(target_family = "wasm"))]
mod here;

use crate::action::Action;
use crate::config::ImageMode;
use crate::images::{Graphics, Protocol};
use crate::input::{KeyCode, KeyEvent, KeyModifiers};
use crate::keymap::{Context, Keymap};
use crate::matrix::{SecretStoreMode, Security};
use crate::notify::NotifyMode;
use crate::platform::Platform;
use crate::text::join_and;

#[cfg(not(target_family = "wasm"))]
pub use here::command_line;

/// How a line is to be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// As it should be, or simply a fact.
    Fine,
    /// Works, with a limit worth knowing.
    Note,
    /// Something will not work until this is seen to.
    Missing,
}

impl Level {
    /// The mark in front of the line, on the screen and in the copied text.
    pub fn mark(self) -> char {
        match self {
            Level::Fine => ' ',
            Level::Note => '~',
            Level::Missing => '!',
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub label: &'static str,
    pub value: String,
    /// The reason or what to do, when there is something to say.
    pub hint: Option<String>,
    pub level: Level,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub title: &'static str,
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Report {
    pub sections: Vec<Section>,
}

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
    /// What it means for the bound keys when it does not ([`enter_here`]).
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
    /// wording, see [`unbound`]).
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

/// The sizes of the SDK's stores in bytes, as far as the backend can tell them: SQLite
/// says all of them, IndexedDB only the media store's. `None`: not reported (never a
/// zero that looks real).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StoreSizes {
    pub state: Option<u64>,
    pub crypto: Option<u64>,
    pub event_cache: Option<u64>,
    pub media: Option<u64>,
    pub search_index: Option<u64>,
}

/// How many cached media events of one kind, and the bytes of their cached copies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaKindUsage {
    pub count: u64,
    pub size: u64,
}

/// What the SDK's `media_metrics` found: totals and counts only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaCacheMetrics {
    pub total_count: u64,
    pub total_size: u64,
    pub images: MediaKindUsage,
    pub videos: MediaKindUsage,
    pub audio: MediaKindUsage,
    pub files: MediaKindUsage,
}

/// The browser's estimate for the whole origin (`navigator.storage.estimate()`), bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StorageEstimate {
    pub usage: Option<u64>,
    pub quota: Option<u64>,
}

/// A measurement that takes a moment: asked for, answered, or not to be had.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Measure<T> {
    Pending,
    Ready(T),
    Unavailable,
}

/// What the doctor's "Caches" section is made from; each part is `None` where it is not
/// asked for (no session, not the browser).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caches {
    pub stores: Option<Measure<StoreSizes>>,
    pub media: Option<Measure<MediaCacheMetrics>>,
    pub browser_origin: Option<Measure<StorageEstimate>>,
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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BrowserVoice {
    #[default]
    Unsupported,
    Off,
    On,
}

/// The browser's "Notifications when closed" for [`browser`]: the setting's value and,
/// where it is not on, why or what to do (our own words, never the server's).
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

/// The actions that have no key at all although their preset gives them one: the
/// config took it away, or gave it to another action. Those without a key by design
/// (reached through the palette and the menus) are not worth listing. Descriptions
/// from the keymap table, each once.
#[cfg(any(not(target_family = "wasm"), test))]
pub fn unbound(keymap: &Keymap) -> Vec<&'static str> {
    unbound_with_voice(keymap, Platform::Terminal, false)
}

/// Like [`unbound`], omitting actions hidden on `platform` and exposing browser voice
/// actions only when `browser_voice` is enabled.
pub fn unbound_with_voice(
    keymap: &Keymap,
    platform: Platform,
    browser_voice: bool,
) -> Vec<&'static str> {
    let preset = Keymap::preset_bindings(keymap.preset());
    let mut out: Vec<&'static str> = Vec::new();
    for spec in crate::keymap::ACTIONS {
        if !spec.action.available_with_voice(platform, browser_voice) {
            continue;
        }
        let meant = preset.iter().any(|binding| binding.action == spec.action);
        let bound = keymap
            .bindings()
            .iter()
            .any(|binding| binding.action == spec.action);
        let description =
            crate::platform::action_description(platform, spec.action, spec.description);
        if meant && !bound && !out.contains(&description) {
            out.push(description);
        }
    }
    out
}

/// What becomes of the keys bound in the message box in a terminal without the extended
/// keyboard, where `Enter` with Shift or Ctrl comes as `Enter` alone: which of them that takes
/// away, and what makes a new line all the same.
pub fn enter_here(keymap: &Keymap) -> String {
    let unheard = KeyModifiers::SHIFT | KeyModifiers::CONTROL;
    let does = |code, mods| keymap.lookup(Context::Composer, KeyEvent::new(code, mods));
    let enter = does(KeyCode::Enter, KeyModifiers::NONE);
    let mut lost = Vec::new();
    let mut new_line = None;
    for key in keymap.bindings() {
        if !matches!(key.context, Context::Composer | Context::Global)
            || does(key.code, key.mods) != Some(key.action)
        {
            continue;
        }
        let label = key.label.as_ref();
        if key.code == KeyCode::Enter && key.mods.intersects(unheard) {
            if !key.mods.contains(KeyModifiers::ALT)
                && Some(key.action) != enter
                && !lost.contains(&label)
            {
                lost.push(label);
            }
        } else if key.action == Action::Newline {
            new_line.get_or_insert(label);
        }
    }
    let lost = if lost.is_empty() {
        "Enter with Shift or Ctrl comes as Enter here".to_owned()
    } else {
        format!("{} cannot be told from Enter here", join_and(&lost))
    };
    let new_line = new_line.unwrap_or("Line break in the command palette");
    format!("{lost}; {new_line} makes a new line")
}

/// The `secret_store` setting as it is written in the config.
fn secret_store_name(mode: SecretStoreMode) -> &'static str {
    match mode {
        SecretStoreMode::Auto => "auto",
        SecretStoreMode::Keyring => "keyring",
        SecretStoreMode::File => "file",
    }
}

/// A value from the environment, made fit to show: one line, no control characters,
/// short. Empty becomes "not set".
fn shown(value: &str) -> String {
    let clean = crate::text::sanitize_line(value);
    let clean = clean.trim();
    if clean.is_empty() {
        return "not set".to_owned();
    }
    let mut out: String = clean.chars().take(40).collect();
    if clean.chars().count() > 40 {
        out.push('…');
    }
    out
}

fn fine(label: &'static str, value: impl Into<String>) -> Line {
    Line {
        label,
        value: value.into(),
        hint: None,
        level: Level::Fine,
    }
}

fn with(label: &'static str, value: impl Into<String>, level: Level, hint: &str) -> Line {
    Line {
        label,
        value: value.into(),
        hint: Some(hint.to_owned()),
        level,
    }
}

/// Converting HEVC videos is optional: without it they go as they are, which most
/// players play, and that is a remark only.
fn video_line(found: Option<crate::transcode::Found>) -> Line {
    use crate::transcode::Found;
    const LABEL: &str = "Converting HEVC videos";
    const AS_THEY_ARE: &str = "HEVC videos go as they are, and Signal Desktop may not play them";
    match found {
        Some(Found::Ready { tone_map: true }) => fine(LABEL, "ffmpeg with libx264"),
        Some(Found::Ready { tone_map: false }) => with(
            LABEL,
            "ffmpeg with libx264",
            Level::Note,
            "without its zscale and tonemap filters, HDR videos come out pale",
        ),
        None => with(
            LABEL,
            "ffmpeg",
            Level::Fine,
            "whether it has libx264 is asked when an HEVC video is attached",
        ),
        Some(Found::NoH264) => with(
            LABEL,
            "not possible",
            Level::Note,
            &format!("ffmpeg has no libx264: {AS_THEY_ARE}"),
        ),
        Some(Found::NoFfmpeg) => with(
            LABEL,
            "not possible",
            Level::Note,
            &format!("ffmpeg was not found: {AS_THEY_ARE}"),
        ),
    }
}

/// Transcribing is optional: nothing set up is a remark, something set up wrongly is
/// worth an exclamation mark.
fn transcribe_line(found: crate::notes::TranscribeFound) -> Line {
    use crate::notes::{NoTranscriber, TranscribeFound};
    const LABEL: &str = "Transcribing voice messages";
    match found {
        TranscribeFound::Whisper { ffmpeg: true } => fine(LABEL, "whisper-cli, with ffmpeg"),
        TranscribeFound::Whisper { ffmpeg: false } => with(
            LABEL,
            "whisper-cli",
            Level::Note,
            "ffmpeg was not found: the file goes to whisper-cli as it is, which reads Ogg/Opus (most voice messages) only if built with FFmpeg support",
        ),
        TranscribeFound::Own => fine(LABEL, "a command of your own"),
        TranscribeFound::Not(why @ NoTranscriber::NoProgram) => with(
            LABEL,
            "not offered",
            Level::Note,
            &format!("{} (optional: whisper.cpp)", why.message()),
        ),
        TranscribeFound::Not(why @ NoTranscriber::NoModel) => with(
            LABEL,
            "not offered",
            Level::Note,
            &format!("whisper-cli is there; {}", why.message()),
        ),
        TranscribeFound::Not(why) => with(LABEL, "not possible", Level::Missing, why.message()),
    }
}

fn translate_line(found: crate::notes::TranslateFound) -> Line {
    use crate::notes::{NoTranslator, TranslateFound};
    const LABEL: &str = "Translating messages";
    match found {
        TranslateFound::Own => with(
            LABEL,
            "a command of your own",
            Level::Note,
            "a message's text is handed to it when you ask; if it asks a service, the text leaves this machine",
        ),
        TranslateFound::Not(NoTranslator::NotSet) => with(
            LABEL,
            "not offered",
            Level::Note,
            "translate_command names no program (optional)",
        ),
        TranslateFound::Not(why) => with(LABEL, "not possible", Level::Missing, why.message()),
    }
}

fn yes_no(on: bool) -> &'static str {
    if on { "yes" } else { "no" }
}

/// What a line says when the terminal could not be asked.
const NOT_ASKED: &str =
    "the terminal is asked only when matrix-rat doctor runs in it, not into a pipe";

impl Report {
    pub fn new(facts: &Facts) -> Self {
        let mut sections = match facts.platform {
            Platform::Terminal => vec![terminal(facts), pictures(facts), desktop(facts)],
            Platform::Browser => vec![browser(facts)],
        };
        if let Some(gone) = facts.security.as_ref().and_then(encryption) {
            sections.insert(0, gone);
        }
        if let Some(measured) = facts.caches.as_ref() {
            sections.push(caches(facts.platform, measured));
        }
        sections.push(keys_and_config(facts));
        if let Some(note) = facts.last_crash.as_ref() {
            sections.push(last_crash(note));
        }
        Self { sections }
    }

    /// The report as plain text, for the clipboard and the command line.
    pub fn as_text(&self) -> String {
        let mut out = String::new();
        for section in &self.sections {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(section.title);
            out.push('\n');
            for line in &section.lines {
                out.push_str(&format!(
                    "{} {}: {}",
                    line.level.mark(),
                    line.label,
                    line.value
                ));
                if let Some(hint) = &line.hint {
                    out.push_str(&format!(" ({hint})"));
                }
                out.push('\n');
            }
        }
        out
    }

    /// How many lines say that something is missing.
    pub fn missing(&self) -> usize {
        self.sections
            .iter()
            .flat_map(|section| &section.lines)
            .filter(|line| line.level == Level::Missing)
            .count()
    }
}

fn version_value(facts: &Facts) -> String {
    match facts.preview.as_deref() {
        Some(commit) => format!("{} · preview {commit}", facts.version),
        None => facts.version.to_owned(),
    }
}

fn browser(facts: &Facts) -> Section {
    let mut lines = vec![fine("matrix-rat", version_value(facts))];
    if let Some(build) = &facts.build {
        lines.push(fine("Build", build.clone()));
    }
    if let Some(target) = &facts.target {
        lines.push(fine("Target", target.clone()));
    }
    lines.extend([
        match facts.size {
            Some((columns, rows)) => fine("Grid size", format!("{columns} x {rows}")),
            None => with("Grid size", "not known", Level::Fine, "not drawn yet"),
        },
        if facts.no_color {
            with("Colours", "none", Level::Note, "bold, dim and reverse only")
        } else {
            fine("Colours", "16 million")
        },
        match facts.notifications {
            NotifyMode::Off => with(
                "Notifications",
                "off",
                Level::Note,
                "turned off in the settings",
            ),
            NotifyMode::Auto | NotifyMode::Desktop | NotifyMode::Terminal => {
                fine("Notifications", "browser (while the app is open)")
            }
        },
    ]);
    if let Some(push) = facts.browser_push {
        const LABEL: &str = "Notifications when closed";
        lines.push(match push.hint {
            None => fine(LABEL, push.value),
            Some(hint) => with(LABEL, push.value, Level::Note, hint),
        });
    }
    if facts.do_not_disturb {
        lines.push(with(
            "Do not disturb",
            "on",
            Level::Note,
            "nothing is announced until it is turned off",
        ));
    }
    lines.push(fine("Pictures", "coloured blocks"));
    lines.push(match facts.browser_video.filter(|f| !f.is_empty()) {
        Some(formats) => {
            let names: Vec<&'static str> = crate::video::Format::ALL
                .into_iter()
                .filter(|&fmt| formats.can(fmt))
                .map(crate::video::Format::name)
                .collect();
            fine("Videos", format!("in the page ({})", names.join(", ")))
        }
        None => with(
            "Videos",
            "not available",
            Level::Note,
            "this browser cannot play videos in the page; Download still works",
        ),
    });
    lines.push(match facts.browser_voice {
        BrowserVoice::On => fine("Voice recording", "on (WebM/Opus -> Ogg/Opus)"),
        BrowserVoice::Off => with(
            "Voice recording",
            "off",
            Level::Note,
            "available in this browser; turn on in Settings",
        ),
        BrowserVoice::Unsupported => with(
            "Voice recording",
            "not available",
            Level::Note,
            "requires MediaRecorder with WebM/Opus",
        ),
    });
    lines.push(fine("Storage", "the browser's storage"));
    lines.push(with(
        "Key export and import",
        "not available",
        Level::Note,
        "use the terminal app or another client; keys come through the key backup",
    ));
    Section {
        title: "Browser",
        lines,
    }
}

/// That nobody can encrypt for this device, in the words of the encryption settings. (What
/// else there is to say of the encryption, they say: this is what is broken.)
fn encryption(security: &Security) -> Option<Section> {
    use crate::verify::{Standing, describe, missing_keys_note};
    if security.standing() != Standing::OwnKeysGone {
        return None;
    }
    let [(label, value), ..] = describe(security);
    let note = missing_keys_note(security)?;
    Some(Section {
        title: "Encryption",
        lines: vec![with(label, value, Level::Missing, note)],
    })
}

fn terminal(facts: &Facts) -> Section {
    let mut lines = vec![fine("matrix-rat", version_value(facts))];
    if let Some(build) = &facts.build {
        lines.push(fine("Build", build.clone()));
    }
    if let Some(target) = &facts.target {
        lines.push(fine("Target", target.clone()));
    }
    lines.extend([
        fine("TERM", shown(&facts.term)),
        fine("TERM_PROGRAM", shown(&facts.term_program)),
        match facts.size {
            Some((columns, rows)) => fine("Size", format!("{columns} x {rows}")),
            None => with("Size", "not known", Level::Fine, "not run in a terminal"),
        },
    ]);
    lines.push(if facts.no_color {
        with(
            "Colours",
            "none",
            Level::Note,
            "NO_COLOR is set: bold, dim and reverse only",
        )
    } else if facts.truecolor {
        fine("Colours", "16 million")
    } else {
        with(
            "Colours",
            "256",
            Level::Note,
            "COLORTERM does not say truecolor; themes are approximated",
        )
    });
    lines.push(match facts.keyboard_enhanced {
        Some(true) => fine("Keyboard", "extended"),
        Some(false) => with("Keyboard", "basic", Level::Note, &facts.enter_here),
        None => with("Keyboard", "not asked", Level::Note, NOT_ASKED),
    });
    lines.push(match facts.text_sizing {
        Some(true) => fine("Big emoji", "drawn (kitty's text sizing)"),
        Some(false) => with(
            "Big emoji",
            "not drawn",
            Level::Note,
            if facts.multiplexer {
                "tmux, zellij and screen do not pass larger text on"
            } else {
                "this terminal does not draw text larger; emoji stay at normal size"
            },
        ),
        None => with("Big emoji", "not asked", Level::Note, NOT_ASKED),
    });
    lines.push(if facts.mouse {
        fine("Mouse", "captured")
    } else {
        with(
            "Mouse",
            "off",
            Level::Note,
            "turned off in the settings; the terminal selects text itself",
        )
    });
    match facts.focus_reports {
        Some(true) => lines.push(fine("Window focus reports", "seen")),
        Some(false) => lines.push(with(
            "Window focus reports",
            "none yet",
            Level::Fine,
            "switch to another window and back to see; without them the window counts as \
             in front",
        )),
        None => {}
    }
    lines.push(fine("tmux, zellij or screen", yes_no(facts.multiplexer)));
    lines.push(fine("Over SSH", yes_no(facts.ssh)));
    Section {
        title: "Terminal",
        lines,
    }
}

fn pictures(facts: &Facts) -> Section {
    let setting = match facts.image_mode {
        ImageMode::Auto => "auto",
        ImageMode::Halfblocks => "halfblocks",
        ImageMode::Off => "off",
    };
    let mut lines = vec![fine("Setting", setting)];
    let Some(graphics) = facts.graphics else {
        lines.push(with("Shown as", "not asked", Level::Note, NOT_ASKED));
        return Section {
            title: "Pictures",
            lines,
        };
    };
    lines.push(match (facts.image_mode, graphics.protocol) {
        (ImageMode::Off, _) | (_, None) => with(
            "Shown as",
            "not shown",
            Level::Note,
            "pictures are turned off in the settings",
        ),
        (_, Some(Protocol::Kitty { .. })) => fine("Shown as", "real pictures (kitty graphics)"),
        (ImageMode::Halfblocks, Some(Protocol::Halfblocks)) => with(
            "Shown as",
            "coloured blocks",
            Level::Fine,
            "chosen in the settings",
        ),
        (ImageMode::Auto, Some(Protocol::Halfblocks)) => with(
            "Shown as",
            "coloured blocks",
            Level::Note,
            if facts.multiplexer {
                "inside tmux, zellij or screen real pictures are not reliable"
            } else if facts.placeholders_broken {
                "this terminal's support for kitty graphics is not reliable"
            } else {
                "the terminal did not offer kitty graphics; O opens a picture in the system's viewer"
            },
        ),
    });
    if let Some(Protocol::Kitty { animate, .. }) = graphics.protocol {
        lines.push(if animate {
            fine("GIFs", "play in the chat")
        } else {
            with(
                "GIFs",
                "stand still",
                Level::Note,
                "the terminal did not take a picture of two frames; kitty and Ghostty 1.4 do",
            )
        });
    }
    if graphics.protocol.is_some() {
        lines.push(fine(
            "Cell size",
            format!("{} x {} px", graphics.font.0, graphics.font.1),
        ));
    }
    Section {
        title: "Pictures",
        lines,
    }
}

fn desktop(facts: &Facts) -> Section {
    let mut lines = Vec::new();
    let resolved = match facts.notifications {
        NotifyMode::Auto if facts.session_bus && !facts.ssh => NotifyMode::Desktop,
        NotifyMode::Auto => NotifyMode::Terminal,
        other @ (NotifyMode::Desktop | NotifyMode::Terminal | NotifyMode::Off) => other,
    };
    lines.push(match resolved {
        NotifyMode::Off => with(
            "Notifications",
            "off",
            Level::Note,
            "turned off in the settings",
        ),
        NotifyMode::Desktop if !facts.session_bus => with(
            "Notifications",
            "desktop service",
            Level::Missing,
            "no session bus found, so the desktop's service cannot be reached",
        ),
        NotifyMode::Desktop => fine("Notifications", "desktop service"),
        NotifyMode::Auto | NotifyMode::Terminal if facts.notifications == NotifyMode::Auto => with(
            "Notifications",
            "through the terminal",
            Level::Note,
            if facts.ssh {
                "over SSH the desktop's service is not used"
            } else {
                "no session bus found"
            },
        ),
        NotifyMode::Auto | NotifyMode::Terminal => fine("Notifications", "through the terminal"),
    });
    if facts.do_not_disturb {
        lines.push(with(
            "Do not disturb",
            "on",
            Level::Note,
            "nothing is announced until it is turned off",
        ));
    }
    lines.push(
        match (facts.wayland, facts.x11, facts.wl_paste, facts.xclip) {
            (true, _, true, _) => fine("Pasting a picture", "wl-paste"),
            (_, true, _, true) => fine("Pasting a picture", "xclip"),
            (true, _, false, _) => with(
                "Pasting a picture",
                "not possible",
                Level::Missing,
                "install wl-clipboard",
            ),
            (false, true, _, false) => with(
                "Pasting a picture",
                "not possible",
                Level::Missing,
                "install xclip",
            ),
            (false, false, _, _) => with(
                "Pasting a picture",
                "not possible",
                Level::Note,
                "no desktop session here",
            ),
        },
    );
    lines.push(if facts.opener {
        fine("Opening files and links", "xdg-open")
    } else {
        with(
            "Opening files and links",
            "not possible",
            Level::Missing,
            "xdg-open was not found (the package xdg-utils)",
        )
    });
    lines.push(match facts.audio {
        _ if facts.ssh => with(
            "Playing voice messages",
            "not offered",
            Level::Note,
            "over SSH the sound would play on the far machine; the file can be saved",
        ),
        Audio::Known(crate::audio::Kind::Mpv) => fine("Playing voice messages", "mpv"),
        Audio::Known(kind) => with(
            "Playing voice messages",
            kind.program(),
            Level::Note,
            "plays and stops; pause and seek need mpv",
        ),
        Audio::Own => with(
            "Playing voice messages",
            "a command of your own",
            Level::Note,
            "plays and stops; pause and seek need mpv",
        ),
        Audio::NoneFound => with(
            "Playing voice messages",
            "not possible",
            Level::Missing,
            "none of mpv, ffplay, pw-play, paplay, aplay was found",
        ),
        Audio::OwnMissing => with(
            "Playing voice messages",
            "not possible",
            Level::Missing,
            "the command named by audio_player was not found",
        ),
    });
    lines.push(match facts.recording {
        Recording::Known(capture, encoder) => fine(
            "Recording voice messages",
            format!("{} and {}", capture.program(), encoder.program()),
        ),
        Recording::Own(encoder) => fine(
            "Recording voice messages",
            format!("a command of your own and {}", encoder.program()),
        ),
        Recording::OverSsh => with(
            "Recording voice messages",
            "not offered",
            Level::Note,
            "over SSH the far machine's microphone would record; audio_recorder can name a recorder all the same",
        ),
        Recording::NoMicrophone => with(
            "Recording voice messages",
            "not offered",
            Level::Note,
            "no microphone was seen; if there is one, name a recorder in audio_recorder",
        ),
        Recording::NoRecorder => with(
            "Recording voice messages",
            "not possible",
            Level::Missing,
            "none of parec, parecord, pw-record, ffmpeg, arecord was found with its sound server",
        ),
        Recording::NoEncoder => with(
            "Recording voice messages",
            "not possible",
            Level::Missing,
            "no encoder: neither opusenc (the package opus-tools) nor ffmpeg was found",
        ),
        Recording::OwnMissing => with(
            "Recording voice messages",
            "not possible",
            Level::Missing,
            "the command named by audio_recorder was not found",
        ),
    });
    lines.push(transcribe_line(facts.transcribe));
    lines.push(translate_line(facts.translate));
    lines.push(video_line(facts.video));
    lines.push(match facts.summary {
        Summary::Own => fine("Catching up on a room", "a command of your own"),
        Summary::NotSet => with(
            "Catching up on a room",
            "not offered",
            Level::Note,
            "summary_command names no program to summarise with",
        ),
        Summary::Missing => with(
            "Catching up on a room",
            "not possible",
            Level::Missing,
            "the command named by summary_command was not found",
        ),
    });
    lines.push(if facts.editor_set {
        fine("Writing in an editor", "VISUAL or EDITOR names one")
    } else {
        with(
            "Writing in an editor",
            "not possible",
            Level::Note,
            "neither VISUAL nor EDITOR names an editor",
        )
    });
    lines.push(match facts.secret_store {
        SecretStoreMode::File => fine("Store key kept", "in a file (secret_store = file)"),
        SecretStoreMode::Keyring => with(
            "Store key kept",
            "in the system keyring (secret_store = keyring)",
            Level::Fine,
            "without the desktop session (over SSH, on a console) the account cannot be opened",
        ),
        SecretStoreMode::Auto => with(
            "Store key kept",
            format!(
                "keyring or file (secret_store = {})",
                secret_store_name(facts.secret_store)
            ),
            Level::Fine,
            "the system keyring when it answers, else a file",
        ),
    });
    Section {
        title: "Desktop",
        lines,
    }
}

/// `1 item`, `12 items`.
fn count_word(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// A line of the "Caches" section for a size the store may not report: never a zero that
/// looks real.
fn size_line(label: &'static str, size: Option<u64>, why: &str) -> Line {
    match size {
        Some(bytes) => fine(label, crate::images::human_size(bytes)),
        None => with(label, "not available", Level::Note, why),
    }
}

/// What the caches take: the stores the SDK keeps, the media it has cached for the events
/// it holds, and in the browser the whole site's share of the disk. Labels stay short
/// (13 columns is what a phone's popup gives them); nothing here is "missing".
fn caches(platform: Platform, measured: &Caches) -> Section {
    use crate::images::human_size;
    let browser = platform.is_browser();
    let mut lines = Vec::new();
    if let Some(origin) = measured.browser_origin {
        lines.push(match origin {
            Measure::Pending => fine("Site storage", "measuring…"),
            Measure::Unavailable
            | Measure::Ready(StorageEstimate {
                usage: None,
                quota: None,
            }) => with(
                "Site storage",
                "not available",
                Level::Note,
                "the browser did not report an estimate",
            ),
            Measure::Ready(StorageEstimate {
                usage: Some(used),
                quota: Some(quota),
            }) => fine(
                "Site storage",
                format!("{} of {}", human_size(used), human_size(quota)),
            ),
            Measure::Ready(StorageEstimate {
                usage: Some(used),
                quota: None,
            }) => fine("Site storage", format!("{} used", human_size(used))),
            Measure::Ready(StorageEstimate {
                usage: None,
                quota: Some(quota),
            }) => fine("Site storage", format!("up to {}", human_size(quota))),
        });
    }
    if let Some(stores) = measured.stores {
        let (pending_label, label) = if browser {
            ("Media cache", "Media cache")
        } else {
            ("Stores", "Stores")
        };
        match stores {
            Measure::Pending => lines.push(fine(pending_label, "measuring…")),
            Measure::Unavailable => lines.push(with(
                label,
                "not available",
                Level::Note,
                "could not read store sizes",
            )),
            Measure::Ready(sizes) if !browser => {
                const NOT_REPORTED: &str = "not reported by the store";
                lines.push(size_line("State", sizes.state, NOT_REPORTED));
                lines.push(size_line("Crypto", sizes.crypto, NOT_REPORTED));
                lines.push(size_line("Event cache", sizes.event_cache, NOT_REPORTED));
                lines.push(size_line("Media cache", sizes.media, NOT_REPORTED));
                lines.push(size_line(
                    "Search index",
                    sizes.search_index,
                    "not created yet, or not reported by the store",
                ));
                let all = [
                    sizes.state,
                    sizes.crypto,
                    sizes.event_cache,
                    sizes.media,
                    sizes.search_index,
                ];
                if all.iter().all(Option::is_some) {
                    let total = all
                        .iter()
                        .flatten()
                        .fold(0u64, |sum, bytes| sum.saturating_add(*bytes));
                    lines.push(fine("Total", human_size(total)));
                }
            }
            Measure::Ready(sizes) => {
                lines.push(size_line(
                    "Media cache",
                    sizes.media,
                    "not reported by the store",
                ));
                let mut unmeasured = Vec::new();
                for (label, name, size) in [
                    ("State", "state", sizes.state),
                    ("Crypto", "crypto", sizes.crypto),
                    ("Event cache", "event cache", sizes.event_cache),
                ] {
                    match size {
                        Some(bytes) => lines.push(fine(label, human_size(bytes))),
                        None => unmeasured.push(name),
                    }
                }
                if !unmeasured.is_empty() {
                    lines.push(with(
                        "Other stores",
                        "cannot be measured here",
                        Level::Note,
                        &format!(
                            "the browser's storage does not tell the size of the {} store",
                            join_and(&unmeasured)
                        ),
                    ));
                }
                if let Some(bytes) = sizes.search_index {
                    lines.push(fine("Search index", human_size(bytes)));
                }
            }
        }
    }
    if let Some(media) = measured.media {
        lines.push(match media {
            Measure::Pending => fine("Cached media", "measuring…"),
            Measure::Unavailable => with(
                "Cached media",
                "not available",
                Level::Note,
                "could not measure cached media",
            ),
            Measure::Ready(found) => {
                let value = format!(
                    "{} ({})",
                    human_size(found.total_size),
                    count_word(found.total_count, "item", "items")
                );
                let parts: Vec<String> = [
                    (found.images, "image", "images"),
                    (found.videos, "video", "videos"),
                    (found.audio, "audio clip", "audio clips"),
                    (found.files, "file", "files"),
                ]
                .into_iter()
                .filter(|(usage, _, _)| usage.count > 0)
                .map(|(usage, one, many)| {
                    format!(
                        "{} ({})",
                        count_word(usage.count, one, many),
                        human_size(usage.size)
                    )
                })
                .collect();
                if parts.is_empty() {
                    fine("Cached media", value)
                } else {
                    with("Cached media", value, Level::Fine, &parts.join(", "))
                }
            }
        });
    }
    Section {
        title: "Caches",
        lines,
    }
}

fn keys_and_config(facts: &Facts) -> Section {
    let mut lines = vec![
        fine(
            "Theme",
            if facts.own_theme {
                if facts.platform.is_browser() {
                    "a theme of your own"
                } else {
                    "a file of your own"
                }
            } else {
                "built in"
            },
        ),
        fine("Key preset", facts.key_preset.clone()),
    ];
    // A file that is not TOML has no key bindings to count.
    if !facts.config_broken {
        lines.push(if facts.key_problems == 0 {
            fine("Key bindings in the config", "all understood")
        } else {
            with(
                "Key bindings in the config",
                format!("{} not understood", facts.key_problems),
                Level::Missing,
                "the log names them",
            )
        });
    }
    if !facts.unbound.is_empty() {
        lines.push(with(
            "Without a key",
            facts.unbound.join(", "),
            Level::Note,
            "the config took their keys; the command palette still has them",
        ));
    }
    lines.push(if facts.config_broken {
        with(
            "Settings in the config",
            "the file is not valid TOML",
            Level::Missing,
            "matrix-rat does not start with it until it is mended",
        )
    } else if facts.ignored_settings.is_empty() {
        fine("Settings in the config", "all understood")
    } else {
        let on = |name: &String| name == crate::config::REMOVE_PICTURE_METADATA;
        with(
            "Settings in the config",
            format!("not understood: {}", facts.ignored_settings.join(", ")),
            Level::Missing,
            if facts.ignored_settings.iter().all(on) {
                "it counts as on"
            } else if facts.ignored_settings.iter().any(on) {
                "they keep their defaults, but remove_picture_metadata counts as on"
            } else {
                "they keep their defaults"
            },
        )
    });
    Section {
        title: "Keys and config",
        lines,
    }
}

fn last_crash(note: &crate::crash::CrashNote) -> Section {
    Section {
        title: "Last crash",
        lines: vec![
            fine("Version", note.version.clone()),
            fine("Build", note.build.clone()),
            fine("Target", note.target.clone()),
            fine("Platform", note.platform_str()),
            fine("Part", note.part.as_str()),
            with(
                "Where",
                note.location.clone(),
                Level::Note,
                "saved locally only; nothing is sent automatically",
            ),
            fine("When", note.when.clone()),
        ],
    }
}

/// The doctor's popup: the report as it was when opened, and how far it is scrolled.
#[derive(Clone)]
pub struct Popup {
    /// What the report was made from, kept so a measurement that arrives later can be
    /// put in and the report made again.
    pub facts: Facts,
    /// Which opening of the doctor asked for the measurements: an answer for another
    /// is dropped.
    pub generation: u64,
    pub report: Report,
    pub lines: crate::scroll::Text,
}

/// Hand-written, like every popup's: the report quotes the environment's `TERM`.
impl std::fmt::Debug for Popup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Popup")
            .field("sections", &self.report.sections.len())
            .field("missing", &self.report.missing())
            .field("generation", &self.generation)
            .field("scroll", &self.lines.scroll)
            .finish()
    }
}

impl Popup {
    pub fn new(facts: &Facts) -> Self {
        Self::with_generation(facts.clone(), 0)
    }

    pub fn with_generation(facts: Facts, generation: u64) -> Self {
        Self {
            report: Report::new(&facts),
            facts,
            generation,
            lines: crate::scroll::Text::default(),
        }
    }

    /// Puts a measurement that arrived into the facts and makes the report again.
    pub fn update_caches(&mut self, change: impl FnOnce(&mut Caches)) {
        if let Some(caches) = self.facts.caches.as_mut() {
            change(caches);
            self.report = Report::new(&self.facts);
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

#[cfg(test)]
mod tests;
