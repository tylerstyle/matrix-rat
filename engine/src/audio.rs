//! Voice messages and audio, played by a program the system already has.
//!
//! No audio library is linked, which keeps the binary and the Nix package free of ALSA
//! and PipeWire: `mpv`, `ffplay`, `pw-play`, `paplay` or `aplay`, or a command the user
//! names in `audio_player`, is started as a child process on a private copy of the
//! file. With mpv its control socket gives the real position, pause and seek; with the
//! others the position is a clock started with the player. The end is always the
//! player's exit.
//!
//! This file holds the pure parts: the players and their arguments, what the app and a
//! running player tell each other, and how a length, a waveform and a position are
//! shown. [`find`] looks for the player on this machine, [`temp`] keeps the files and
//! sockets, [`ipc`] holds what is said to mpv and read from it, [`play`] runs the
//! player. [`recorder`] chooses the programs a voice message is recorded with.
//!
//! In the browser the page's own audio element plays (the web shell's `audio_dom`): it is
//! handed the sound's bytes ([`Fetched::Bytes`]) and answers with the same
//! [`PlayerEvent`]s as a player here, and [`formats`] says what it can play.

#[cfg(not(target_family = "wasm"))]
mod child;
#[cfg(not(target_family = "wasm"))]
mod find;
mod formats;
#[cfg(not(target_family = "wasm"))]
mod ipc;
#[cfg(not(target_family = "wasm"))]
mod play;
pub mod record;
pub mod recorder;
#[cfg(not(target_family = "wasm"))]
mod temp;
pub mod webm_opus;

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;

#[cfg(not(target_family = "wasm"))]
pub use child::hold_programs;
#[cfg(all(test, not(target_family = "wasm")))]
pub(crate) use child::tests::becomes;
#[cfg(not(target_family = "wasm"))]
pub(crate) use child::{Group, Holds, PROGRAMS, READ_GRACE, read_bounded};
#[cfg(test)]
pub use find::choose;
#[cfg(not(target_family = "wasm"))]
pub use find::choose_here;
#[cfg(not(target_family = "wasm"))]
pub(crate) use find::{find_on_path, is_executable};
pub use formats::{Format, Formats};
#[cfg(not(target_family = "wasm"))]
pub use play::run;
#[cfg(not(target_family = "wasm"))]
pub(crate) use temp::random_hex;
#[cfg(not(target_family = "wasm"))]
pub use temp::{private_dir, remove_leftovers, socket_path};

/// The largest file played here: the size at which saving asks first. A larger one is
/// saved (`s`) and played elsewhere.
pub const MAX_FILE: u64 = crate::files::LARGE_FILE;
/// A stated length beyond this is not believed.
pub const MAX_DURATION: Duration = Duration::from_secs(24 * 60 * 60);
/// The most loudness values kept of a sender's waveform.
pub const MAX_WAVEFORM: usize = 256;
/// The loudest value of a waveform (MSC3246: 0 to 1024).
pub const MAX_AMPLITUDE: u16 = 1024;
/// The most bars a waveform is drawn with.
pub const WAVE_BARS: usize = 24;
/// How far the seek keys jump, in seconds.
pub const SEEK_SECONDS: i32 = 5;

/// Playback speed for voice and audio messages (`audio_speed` setting).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaybackSpeed {
    #[default]
    X1,
    X1_25,
    X1_5,
    X2,
}

impl PlaybackSpeed {
    pub const ALL: [Self; 4] = [Self::X1, Self::X1_25, Self::X1_5, Self::X2];

    /// Multiplier for playback engines (`HTMLMediaElement.playbackRate`, elapsed estimate).
    pub fn factor(self) -> f64 {
        match self {
            Self::X1 => 1.0,
            Self::X1_25 => 1.25,
            Self::X1_5 => 1.5,
            Self::X2 => 2.0,
        }
    }

