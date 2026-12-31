//! Transcripts and translations on `App` (see `crate::notes`): the two actions, what the worker
//! (the sound's file) and the programs (their text) answer, and the settings.
//!
//! Both act on the selected message and only when asked: the key, the button on the message, the
//! message's menu or the palette. The same again on a message whose program runs stops it, on a
//! finished note hides it, and on a hidden one shows it (nothing is run again). `Esc` in the
//! messages stops what runs for the selected message. One program runs per message, and
//! [`notes::MAX_RUNNING`] at once.
//!
//! A note stays with its message while the app runs, whatever room is open; with `keep_notes` on,
//! the finished ones are also written to a file in the profile's data folder and read again at the
//! next start.
//!
//! Here is what the app keeps of all this ([`NotesState`]), and one program on its way to a note
//! (`Run`).
//!
//! | File | Holds |
//! |---|---|
//! | `notes/offer.rs` | what can be done with a message: make a note, stop it, show it, hide it; read it next |
//! | `notes/running.rs` | from the key to the finished text, and stopping what runs |
//! | `notes/kept.rs` | the file that notes are kept in, and when notes have to go |
//! | `notes/settings.rs` | the settings: which programs, which model, which language |

mod kept;
mod offer;
mod running;
mod settings;

use std::fmt;
use std::path::PathBuf;

use tokio::sync::oneshot;

use super::App;
use crate::audio::TempAudio;
use crate::notes::{self, NoTranscriber, NoTranslator, NoteKind, Notes, Transcriber, Translator};
use crate::textcmd;

/// The notes, what makes them, and what is on its way.
pub struct NotesState {
    pub notes: Notes,
    /// The settings as written, and what they come to on this system; looked up
    /// again when one changes.
    pub transcribe_command: String,
    pub transcribe_model: String,
    transcriber: Result<Transcriber, NoTranscriber>,
    pub translate_command: String,
    translator: Result<Translator, NoTranslator>,
    pub translate_language: String,
    /// The `keep_notes` setting.
    pub keep: bool,
    /// Kept notes go to the storage; not in the demo and in tests: nothing is written.
    stored: bool,
    /// Which account the kept notes belong to; set once logged in and cleared when the
    /// session ends. Nothing is read or written without one.
    owner: Option<String>,
    /// The private folder for the copies of sounds (the player's); set by the event
    /// loop.
    dir: Option<PathBuf>,
    next_id: u64,
    runs: Vec<Run>,
    /// Programs to start; the event loop takes them (see [`App::take_note_starts`]).
    starts: Vec<textcmd::Request>,
    /// Files for converted sounds, asked of the shell (see [`App::take_wav_requests`]).
    wavs: Vec<WavRequest>,
}

/// Before the app knows its system and its settings: nothing transcribes, nothing
/// translates (what the demo and tests start with).
impl Default for NotesState {
    fn default() -> Self {
        Self {
            notes: Notes::default(),
            transcribe_command: "auto".to_owned(),
            transcribe_model: String::new(),
            transcriber: Err(NoTranscriber::NoProgram),
            translate_command: String::new(),
            translator: Err(NoTranslator::NotSet),
            translate_language: notes::DEFAULT_LANGUAGE.to_owned(),
            keep: notes::KEEP_BY_DEFAULT,
            stored: false,
            owner: None,
            dir: None,
            next_id: 0,
            runs: Vec::new(),
            starts: Vec::new(),
            wavs: Vec::new(),
        }
    }
}

/// Hand-written: the settings name the user's files and commands, the runs messages.
impl fmt::Debug for NotesState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NotesState")
            .field("notes", &self.notes)
            .field("transcriber", &self.transcriber)
            .field("translator", &self.translator)
            .field("keep", &self.keep)
            .field("stored", &self.stored)
            .field("owner", &self.owner.is_some())
            .field("dir", &self.dir.is_some())
            .field("runs", &self.runs)
            .field("starts", &self.starts)
            .field("wavs", &self.wavs)
            .finish_non_exhaustive()
    }
}

/// A program on its way to a note.
struct Run {
    /// Answers about another are dropped.
    id: u64,
    /// The message's event.
    event: String,
    kind: NoteKind,
    phase: Phase,
    /// The program's lines are joined into one paragraph (see `notes::clean`).
    #[cfg_attr(
        target_family = "wasm",
        expect(
            dead_code,
            reason = "read when the program's output comes back: in the browser none runs"
        )
    )]
    one_paragraph: bool,
}

impl fmt::Debug for Run {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Run")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
enum Phase {
    /// The sound's file is on its way from the worker.
    Fetching,
    /// The sound is fetched and the program known; the shell makes the file the
    /// converted sound goes to (see [`WavRequest`]).
    #[cfg_attr(
        target_family = "wasm",
        expect(
            dead_code,
            reason = "read when the terminal's shell has made the file: the browser runs no programs"
        )
    )]
    Converting {
        sound: TempAudio,
        transcriber: Transcriber,
    },
    /// The program runs; a word on this, or dropping it, stops it.
    Running(oneshot::Sender<()>),
}

/// An empty file for a transcription's converted sound, asked of the shell: in `dir`,
/// the private folder of sounds, next to the fetched one and under the same kind of
/// name; it goes with the run. Answered with [`App::on_wav_file`].
#[cfg_attr(
    target_family = "wasm",
    expect(
        dead_code,
        reason = "made into a file by the terminal's shell only: the browser runs no programs"
    )
)]
pub struct WavRequest {
    /// The run it is for.
    pub id: u64,
    pub dir: PathBuf,
}

/// Hand-written: the folder is in the user's runtime folder.
impl fmt::Debug for WavRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WavRequest")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl NotesState {
    /// For the app on this system, from the settings, as `probes` find the programs.
    pub fn new(config: &crate::config::Config, probes: &dyn crate::probes::Probes) -> Self {
        Self {
            transcriber: probes.transcriber(&config.transcribe_command, &config.transcribe_model),
            transcribe_command: config.transcribe_command.clone(),
            transcribe_model: config.transcribe_model.clone(),
            translator: probes.translator(&config.translate_command),
            translate_command: config.translate_command.clone(),
            translate_language: notes::language(&config.translate_language),
            keep: config.keep_notes,
            ..Self::default()
        }
    }

    fn run_for(&self, event: &str) -> Option<&Run> {
        self.runs.iter().find(|run| run.event == event)
    }
}

impl App {
    /// The notes, for drawing.
    pub(crate) fn notes(&self) -> &Notes {
        &self.notes.notes
    }

    /// For tests: a transcriber and a translator that are never started (the test
    /// takes their requests), and the folder for sounds.
    #[cfg(test)]
    pub(super) fn set_test_notes(&mut self, dir: PathBuf, ffmpeg: bool) {
        let bin = std::path::Path::new("/nonexistent");
        self.notes.transcriber = Ok(Transcriber::Whisper {
            program: bin.join("whisper-cli"),
            model: bin.join("model.bin"),
            ffmpeg: ffmpeg.then(|| bin.join("ffmpeg")),
        });
        self.notes.translator =
            notes::translator("sh -c 'cat' {lang}", Some("/bin".as_ref()), None);
        self.notes.dir = Some(dir);
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(NotesState {
    notes,
    transcribe_command,
    transcribe_model,
    transcriber,
    translate_command,
    translator,
    translate_language,
    keep,
    stored,
    owner,
    dir,
    next_id,
    runs,
    starts,
    wavs,
});

#[cfg(test)]
mod tests;
