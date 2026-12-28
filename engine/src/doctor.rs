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

/// `state`, `state and crypto`, `state, crypto and event cache`.
fn join_and(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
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
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn converting_hevc_videos_says_what_ffmpeg_can_do() {
        use crate::transcode::Found;
        let line = |facts: &Facts| {
            Report::new(facts)
                .sections
                .iter()
                .flat_map(|section| section.lines.clone())
                .find(|line| line.label == "Converting HEVC videos")
        };
        let mut facts = sample();
        let fine = line(&facts).unwrap();
        assert_eq!(
            (fine.value.as_str(), fine.level),
            ("ffmpeg with libx264", Level::Fine)
        );
        assert_eq!(fine.hint, None);
        facts.video = Some(Found::Ready { tone_map: false });
        let pale = line(&facts).unwrap();
        assert_eq!(pale.level, Level::Note);
        assert!(pale.hint.unwrap().contains("HDR"));
        // Not asked yet (the app, before the first HEVC video): fine, and says when.
        facts.video = None;
        let later = line(&facts).unwrap();
        assert_eq!((later.value.as_str(), later.level), ("ffmpeg", Level::Fine));
        assert!(
            later
                .hint
                .unwrap()
                .contains("when an HEVC video is attached")
        );
        // Without it they go as they are: optional, so a remark that says what it means.
        for (found, why) in [
            (Found::NoH264, "ffmpeg has no libx264"),
            (Found::NoFfmpeg, "ffmpeg was not found"),
        ] {
            facts.video = Some(found);
            let line = line(&facts).unwrap();
            assert_eq!(
                (line.value.as_str(), line.level),
                ("not possible", Level::Note)
            );
            assert_eq!(
                line.hint.unwrap(),
                format!("{why}: HEVC videos go as they are, and Signal Desktop may not play them")
            );
        }
        // The browser converts nothing, and says nothing of it.
        assert!(line(&Facts::nothing_here()).is_none());
    }

    #[test]
    fn transcribing_and_translating_say_what_is_set_up_and_why_not() {
        use crate::notes::{NoTranscriber, NoTranslator, TranscribeFound, TranslateFound};
        let line = |facts: &Facts, label: &str| {
            Report::new(facts)
                .sections
                .iter()
                .flat_map(|section| section.lines.clone())
                .find(|line| line.label == label)
                .unwrap()
        };
        let mut facts = sample();
        let heard = "Transcribing voice messages";
        assert_eq!(line(&facts, heard).value, "whisper-cli, with ffmpeg");
        assert_eq!(line(&facts, heard).level, Level::Fine);
        facts.transcribe = TranscribeFound::Whisper { ffmpeg: false };
        assert!(line(&facts, heard).hint.unwrap().contains("Ogg/Opus"));
        facts.transcribe = TranscribeFound::Own;
        assert_eq!(line(&facts, heard).value, "a command of your own");
        // Not installed, or no model yet: optional, so a remark.
        facts.transcribe = TranscribeFound::Not(NoTranscriber::NoProgram);
        assert_eq!(line(&facts, heard).value, "not offered");
        assert_eq!(line(&facts, heard).level, Level::Note);
        assert!(line(&facts, heard).hint.unwrap().contains("whisper-cli"));
        facts.transcribe = TranscribeFound::Not(NoTranscriber::NoModel);
        assert_eq!(line(&facts, heard).level, Level::Note);
        assert!(
            line(&facts, heard)
                .hint
                .unwrap()
                .contains("transcribe_model")
        );
        // Set, and wrong.
        for why in [
            NoTranscriber::ModelMissing,
            NoTranscriber::BadCommand,
            NoTranscriber::Missing,
        ] {
            facts.transcribe = TranscribeFound::Not(why);
            assert_eq!(line(&facts, heard).level, Level::Missing);
        }

        let read = "Translating messages";
        assert_eq!(line(&facts, read).value, "not offered");
        assert_eq!(line(&facts, read).level, Level::Note);
        facts.translate = TranslateFound::Own;
        assert_eq!(line(&facts, read).value, "a command of your own");
        assert!(
            line(&facts, read)
                .hint
                .unwrap()
                .contains("leaves this machine")
        );
        facts.translate = TranslateFound::Not(NoTranslator::Missing);
        assert_eq!(line(&facts, read).level, Level::Missing);
        assert!(
            line(&facts, read)
                .hint
                .unwrap()
                .contains("translate_command")
        );
    }

    #[test]
    fn the_audio_line_says_what_plays_and_never_the_users_command() {
        let line = |facts: &Facts| {
            Report::new(facts)
                .sections
                .iter()
                .flat_map(|section| section.lines.clone())
                .find(|line| line.label == "Playing voice messages")
                .unwrap()
        };
        let mut facts = sample();
        assert_eq!(line(&facts).value, "mpv");
        assert_eq!(line(&facts).level, Level::Fine);
        facts.audio = Audio::Known(crate::audio::Kind::Aplay);
        assert_eq!(line(&facts).value, "aplay");
        assert!(line(&facts).hint.unwrap().contains("need mpv"));
        facts.audio = Audio::Own;
        assert_eq!(line(&facts).value, "a command of your own");
        facts.audio = Audio::NoneFound;
        assert_eq!(line(&facts).level, Level::Missing);
        facts.audio = Audio::OwnMissing;
        assert!(line(&facts).hint.unwrap().contains("audio_player"));
        // Over SSH nothing plays, whatever is installed.
        facts.audio = Audio::Known(crate::audio::Kind::Mpv);
        facts.ssh = true;
        assert_eq!(line(&facts).value, "not offered");
        // The choice is told apart without the command being kept.
        assert_eq!(
            Audio::from_choice(&crate::audio::choose("no-such-player-x", None, None)),
            Audio::OwnMissing
        );
        assert_eq!(
            Audio::from_choice(&crate::audio::choose("auto", None, None)),
            Audio::NoneFound
        );
    }

    #[test]
    fn the_recording_line_says_what_was_found_or_is_missing_and_never_the_users_command() {
        use crate::audio::recorder::{Capture, Encoder, Env, Seen, choose};
        let line = |facts: &Facts| {
            Report::new(facts)
                .sections
                .iter()
                .flat_map(|section| section.lines.clone())
                .find(|line| line.label == "Recording voice messages")
                .unwrap()
        };
        let mut facts = sample();
        assert_eq!(line(&facts).value, "pw-record and opusenc");
        assert_eq!(line(&facts).level, Level::Fine);
        facts.recording = Recording::Known(Capture::FfmpegAlsa, Encoder::Ffmpeg);
        assert_eq!(line(&facts).value, "ffmpeg and ffmpeg");
        facts.recording = Recording::Own(Encoder::Ffmpeg);
        assert_eq!(line(&facts).value, "a command of your own and ffmpeg");
        facts.recording = Recording::NoMicrophone;
        assert_eq!(line(&facts).value, "not offered");
        assert_eq!(line(&facts).level, Level::Note);
        assert!(line(&facts).hint.unwrap().contains("microphone"));
        facts.recording = Recording::NoRecorder;
        assert_eq!(line(&facts).level, Level::Missing);
        assert!(line(&facts).hint.unwrap().contains("pw-record"));
        facts.recording = Recording::NoEncoder;
        assert!(line(&facts).hint.unwrap().contains("opusenc"));
        facts.recording = Recording::OwnMissing;
        assert!(line(&facts).hint.unwrap().contains("audio_recorder"));

        // The choice is told apart without the command being kept.
        let bin = std::env::temp_dir().join(format!(
            "matrix-rat-doctor-recording-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&bin).unwrap();
        for name in ["secret-recorder", "ffmpeg", "arecord"] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(bin.join(name), "").unwrap();
            std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        let microphone = Seen {
            alsa_capture: true,
            ..Seen::default()
        };
        let env = |seen: &Seen, ssh: bool| Env {
            path: Some(bin.clone().into_os_string()),
            home: None,
            seen: *seen,
            ssh,
        };
        let found = |setting: &str, seen: &Seen| {
            Recording::from_choice(&choose(setting, &env(seen, false)))
        };
        // Over SSH nothing is recorded by itself; a command of the user's own is.
        facts.recording = Recording::from_choice(&choose("auto", &env(&microphone, true)));
        assert_eq!(facts.recording, Recording::OverSsh);
        assert_eq!(line(&facts).value, "not offered");
        assert_eq!(line(&facts).level, Level::Note);
        assert!(line(&facts).hint.unwrap().contains("SSH"));
        assert_eq!(
            Recording::from_choice(&choose("secret-recorder", &env(&microphone, true))),
            Recording::Own(Encoder::Ffmpeg)
        );
        let own = found("secret-recorder --device /home/alice/mic", &Seen::default());
        assert_eq!(own, Recording::Own(Encoder::Ffmpeg));
        facts.recording = own;
        let shown = format!("{:?} {:?}", line(&facts), facts.recording);
        assert!(
            !shown.contains("secret") && !shown.contains("alice"),
            "{shown}"
        );
        assert_eq!(
            found("auto", &microphone),
            Recording::Known(Capture::Arecord, Encoder::Ffmpeg)
        );
        assert_eq!(found("auto", &Seen::default()), Recording::NoMicrophone);
        assert_eq!(
            found("no-such-recorder-x", &microphone),
            Recording::OwnMissing
        );
        assert_eq!(found("'open", &microphone), Recording::OwnMissing);
        // Without arecord, ffmpeg records from ALSA; without both, nothing does.
        std::fs::remove_file(bin.join("arecord")).unwrap();
        assert_eq!(
            found("auto", &microphone),
            Recording::Known(Capture::FfmpegAlsa, Encoder::Ffmpeg)
        );
        std::fs::remove_file(bin.join("ffmpeg")).unwrap();
        assert_eq!(found("auto", &microphone), Recording::NoRecorder);
        assert_eq!(found("secret-recorder", &microphone), Recording::NoEncoder);
        std::fs::remove_dir_all(&bin).unwrap();
    }

    #[test]
    fn the_summary_line_says_whether_catching_up_works_and_never_the_users_command() {
        let line = |facts: &Facts| {
            Report::new(facts)
                .sections
                .iter()
                .flat_map(|section| section.lines.clone())
                .find(|line| line.label == "Catching up on a room")
                .unwrap()
        };
        let mut facts = sample();
        assert_eq!(line(&facts).value, "a command of your own");
        assert_eq!(line(&facts).level, Level::Fine);
        facts.summary = Summary::NotSet;
        assert_eq!(line(&facts).value, "not offered");
        assert_eq!(line(&facts).level, Level::Note);
        facts.summary = Summary::Missing;
        assert_eq!(line(&facts).level, Level::Missing);
        assert!(line(&facts).hint.unwrap().contains("summary_command"));
        assert_eq!(
            Summary::from_choice(&crate::catchup::choose("", None, None)),
            Summary::NotSet
        );
        assert_eq!(
            Summary::from_choice(&crate::catchup::choose(
                "no-such-program-x --key=1",
                None,
                None
            )),
            Summary::Missing
        );
    }

    fn kitty_desktop() -> Facts {
        sample()
    }

    fn line<'a>(report: &'a Report, label: &str) -> &'a Line {
        report
            .sections
            .iter()
            .flat_map(|section| &section.lines)
            .find(|line| line.label == label)
            .unwrap_or_else(|| panic!("no line {label}"))
    }

    fn has_line(report: &Report, label: &str) -> bool {
        report
            .sections
            .iter()
            .flat_map(|section| &section.lines)
            .any(|line| line.label == label)
    }

    #[test]
    fn a_well_equipped_desktop_has_nothing_missing() {
        let report = Report::new(&kitty_desktop());
        assert_eq!(report.missing(), 0, "{}", report.as_text());
        assert_eq!(
            line(&report, "Shown as").value,
            "real pictures (kitty graphics)"
        );
        assert_eq!(line(&report, "Notifications").value, "desktop service");
        assert_eq!(line(&report, "TERM_PROGRAM").value, "not set");
        let text = report.as_text();
        assert!(
            text.starts_with("Terminal\n  matrix-rat: 1.2.3\n"),
            "{text}"
        );
        assert!(text.contains("\n\nPictures\n"), "{text}");
    }

    #[test]
    fn blocks_say_why() {
        let mut facts = kitty_desktop();
        facts.graphics = Some(Graphics::halfblocks());
        let why = |facts: &Facts| line(&Report::new(facts), "Shown as").hint.clone().unwrap();
        assert!(why(&facts).contains("did not offer"));
        facts.placeholders_broken = true;
        assert!(why(&facts).contains("not reliable"));
        facts.multiplexer = true;
        assert!(why(&facts).contains("tmux"));
        facts.image_mode = ImageMode::Halfblocks;
        assert!(why(&facts).contains("settings"));
        facts.image_mode = ImageMode::Off;
        facts.graphics = Some(Graphics::off());
        let report = Report::new(&facts);
        assert_eq!(line(&report, "Shown as").value, "not shown");
        // No pictures, no cell size to speak of.
        assert!(!has_line(&report, "Cell size"));
    }

    #[test]
    fn what_is_missing_is_marked_and_says_what_to_install() {
        let mut facts = kitty_desktop();
        facts.wl_paste = false;
        facts.opener = false;
        facts.key_problems = 2;
        facts.ignored_settings = vec!["mouse".to_owned()];
        let report = Report::new(&facts);
        assert_eq!(report.missing(), 4, "{}", report.as_text());
        assert_eq!(
            line(&report, "Pasting a picture").hint.as_deref(),
            Some("install wl-clipboard")
        );
        assert!(
            report
                .as_text()
                .contains("! Settings in the config: not understood: mouse")
        );
        // What a wrong value does is said, also of the one setting that is on then.
        let hint = |settings: &[&str]| {
            let mut facts = kitty_desktop();
            facts.ignored_settings = settings.iter().map(|&name| name.to_owned()).collect();
            line(&Report::new(&facts), "Settings in the config")
                .hint
                .clone()
        };
        assert_eq!(
            hint(&["mouse"]).as_deref(),
            Some("they keep their defaults")
        );
        assert_eq!(
            hint(&["remove_picture_metadata"]).as_deref(),
            Some("it counts as on")
        );
        assert_eq!(
            hint(&["mouse", "remove_picture_metadata"]).as_deref(),
            Some("they keep their defaults, but remove_picture_metadata counts as on")
        );
        // X11 only, with its tool.
        facts.wayland = false;
        facts.x11 = true;
        facts.xclip = true;
        assert_eq!(
            line(&Report::new(&facts), "Pasting a picture").value,
            "xclip"
        );
    }

    #[test]
    fn a_config_that_is_not_toml_is_named_and_its_keys_are_not_counted() {
        let mut facts = kitty_desktop();
        facts.config_broken = true;
        let report = Report::new(&facts);
        assert_eq!(report.missing(), 1, "{}", report.as_text());
        assert_eq!(
            line(&report, "Settings in the config").value,
            "the file is not valid TOML"
        );
        assert!(!has_line(&report, "Key bindings in the config"));
    }

    #[test]
    fn over_ssh_notifications_go_through_the_terminal_and_say_so() {
        let mut facts = kitty_desktop();
        facts.ssh = true;
        let report = Report::new(&facts);
        let notifications = line(&report, "Notifications");
        assert_eq!(notifications.value, "through the terminal");
        assert!(notifications.hint.as_deref().unwrap().contains("SSH"));
        // Asked for by name without a bus: that cannot work.
        facts.ssh = false;
        facts.session_bus = false;
        facts.notifications = NotifyMode::Desktop;
        assert_eq!(
            line(&Report::new(&facts), "Notifications").level,
            Level::Missing
        );
    }

    #[test]
    fn whether_big_emoji_are_drawn_is_said_and_why_not() {
        let mut facts = kitty_desktop();
        facts.text_sizing = Some(true);
        let report = Report::new(&facts);
        assert_eq!(
            line(&report, "Big emoji").value,
            "drawn (kitty's text sizing)"
        );
        // Not in this terminal: a note, nothing is missing for it.
        facts.text_sizing = Some(false);
        facts.multiplexer = false;
        let report = Report::new(&facts);
        let sizing = line(&report, "Big emoji");
        assert_eq!(
            (sizing.value.as_str(), sizing.level),
            ("not drawn", Level::Note)
        );
        assert!(sizing.hint.as_deref().unwrap().contains("this terminal"));
        facts.multiplexer = true;
        let report = Report::new(&facts);
        let sizing = line(&report, "Big emoji");
        assert!(sizing.hint.as_deref().unwrap().contains("tmux"));
        // The page draws them in the browser.
        facts.platform = Platform::Browser;
        assert!(!has_line(&Report::new(&facts), "Big emoji"));
    }

    #[test]
    fn whether_gifs_play_is_said_where_real_pictures_are_shown() {
        let mut facts = kitty_desktop();
        let kitty = |animate| crate::images::Graphics {
            protocol: Some(crate::images::Protocol::Kitty {
                compress: true,
                animate,
            }),
            font: (9, 18),
        };
        facts.graphics = Some(kitty(true));
        assert_eq!(line(&Report::new(&facts), "GIFs").value, "play in the chat");
        // An older Ghostty, or WezTerm.
        facts.graphics = Some(kitty(false));
        let report = Report::new(&facts);
        let gifs = line(&report, "GIFs");
        assert_eq!(
            (gifs.value.as_str(), gifs.level),
            ("stand still", Level::Note)
        );
        assert!(gifs.hint.as_deref().unwrap().contains("Ghostty 1.4"));
        // Half blocks have a line that says why.
        facts.graphics = Some(crate::images::Graphics::halfblocks());
        assert!(!has_line(&Report::new(&facts), "GIFs"));
    }

    #[test]
    fn what_the_terminal_was_not_asked_says_so() {
        let mut facts = kitty_desktop();
        facts.size = None;
        facts.keyboard_enhanced = None;
        facts.text_sizing = None;
        facts.graphics = None;
        facts.focus_reports = None;
        let report = Report::new(&facts);
        assert_eq!(line(&report, "Keyboard").value, "not asked");
        assert_eq!(line(&report, "Big emoji").value, "not asked");
        assert_eq!(line(&report, "Shown as").value, "not asked");
        assert_eq!(line(&report, "Size").value, "not known");
        assert!(!has_line(&report, "Cell size"));
        assert!(!has_line(&report, "Window focus reports"));
        // Nothing is missing for that: it was only not looked at.
        assert_eq!(report.missing(), 0);
    }

    #[test]
    fn a_basic_keyboard_is_told_with_the_keys_that_are_bound() {
        for (keys, says) in [
            (
                "",
                "Shift-Enter cannot be told from Enter here; Alt-Enter makes a new line",
            ),
            (
                "newline = [\"ctrl-n\", \"shift-enter\"]",
                "Shift-Enter cannot be told from Enter here; Ctrl-N makes a new line",
            ),
            (
                "newline = \"shift-enter\"",
                "Shift-Enter cannot be told from Enter here; Line break in the command palette \
                 makes a new line",
            ),
            (
                "newline = \"ctrl-n\"",
                "Enter with Shift or Ctrl comes as Enter here; Ctrl-N makes a new line",
            ),
            // The other way round it is the sending that takes a key which is not told.
            (
                "newline = \"enter\"\nsend = \"ctrl-enter\"",
                "Ctrl-Enter cannot be told from Enter here; Enter makes a new line",
            ),
            // With Alt it comes as something else, and what sends just as Enter loses nothing.
            (
                "newline = [\"alt-shift-enter\", \"f9\"]\nsend = [\"enter\", \"ctrl-enter\"]",
                "Enter with Shift or Ctrl comes as Enter here; F9 makes a new line",
            ),
        ] {
            let config = Config::parse(&format!("[keys.composer]\n{keys}\n")).unwrap();
            let (keymap, problems) = Keymap::from_config(&config);
            assert!(problems.is_empty(), "{keys}: {problems:?}");
            let mut facts = kitty_desktop();
            facts.enter_here = enter_here(&keymap);
            facts.keyboard_enhanced = Some(false);
            let report = Report::new(&facts);
            let keyboard = line(&report, "Keyboard");
            assert_eq!(keyboard.hint.as_deref(), Some(says), "{keys}");
            assert_eq!(keyboard.level, Level::Note);
        }
    }

    #[test]
    fn values_from_the_environment_are_cleaned_and_cut() {
        let mut facts = kitty_desktop();
        facts.term = format!("evil\x1b[31m{}", "x".repeat(100));
        let report = Report::new(&facts);
        let term = &line(&report, "TERM").value;
        assert!(
            !term.contains('\x1b') && term.chars().count() <= 41,
            "{term}"
        );
    }

    #[test]
    fn the_secret_store_is_named_by_its_setting() {
        let mut facts = kitty_desktop();
        for (mode, name) in [
            (SecretStoreMode::File, "secret_store = file"),
            (SecretStoreMode::Keyring, "secret_store = keyring"),
            (SecretStoreMode::Auto, "secret_store = auto"),
        ] {
            facts.secret_store = mode;
            let report = Report::new(&facts);
            let value = &line(&report, "Store key kept").value;
            assert!(value.contains(name), "{value}");
        }
    }

    #[test]
    fn actions_that_lost_their_key_are_listed_and_those_without_one_by_design_are_not() {
        let keymap = Keymap::default();
        assert_eq!(unbound(&keymap), Vec::<&str>::new());
        // `mark_all_read` has no key in the preset: not worth naming. `reply` lost its.
        let config =
            Config::parse("[keys.timeline]\nreply = \"none\"\n[keys.global]\nsearch = []\n")
                .unwrap();
        let (keymap, problems) = Keymap::from_config(&config);
        assert!(problems.is_empty(), "{problems:?}");
        let lost = unbound(&keymap);
        assert_eq!(lost, ["Find in this room", "Reply to selected message"]);
        let mut facts = kitty_desktop();
        facts.unbound = lost;
        let report = Report::new(&facts);
        let without = line(&report, "Without a key");
        assert_eq!(without.level, Level::Note);
        assert!(without.value.contains("Reply to selected message"));
    }

    #[test]
    fn the_popup_scrolls_and_its_debug_output_quotes_nothing() {
        let mut facts = kitty_desktop();
        facts.term = "private-terminal-name".to_owned();
        let mut popup = Popup::new(&facts);
        popup.lines.wheel(-3);
        assert_eq!(popup.lines.scroll, 0);
        popup.lines.wheel(5);
        assert_eq!(popup.lines.scroll, 5);
        let debug = format!("{popup:?}");
        assert!(!debug.contains("private"), "{debug}");
    }

    // --- The caches (docs/developers/WEB-PHASE-3.md, B4) -----------------------------------------

    fn with_caches(platform: Platform, caches: Caches) -> Report {
        let mut facts = sample();
        facts.platform = platform;
        facts.caches = Some(caches);
        Report::new(&facts)
    }

    fn lines_of<'a>(report: &'a Report, title: &str) -> &'a [Line] {
        &report
            .sections
            .iter()
            .find(|section| section.title == title)
            .unwrap_or_else(|| panic!("no section {title}"))
            .lines
    }

    fn value_of(report: &Report, label: &str) -> String {
        line(report, label).value.clone()
    }

    const NONE: Caches = Caches {
        stores: None,
        media: None,
        browser_origin: None,
    };

    #[test]
    fn nothing_measured_has_no_caches_section_and_the_command_line_stays_as_it_was() {
        let report = Report::new(&sample());
        assert!(report.sections.iter().all(|s| s.title != "Caches"));
        let titles: Vec<_> = report.sections.iter().map(|s| s.title).collect();
        assert_eq!(
            titles,
            ["Terminal", "Pictures", "Desktop", "Keys and config"]
        );
        // A measurement that was not asked for adds nothing either.
        let report = with_caches(Platform::Terminal, NONE);
        assert!(lines_of(&report, "Caches").is_empty());
    }

    #[test]
    fn the_terminal_shows_all_five_sizes_and_their_total() {
        let sizes = StoreSizes {
            state: Some(2_400_000),
            crypto: Some(180_000),
            event_cache: Some(15_000_000),
            media: Some(1_200_000_000),
            search_index: Some(90_000),
        };
        let report = with_caches(
            Platform::Terminal,
            Caches {
                stores: Some(Measure::Ready(sizes)),
                ..NONE
            },
        );
        let titles: Vec<_> = report.sections.iter().map(|s| s.title).collect();
        assert_eq!(
            titles,
            [
                "Terminal",
                "Pictures",
                "Desktop",
                "Caches",
                "Keys and config"
            ]
        );
        assert_eq!(value_of(&report, "State"), "2.4 MB");
        assert_eq!(value_of(&report, "Crypto"), "180 kB");
        assert_eq!(value_of(&report, "Event cache"), "15 MB");
        assert_eq!(value_of(&report, "Media cache"), "1.2 GB");
        assert_eq!(value_of(&report, "Search index"), "90 kB");
        assert_eq!(value_of(&report, "Total"), "1.2 GB");
        assert_eq!(report.missing(), 0);
    }

    #[test]
    fn a_size_the_store_did_not_report_is_not_a_zero() {
        let sizes = StoreSizes {
            state: Some(5_000),
            crypto: Some(6_000),
            event_cache: None,
            media: Some(7_000),
            search_index: None,
        };
        let report = with_caches(
            Platform::Terminal,
            Caches {
                stores: Some(Measure::Ready(sizes)),
                ..NONE
            },
        );
        assert_eq!(value_of(&report, "Event cache"), "not available");
        assert_eq!(value_of(&report, "Search index"), "not available");
        assert_eq!(line(&report, "Event cache").level, Level::Note);
        assert!(
            report
                .sections
                .iter()
                .flat_map(|s| &s.lines)
                .all(|l| l.label != "Total")
        );
        assert!(!report.as_text().contains("0 B"), "{}", report.as_text());
        assert_eq!(report.missing(), 0);
    }

    #[test]
    fn a_measurement_under_way_or_lost_says_so() {
        let pending = with_caches(
            Platform::Terminal,
            Caches {
                stores: Some(Measure::Pending),
                media: Some(Measure::Pending),
                browser_origin: None,
            },
        );
        assert_eq!(value_of(&pending, "Stores"), "measuring…");
        assert_eq!(value_of(&pending, "Cached media"), "measuring…");
        let lost = with_caches(
            Platform::Terminal,
            Caches {
                stores: Some(Measure::Unavailable),
                media: Some(Measure::Unavailable),
                browser_origin: None,
            },
        );
        assert_eq!(value_of(&lost, "Stores"), "not available");
        assert_eq!(value_of(&lost, "Cached media"), "not available");
        assert_eq!(lost.missing(), 0);
        // In the browser the stores' line is the media cache's.
        let browser = with_caches(
            Platform::Browser,
            Caches {
                stores: Some(Measure::Pending),
                ..NONE
            },
        );
        assert_eq!(value_of(&browser, "Media cache"), "measuring…");
    }

    #[test]
    fn the_browser_shows_the_media_cache_and_says_what_it_cannot_measure() {
        let sizes = StoreSizes {
            media: Some(3_400_000),
            ..StoreSizes::default()
        };
        let report = with_caches(
            Platform::Browser,
            Caches {
                stores: Some(Measure::Ready(sizes)),
                ..NONE
            },
        );
        let titles: Vec<_> = report.sections.iter().map(|s| s.title).collect();
        assert_eq!(titles, ["Browser", "Caches", "Keys and config"]);
        assert_eq!(value_of(&report, "Media cache"), "3.4 MB");
        let other = line(&report, "Other stores");
        assert_eq!(other.value, "cannot be measured here");
        let hint = other.hint.as_deref().unwrap();
        assert!(hint.contains("state, crypto and event cache"), "{hint}");
        let text = report.as_text();
        assert!(!text.contains("0 B"), "{text}");
        assert!(
            report
                .sections
                .iter()
                .flat_map(|s| &s.lines)
                .all(|l| l.label != "State")
        );
        assert_eq!(report.missing(), 0);
        // No media size either: said, not zero.
        let report = with_caches(
            Platform::Browser,
            Caches {
                stores: Some(Measure::Ready(StoreSizes::default())),
                ..NONE
            },
        );
        assert_eq!(value_of(&report, "Media cache"), "not available");
        // N4: browser doctor surfaces video playback and voice recording capabilities
        // without reporting any missing desktop tool.
        let mut cap_facts = Facts::nothing_here();
        cap_facts.browser_video = Some(
            crate::video::Formats::default()
                .with(crate::video::Format::Mp4, true)
                .with(crate::video::Format::Webm, true),
        );
        cap_facts.browser_voice = BrowserVoice::Off;
        let cap_report = Report::new(&cap_facts);
        assert_eq!(value_of(&cap_report, "Videos"), "in the page (MP4, WebM)");
        assert_eq!(value_of(&cap_report, "Voice recording"), "off");
        assert_eq!(cap_report.missing(), 0);
        cap_facts.browser_voice = BrowserVoice::On;
        assert_eq!(
            value_of(&Report::new(&cap_facts), "Voice recording"),
            "on (WebM/Opus -> Ogg/Opus)"
        );
        cap_facts.browser_video = Some(crate::video::Formats::default());
        cap_facts.browser_voice = BrowserVoice::Unsupported;
        let unsup_report = Report::new(&cap_facts);
        assert_eq!(value_of(&unsup_report, "Videos"), "not available");
        assert_eq!(value_of(&unsup_report, "Voice recording"), "not available");
        assert_eq!(unsup_report.missing(), 0);
        // Notifications when closed: a line in the browser only where the app gives
        // one, with what to do or why not.
        assert!(
            unsup_report
                .sections
                .iter()
                .flat_map(|section| &section.lines)
                .all(|line| line.label != "Notifications when closed")
        );
        cap_facts.browser_push = Some(BrowserPush {
            value: "not offered",
            hint: Some("your server offers no push for this app"),
        });
        let push_report = Report::new(&cap_facts);
        let push = line(&push_report, "Notifications when closed");
        assert_eq!(push.value, "not offered");
        assert_eq!(
            push.hint.as_deref(),
            Some("your server offers no push for this app")
        );
        assert_eq!(push_report.missing(), 0);
        cap_facts.browser_push = Some(BrowserPush {
            value: "on",
            hint: None,
        });
        let push_report = Report::new(&cap_facts);
        assert_eq!(
            line(&push_report, "Notifications when closed").level,
            Level::Fine
        );
        // A store that does tell its size is shown, and not named as unmeasured.
        let report = with_caches(
            Platform::Browser,
            Caches {
                stores: Some(Measure::Ready(StoreSizes {
                    state: Some(1_500),
                    media: Some(0),
                    ..StoreSizes::default()
                })),
                ..NONE
            },
        );
        assert_eq!(value_of(&report, "State"), "1.5 kB");
        assert_eq!(value_of(&report, "Media cache"), "0 B");
        assert!(
            line(&report, "Other stores")
                .hint
                .as_deref()
                .unwrap()
                .contains("crypto and event cache")
        );
    }

    #[test]
    fn the_sites_storage_is_the_browsers_estimate() {
        let site = |origin| {
            value_of(
                &with_caches(
                    Platform::Browser,
                    Caches {
                        browser_origin: Some(origin),
                        ..NONE
                    },
                ),
                "Site storage",
            )
        };
        let estimate = |usage, quota| Measure::Ready(StorageEstimate { usage, quota });
        assert_eq!(site(Measure::Pending), "measuring…");
        assert_eq!(site(Measure::Unavailable), "not available");
        assert_eq!(site(estimate(None, None)), "not available");
        assert_eq!(
            site(estimate(Some(25_000_000), Some(60_000_000_000))),
            "25 MB of 60 GB"
        );
        assert_eq!(site(estimate(Some(1_200), None)), "1.2 kB used");
        assert_eq!(site(estimate(None, Some(2_000_000))), "up to 2.0 MB");
    }

    #[test]
    fn the_cached_media_says_how_many_and_how_big_without_a_name() {
        let media = |metrics| {
            line(
                &with_caches(
                    Platform::Terminal,
                    Caches {
                        media: Some(Measure::Ready(metrics)),
                        ..NONE
                    },
                ),
                "Cached media",
            )
            .clone()
        };
        let none = media(MediaCacheMetrics::default());
        assert_eq!(none.value, "0 B (0 items)");
        assert_eq!(none.hint, None);
        let one = media(MediaCacheMetrics {
            total_count: 1,
            total_size: 42_000,
            images: MediaKindUsage {
                count: 1,
                size: 42_000,
            },
            ..MediaCacheMetrics::default()
        });
        assert_eq!(one.value, "42 kB (1 item)");
        assert_eq!(one.hint.as_deref(), Some("1 image (42 kB)"));
        let many = media(MediaCacheMetrics {
            total_count: 12,
            total_size: 1_400_000,
            images: MediaKindUsage {
                count: 9,
                size: 900_000,
            },
            videos: MediaKindUsage {
                count: 1,
                size: 400_000,
            },
            audio: MediaKindUsage::default(),
            files: MediaKindUsage {
                count: 2,
                size: 100_000,
            },
        });
        assert_eq!(many.value, "1.4 MB (12 items)");
        assert_eq!(
            many.hint.as_deref(),
            Some("9 images (900 kB), 1 video (400 kB), 2 files (100 kB)")
        );
    }

    #[test]
    fn the_caches_leave_nothing_private_in_debug_output() {
        let caches = Caches {
            stores: Some(Measure::Ready(StoreSizes {
                state: Some(1),
                crypto: Some(2),
                event_cache: None,
                media: Some(4),
                search_index: None,
            })),
            media: Some(Measure::Ready(MediaCacheMetrics::default())),
            browser_origin: Some(Measure::Pending),
        };
        let mut facts = kitty_desktop();
        facts.term = "private-terminal-name".to_owned();
        facts.caches = Some(caches);
        let popup = Popup::with_generation(facts, 3);
        let shown = format!("{caches:?} {popup:?}");
        assert!(!shown.contains("private"), "{shown}");
        assert!(shown.contains("generation: 3"), "{shown}");
        // A measurement that arrives is put in and the report made again.
        let mut popup = popup;
        popup.update_caches(|c| c.browser_origin = Some(Measure::Unavailable));
        assert_eq!(value_of(&popup.report, "Site storage"), "not available");
    }

    #[test]
    fn doctor_report_includes_preview_commit_when_present() {
        let mut facts = Facts::nothing_here();
        facts.preview = Some("1a2b3c4".to_owned());
        let text = Report::new(&facts).as_text();
        assert!(
            text.contains(&format!("matrix-rat: {} · preview 1a2b3c4", facts.version)),
            "{text}"
        );
    }
}