    /// Value persisted in `config.toml` / browser storage.
    pub fn name(self) -> &'static str {
        match self {
            Self::X1 => "1x",
            Self::X1_25 => "1.25x",
            Self::X1_5 => "1.5x",
            Self::X2 => "2x",
        }
    }

    /// Label shown on the audio bar, palette, and Settings.
    pub fn label(self) -> &'static str {
        match self {
            Self::X1 => "1×",
            Self::X1_25 => "1.25×",
            Self::X1_5 => "1.5×",
            Self::X2 => "2×",
        }
    }

    /// Numeric string for mpv `--speed=` and IPC `set_property speed`.
    pub fn mpv_value(self) -> &'static str {
        match self {
            Self::X1 => "1",
            Self::X1_25 => "1.25",
            Self::X1_5 => "1.5",
            Self::X2 => "2",
        }
    }

    /// Numeric string for ffplay `-af atempo=`.
    pub fn atempo_value(self) -> &'static str {
        match self {
            Self::X1 => "1.0",
            Self::X1_25 => "1.25",
            Self::X1_5 => "1.5",
            Self::X2 => "2.0",
        }
    }

    /// Next speed in the cycle (`1× → 1.25× → 1.5× → 2× → 1×`).
    pub fn next(self) -> Self {
        self.step(1)
    }

    /// Steps forward or backward round the four speeds.
    pub fn step(self, delta: isize) -> Self {
        let at = Self::ALL.iter().position(|s| *s == self).unwrap_or(0) as isize;
        Self::ALL[(at + delta).rem_euclid(Self::ALL.len() as isize) as usize]
    }

    /// Parses a speed written in config (`"1x"`, `"1.25x"`, `"1.5×"`, `"2"`, etc.).
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let core = trimmed
            .strip_suffix(['x', 'X', '×'])
            .unwrap_or(trimmed)
            .trim();
        match core {
            "1" | "1.0" => Some(Self::X1),
            "1.25" => Some(Self::X1_25),
            "1.5" | "1.50" => Some(Self::X1_5),
            "2" | "2.0" => Some(Self::X2),
            _ => None,
        }
    }
}

impl<'de> serde::Deserialize<'de> for PlaybackSpeed {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct Visitor;

        impl serde::de::Visitor<'_> for Visitor {
            type Value = PlaybackSpeed;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("one of \"1x\", \"1.25x\", \"1.5x\", \"2x\"")
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                PlaybackSpeed::parse(v)
                    .ok_or_else(|| E::invalid_value(serde::de::Unexpected::Str(v), &self))
            }

            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                match v {
                    1 => Ok(PlaybackSpeed::X1),
                    2 => Ok(PlaybackSpeed::X2),
                    _ => Err(E::invalid_value(serde::de::Unexpected::Signed(v), &self)),
                }
            }

            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                match v {
                    1 => Ok(PlaybackSpeed::X1),
                    2 => Ok(PlaybackSpeed::X2),
                    _ => Err(E::invalid_value(serde::de::Unexpected::Unsigned(v), &self)),
                }
            }

            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Self::Value, E> {
                if v == 1.0 {
                    Ok(PlaybackSpeed::X1)
                } else if v == 1.25 {
                    Ok(PlaybackSpeed::X1_25)
                } else if v == 1.5 {
                    Ok(PlaybackSpeed::X1_5)
                } else if v == 2.0 {
                    Ok(PlaybackSpeed::X2)
                } else {
                    Err(E::invalid_value(serde::de::Unexpected::Float(v), &self))
                }
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

/// How (or whether) a player applies playback speed changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeedSupport {
    /// Applies immediately while playing (mpv, browser).
    Live,
    /// Applies from the next play (ffplay).
    NextPlay,
    /// Player cannot change playback speed (paplay, pw-play, aplay, unknown custom).
    Unsupported,
}

/// The browser has no folder a sound could be played from: it is handed the bytes
/// ([`Fetched::Bytes`]) instead.
#[cfg(target_family = "wasm")]
impl TempAudio {
    pub fn create(_dir: &Path, _mime: Option<&str>, _bytes: &[u8]) -> std::io::Result<Self> {
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
    }
}

/// The players `"auto"` knows, in the order it looks for them; `Other` is any other
/// program the user named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Mpv,
    Ffplay,
    PwPlay,
    Paplay,
    Aplay,
    Other,
}

impl Kind {
    pub const KNOWN: [Kind; 5] = [
        Kind::Mpv,
        Kind::Ffplay,
        Kind::PwPlay,
        Kind::Paplay,
        Kind::Aplay,
    ];

    /// The name of its program; empty for `Other`.
    pub fn program(self) -> &'static str {
        match self {
            Kind::Mpv => "mpv",
            Kind::Ffplay => "ffplay",
            Kind::PwPlay => "pw-play",
            Kind::Paplay => "paplay",
            Kind::Aplay => "aplay",
            Kind::Other => "",
        }
    }

    /// What a player found by `"auto"` is started with: no window, nothing on the
    /// terminal, nothing remembered about the file, and an end when the sound ends.
    fn quiet_args(self) -> &'static [&'static str] {
        match self {
            Kind::Mpv => &[
                "--no-video",
                "--force-window=no",
                "--audio-display=no",
                "--no-terminal",
                "--really-quiet",
                "--idle=no",
                "--keep-open=no",
                "--save-position-on-quit=no",
                "--resume-playback=no",
            ],
            Kind::Ffplay => &["-nodisp", "-autoexit", "-loglevel", "quiet"],
            Kind::Aplay => &["-q"],
            Kind::PwPlay | Kind::Paplay | Kind::Other => &[],
        }
    }
}

/// A program that plays a file given as its last argument.
#[derive(Clone, PartialEq, Eq)]
pub struct Player {
    kind: Kind,
    program: PathBuf,
    /// The user's own arguments (from the setting); empty for one `"auto"` found.
    args: Vec<String>,
    /// Named in the setting, not found by `"auto"`: started with the user's arguments
    /// only.
    custom: bool,
}

/// Hand-written: a command of the user's can name their own files.
impl fmt::Debug for Player {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Player({:?}, custom: {})", self.kind, self.custom)
    }
}

impl Player {
    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// The position, pause and seek come from the player itself (mpv's socket).
    pub fn controllable(&self) -> bool {
        self.kind == Kind::Mpv
    }

    /// Whether this player supports playback speed, and whether it applies live.
    pub fn speed_support(&self) -> SpeedSupport {
        match self.kind {
            Kind::Mpv => SpeedSupport::Live,
            Kind::Ffplay => SpeedSupport::NextPlay,
            Kind::PwPlay | Kind::Paplay | Kind::Aplay | Kind::Other => SpeedSupport::Unsupported,
        }
    }

    /// The name of its program, for the settings.
    pub fn name(&self) -> String {
        self.program
            .file_name()
            .map(|name| crate::text::sanitize_line(&name.to_string_lossy()))
            .unwrap_or_default()
    }

    /// The speed that [`Player::argv`] actually applies for `speed` on this player
    /// (for `started_speed` clock scaling and bar display).
    pub fn applied_speed(&self, speed: PlaybackSpeed) -> PlaybackSpeed {
        match self.kind {
            Kind::Mpv => speed,
            Kind::Ffplay => {
                if speed == PlaybackSpeed::X1 {
                    return PlaybackSpeed::X1;
                }
                let args: &[String] = if self.custom { &self.args } else { &[] };
                match args.iter().rposition(|a| a == "-af") {
                    Some(i) if i + 1 >= args.len() => PlaybackSpeed::X1,
                    _ => speed,
                }
            }
            Kind::PwPlay | Kind::Paplay | Kind::Aplay | Kind::Other => PlaybackSpeed::X1,
        }
    }

    /// The program, its arguments (the file last), and the speed actually applied.
    /// `socket`: where mpv opens its control socket (left out for other players).
    /// `mpv` always receives `--access-references=no`, `--ytdl=no`, `--autoload-files=no`,
    /// and `--speed=<v>` after any user arguments (overriding user config or custom flags).
    /// `ffplay` receives `-protocol_whitelist file` (unless already the last whitelist)
    /// and appends `,atempo=<v>` to the last user `-af` (or adds `-af atempo=<v>`) when
    /// not `1×`. No shell is involved.
    pub fn argv(
        &self,
        file: &Path,
        socket: Option<&Path>,
        speed: PlaybackSpeed,
    ) -> (PathBuf, Vec<OsString>, PlaybackSpeed) {
        let mut args: Vec<OsString> = if self.custom {
            self.args.iter().map(OsString::from).collect()
        } else {
            self.kind.quiet_args().iter().map(OsString::from).collect()
        };
        let mut applied = PlaybackSpeed::X1;
        if self.kind == Kind::Mpv {
            args.push(OsString::from("--access-references=no"));
            args.push(OsString::from("--ytdl=no"));
            args.push(OsString::from("--autoload-files=no"));
            if let Some(socket) = socket {
                let mut arg = OsString::from("--input-ipc-server=");
                arg.push(socket);
                args.push(arg);
            }
            args.push(OsString::from(format!("--speed={}", speed.mpv_value())));
            applied = speed;
        } else if self.kind == Kind::Ffplay {
            let trailing_bare_af = matches!(
                args.iter().rposition(|arg| arg == "-af"),
                Some(i) if i + 1 == args.len()
            );
            if speed != PlaybackSpeed::X1 {
                let filter = format!("atempo={}", speed.atempo_value());
                if let Some(last_af) = args.iter().rposition(|arg| arg == "-af") {
                    if let Some(val) = args.get_mut(last_af + 1) {
                        if val.is_empty() {
                            *val = OsString::from(filter);
                        } else {
                            val.push(",");
                            val.push(filter);
                        }
                        applied = speed;
                    }
                } else {
                    args.push(OsString::from("-af"));
                    args.push(OsString::from(filter));
                    applied = speed;
                }
            }
            if !ends_with_file_protocol_whitelist(&args) {
                if trailing_bare_af {
                    let at = args.len() - 1;
                    args.insert(at, OsString::from("file"));
                    args.insert(at, OsString::from("-protocol_whitelist"));
                } else {
                    args.push(OsString::from("-protocol_whitelist"));
                    args.push(OsString::from("file"));
                }
            }
        }
        args.push(file.as_os_str().to_owned());
        (self.program.clone(), args, applied)
    }

    /// A player made of any program, for tests: started as a custom command would be.
    #[cfg(test)]
    pub fn for_test(program: PathBuf, kind: Kind) -> Self {
        Self {
            kind,
            program,
            args: Vec::new(),
            custom: true,
        }
    }
}

/// Why there is no player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoPlayer {
    /// `"auto"` found none of the players it knows.
    NoneFound,
    /// The setting could not be split into words (a quote left open), or is no
    /// command at all.
    BadCommand,
    /// The program the setting names is not there, or cannot be run.
    Missing,
}

impl NoPlayer {
    /// For a toast.
    pub fn message(self) -> &'static str {
        match self {
            NoPlayer::NoneFound => "No audio player found (mpv, ffplay, pw-play, paplay or aplay)",
            NoPlayer::BadCommand => {
                "The audio_player setting could not be read: is a quote left open?"
            }
            NoPlayer::Missing => "The audio player named in the settings was not found",
        }
    }
}

fn ends_with_file_protocol_whitelist(args: &[OsString]) -> bool {
    args.iter()
        .rposition(|arg| arg == "-protocol_whitelist")
        .is_some_and(|i| args.get(i + 1).is_some_and(|val| val == "file"))
}

/// Whether a setting means "look for one": empty, or `auto`.
pub fn is_auto(setting: &str) -> bool {
    let setting = setting.trim();
    setting.is_empty() || setting.eq_ignore_ascii_case("auto")
}

/// A position: `m:ss`, from an hour `h:mm:ss`; whole seconds, cut.
pub fn clock(time: Duration) -> String {
    let secs = time.as_secs();
    let (hours, mins, rest) = (secs / 3600, secs % 3600 / 60, secs % 60);
    if hours > 0 {
        format!("{hours}:{mins:02}:{rest:02}")
    } else {
        format!("{mins}:{rest:02}")
    }
}

/// A length: as [`clock`], rounded to the nearest second.
pub fn length(time: Duration) -> String {
    clock(Duration::from_secs(
        time.as_secs() + u64::from(time.subsec_millis() >= 500),
    ))
}

/// A sender's stated length, if it is believable.
pub fn bounded_duration(time: Duration) -> Option<Duration> {
    (time <= MAX_DURATION).then_some(time)
}

/// The loudest of each of `count` equal stretches of `values` (`values` is longer).
fn peaks<T: Copy + Ord + Default>(values: &[T], count: usize) -> Vec<T> {
    (0..count)
        .map(|bucket| {
            let start = bucket * values.len() / count;
            let end = ((bucket + 1) * values.len() / count).max(start + 1);
            values[start..end].iter().copied().max().unwrap_or_default()
        })
        .collect()
}

/// A sender's waveform, bounded: at most [`MAX_WAVEFORM`] values (the loudest of each
/// equal stretch of a longer one), each at most [`MAX_AMPLITUDE`].
pub fn bounded_waveform(values: &[u64]) -> Vec<u16> {
    let kept = if values.len() > MAX_WAVEFORM {
        peaks(values, MAX_WAVEFORM)
    } else {
        values.to_vec()
    };
    kept.into_iter()
        .map(|value| value.min(u64::from(MAX_AMPLITUDE)) as u16)
        .collect()
}

/// The bars a waveform is drawn with: one per value up to [`WAVE_BARS`], else the
/// loudest of each of that many stretches.
pub fn bars(waveform: &[u16]) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let bar =
        |value: u16| BARS[usize::from(value.min(MAX_AMPLITUDE)) * 7 / usize::from(MAX_AMPLITUDE)];
    if waveform.len() <= WAVE_BARS {
        waveform.iter().map(|value| bar(*value)).collect()
    } else {
        peaks(waveform, WAVE_BARS).into_iter().map(bar).collect()
    }
}

/// How many of `cells` stand for the part up to `position` of a sound `length` long:
/// none at the start, all at the end. A cell counts once the sound has passed it.
pub fn played(position: Duration, length: Duration, cells: usize) -> usize {
    if length.is_zero() {
        return if position.is_zero() { 0 } else { cells };
    }
    let part = position.as_secs_f64() / length.as_secs_f64();
    ((part * cells as f64).floor() as usize).min(cells)
}

/// A downloaded sound in a file of its own while it plays: owner-only, gone when this
/// is dropped.
pub struct TempAudio {
    path: PathBuf,
}

/// Hand-written: the path names the user's runtime folder.
impl fmt::Debug for TempAudio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TempAudio")
    }
}

/// Made, written and removed in [`temp`].
impl TempAudio {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// The ending of a file of the stated type: one of a fixed few, `audio` for anything
/// else. The players look at what is in the file, not at its name.
#[cfg(any(not(target_family = "wasm"), test))]
fn extension(mime: Option<&str>) -> &'static str {
    let essence = mime
        .and_then(|mime| mime.split(';').next())
        .map(|mime| mime.trim().to_ascii_lowercase());
    match essence.as_deref() {
        Some("audio/ogg" | "audio/x-ogg" | "application/ogg" | "audio/vorbis") => "ogg",
        Some("audio/opus") => "opus",
        Some("audio/mpeg" | "audio/mp3" | "audio/x-mp3" | "audio/mpeg3") => "mp3",
        Some("audio/mp4" | "audio/x-m4a" | "audio/m4a") => "m4a",
        Some("audio/aac" | "audio/x-aac" | "audio/aacp") => "aac",
        Some("audio/flac" | "audio/x-flac") => "flac",
        Some("audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave") => "wav",
        Some("audio/webm") => "webm",
        Some("audio/3gpp") => "3gp",
        Some("audio/amr") => "amr",
        _ => "audio",
    }
}

/// A downloaded sound, ready to play.
pub enum Fetched {
    /// A private copy, for the terminal's player.
    File(TempAudio),
    /// The bytes, for the browser's audio element: the page has no folder.
    Bytes(Vec<u8>),
}

/// Hand-written: the path names the user's runtime folder, the bytes are the message's.
impl fmt::Debug for Fetched {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fetched::File(_) => f.write_str("Fetched::File"),
            Fetched::Bytes(bytes) => write!(f, "Fetched::Bytes({} bytes)", bytes.len()),
        }
    }
}

/// What the app asks of a running player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// Pause, or go on (mpv, the browser).
    TogglePause,
    /// Jump by this many seconds, back where negative (mpv, the browser).
    Seek(i32),
    /// Change playback speed while playing (mpv, the browser).
    SetSpeed(PlaybackSpeed),
    Stop,
}

/// How a player ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// By itself, after playing.
    Finished,
    /// With an error, or it could not be started at all.
    Failed,
    /// The browser would not let it start: a page plays sound only after a tap or key
    /// of the user's (the browser's alone).
    Refused,
    /// It was told to stop.
    Stopped,
}

/// What mpv (or the browser's audio element) said last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Reported {
    pub position: Option<Duration>,
    pub paused: bool,
    /// The real length, which the sender may not have stated.
    pub length: Option<Duration>,
}

/// What the app hears of a player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerEvent {
    /// mpv answers on its control socket (or the browser's element has the sound): the
    /// position is its own, pause and seek work.
    Controllable,
    State(Reported),
    /// The last word: the player is gone and waited for, its file removed.
    Ended(End),
}

/// A [`PlayerEvent`] for the sound with this number. Nothing in it names a room, a
/// message or a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerUpdate {
    pub id: u64,
    pub event: PlayerEvent,
}

/// A sound to play.
#[cfg_attr(
    target_family = "wasm",
    expect(
        dead_code,
        reason = "read by the terminal's player only: the browser plays bytes (`Fetched::Bytes`)"
    )
)]
pub struct Request {
    /// The app's number for it, carried by every answer.
    pub id: u64,
    pub player: Player,
    /// Removed when the last owner drops it (on player exit for downloaded messages;
    /// kept alive by a waiting voice note while it remains in the composer).
    pub file: std::sync::Arc<TempAudio>,
    /// Where mpv opens its control socket: named by the shell that starts the player
    /// (`App` leaves it out). `None` for other players, or when no path would do.
    pub socket: Option<PathBuf>,
    /// Playback speed when this sound starts.
    pub speed: PlaybackSpeed,
    /// Closed by the app (dropped): stop.
    pub control: UnboundedReceiver<Control>,
}

/// Hand-written: the paths name the user's runtime folder.
impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("id", &self.id)
            .field("player", &self.player)
            .field("socket", &self.socket.is_some())
            .field("speed", &self.speed)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A fresh empty folder for one test, removed at its end.
    pub(super) struct Dir(pub PathBuf);

    impl Dir {
        pub fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "matrix-rat-audio-{name}-{}-{}",
                std::process::id(),
                crate::time::SystemTime::now()
                    .duration_since(crate::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        /// A file `name` here, with `mode`.
        pub fn file(&self, name: &str, text: &str, mode: u32) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            path
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn endings_come_from_a_fixed_list() {
        for (mime, ending) in [
            (Some("audio/ogg"), "ogg"),
            (Some("AUDIO/OGG; codecs=opus"), "ogg"),
            (Some("audio/opus"), "opus"),
            (Some("audio/mpeg"), "mp3"),
            (Some("audio/mp4"), "m4a"),
            (Some("audio/x-m4a"), "m4a"),
            (Some("audio/aac"), "aac"),
            (Some("audio/flac"), "flac"),
            (Some("audio/x-wav"), "wav"),
            (Some("audio/webm"), "webm"),
            (Some("audio/ogg/../../x"), "audio"),
            (Some("text/x-shellscript"), "audio"),
            (Some(""), "audio"),
            (None, "audio"),
        ] {
            assert_eq!(extension(mime), ending, "{mime:?}");
        }
    }

    #[test]
    fn lengths_positions_and_waveforms() {
        assert_eq!(clock(Duration::from_millis(5_900)), "0:05");
        assert_eq!(clock(Duration::from_secs(754)), "12:34");
        assert_eq!(clock(Duration::from_secs(3_661)), "1:01:01");
        assert_eq!(length(Duration::from_millis(11_600)), "0:12");
        assert_eq!(length(Duration::from_millis(11_400)), "0:11");
        assert_eq!(
            bounded_duration(Duration::from_secs(90)),
            Some(Duration::from_secs(90))
        );
        assert_eq!(bounded_duration(Duration::from_secs(400_000)), None);

        // Clamped, and bounded in number by the loudest of each stretch.
        assert_eq!(bounded_waveform(&[0, 512, 5000]), [0, 512, 1024]);
        // Every stretch of a long one has a loud value: each kept value is one.
        let long: Vec<u64> = (0..10_000)
            .map(|n| if n % 10 == 0 { 1500 } else { 3 })
            .collect();
        let bounded = bounded_waveform(&long);
        assert_eq!(bounded.len(), MAX_WAVEFORM);
        assert!(bounded.iter().all(|value| *value == MAX_AMPLITUDE));
        assert!(bounded_waveform(&[]).is_empty());

        assert_eq!(bars(&[0, 512, 1024]), "▁▄█");
        assert_eq!(bars(&[]), "");
        let many: Vec<u16> = (0..48).map(|n| (n * 21) % 1024).collect();
        assert_eq!(bars(&many).chars().count(), WAVE_BARS);

        let secs = Duration::from_secs;
        assert_eq!(played(secs(0), secs(12), 24), 0);
        assert_eq!(played(secs(6), secs(12), 24), 12);
        assert_eq!(played(Duration::from_millis(5_999), secs(12), 24), 11);
        assert_eq!(played(secs(12), secs(12), 24), 24);
        assert_eq!(played(secs(30), secs(12), 24), 24);
        assert_eq!(played(secs(1), secs(12), 0), 0);
        assert_eq!(played(secs(0), Duration::ZERO, 10), 0);
        assert_eq!(played(secs(1), Duration::ZERO, 10), 10);
    }

    #[test]
    fn playback_speed_cycle_parse_and_values() {
        assert_eq!(PlaybackSpeed::X1.next(), PlaybackSpeed::X1_25);
        assert_eq!(PlaybackSpeed::X1_25.next(), PlaybackSpeed::X1_5);
        assert_eq!(PlaybackSpeed::X1_5.next(), PlaybackSpeed::X2);
        assert_eq!(PlaybackSpeed::X2.next(), PlaybackSpeed::X1);
        assert_eq!(PlaybackSpeed::X1.step(-1), PlaybackSpeed::X2);
        assert_eq!(PlaybackSpeed::X1_25.label(), "1.25×");
        assert_eq!(PlaybackSpeed::X1_5.name(), "1.5x");
        assert_eq!(PlaybackSpeed::X2.factor(), 2.0);
        for (raw, expected) in [
            ("1x", Some(PlaybackSpeed::X1)),
            ("1×", Some(PlaybackSpeed::X1)),
            ("1.0", Some(PlaybackSpeed::X1)),
            ("1.25x", Some(PlaybackSpeed::X1_25)),
            ("1.25×", Some(PlaybackSpeed::X1_25)),
            ("1.5X", Some(PlaybackSpeed::X1_5)),
            ("1.50", Some(PlaybackSpeed::X1_5)),
            ("2x", Some(PlaybackSpeed::X2)),
            ("2.0x", Some(PlaybackSpeed::X2)),
            ("0.5x", None),
            ("3x", None),
            ("fast", None),
            ("", None),
        ] {
            assert_eq!(PlaybackSpeed::parse(raw), expected, "{raw:?}");
        }
    }
}
